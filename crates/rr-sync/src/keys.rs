//! Signing key management.

use rr_db::SigningKeyRow;
use rr_pgp::sign::{self, KeyAlgo};

use crate::{Context, Result, SyncError};

async fn check_new(ctx: &Context, name: &str) -> Result<()> {
    rr_core::model::validate_name(name).map_err(SyncError::Config)?;
    if ctx.db.signing_key(name).await.is_ok() {
        return Err(SyncError::Config(format!("signing key {name} already exists")));
    }
    Ok(())
}

async fn store(ctx: &Context, name: &str, m: &sign::KeyMaterial) -> Result<SigningKeyRow> {
    let sealed =
        ctx.require_master_key()?.seal(m.secret_armored.as_bytes()).map_err(|e| SyncError::Other(e.to_string()))?;
    ctx.db.insert_signing_key(name, &m.fingerprint, &m.public_armored, Some(&sealed), None).await?;
    Ok(ctx.db.signing_key(name).await?)
}

/// Generates a key; the secret part never leaves the database unsealed.
pub async fn generate(ctx: &Context, name: &str, user_id: &str, algo: KeyAlgo) -> Result<SigningKeyRow> {
    check_new(ctx, name).await?;
    let uid = user_id.to_string();
    let m = tokio::task::spawn_blocking(move || sign::generate(&uid, algo))
        .await
        .map_err(|e| SyncError::Other(e.to_string()))??;
    store(ctx, name, &m).await
}

/// Imports an existing secret key (armored or binary). The passphrase is
/// needed for a protected key and is not stored.
pub async fn import(ctx: &Context, name: &str, secret: &[u8], passphrase: Option<&str>) -> Result<SigningKeyRow> {
    check_new(ctx, name).await?;
    let m = sign::import_secret(secret, passphrase).map_err(|e| match e {
        rr_pgp::PgpError::Key(_) | rr_pgp::PgpError::Passphrase(_) => SyncError::Config(e.to_string()),
        e => e.into(),
    })?;
    store(ctx, name, &m).await
}

fn read(path: &std::path::Path, what: &str) -> Result<Vec<u8>> {
    std::fs::read(path).map_err(|e| SyncError::Config(format!("{what} {}: {e}", path.display())))
}

/// Makes a declared signing key exist: imports it if there is no key of
/// that name; an existing key must have the same fingerprint (keys are
/// never replaced silently, clients trust the old one). Returns whether
/// something was (or, with `dry_run`, would be) created.
pub async fn ensure(ctx: &Context, spec: &rr_core::model::SigningKeySpec, dry_run: bool) -> Result<bool> {
    let name = &spec.name;
    let existing = ctx.db.signing_key(name).await.ok();
    let wanted = match (&spec.secret_key_file, &spec.public_key_file) {
        (Some(f), _) => sign::secret_fingerprint(&read(f, "secret key file")?),
        (None, Some(f)) => {
            sign::public_info(&String::from_utf8_lossy(&read(f, "public key file")?)).map(|(fpr, _)| fpr)
        }
        (None, None) => return Err(SyncError::Config(format!("signing key {name}: no key file"))),
    }
    .map_err(|e| SyncError::Config(format!("signing key {name}: {e}")))?;
    if let Some(old) = existing {
        if old.fingerprint != wanted {
            return Err(SyncError::Config(format!(
                "signing key {name} exists with fingerprint {}, the file has {wanted}; \
                 delete the key first if it is to be replaced (clients must then trust the new one)",
                old.fingerprint
            )));
        }
        return Ok(false);
    }
    if dry_run {
        return Ok(true);
    }
    match (&spec.secret_key_file, &spec.public_key_file, &spec.command) {
        (Some(f), _, _) => {
            let pass = match &spec.passphrase_file {
                Some(p) => {
                    let text = String::from_utf8(read(p, "passphrase file")?)
                        .map_err(|_| SyncError::Config(format!("passphrase file {}: not UTF-8", p.display())))?;
                    Some(text.trim_end_matches(['\n', '\r']).to_string())
                }
                None => None,
            };
            import(ctx, name, &read(f, "secret key file")?, pass.as_deref()).await?;
        }
        (None, Some(f), Some(cmd)) => {
            add_external(ctx, name, &String::from_utf8_lossy(&read(f, "public key file")?), cmd).await?;
        }
        _ => unreachable!("validated"),
    }
    Ok(true)
}

/// Registers an external signer (e.g. gpg with a smartcard or HSM-backed
/// agent): we store only the public key and the command.
pub async fn add_external(ctx: &Context, name: &str, public_armored: &str, command: &str) -> Result<SigningKeyRow> {
    check_new(ctx, name).await?;
    let (fpr, public) = sign::public_info(public_armored)?;
    // Probe the command so misconfiguration shows up now, not at sync time.
    let signer = rr_pgp::Signer::External(command.to_string());
    let probe = signer.sign_detached(b"rustyrepo signer probe")?;
    let mut ring = rr_pgp::Keyring::new();
    ring.add_bytes(public.as_bytes(), name)?;
    ring.verify_detached(b"rustyrepo signer probe", probe.as_bytes())
        .map_err(|e| SyncError::Config(format!("the command's signature does not match the public key: {e}")))?;
    ctx.db.insert_signing_key(name, &fpr, &public, None, Some(command)).await?;
    Ok(ctx.db.signing_key(name).await?)
}

/// Deletes a key that no repository uses.
pub async fn delete(ctx: &Context, name: &str) -> Result<()> {
    ctx.db.signing_key(name).await?;
    for r in ctx.db.repositories().await? {
        let spec = crate::context::repo_spec(&r)?;
        if spec.signing_key.as_deref() == Some(name) {
            return Err(SyncError::Config(format!("signing key {name} is used by repository {}", r.name)));
        }
    }
    ctx.db.delete_signing_key(name).await?;
    Ok(())
}
