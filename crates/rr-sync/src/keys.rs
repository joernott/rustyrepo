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

/// Imports an armored secret key (without passphrase).
pub async fn import(ctx: &Context, name: &str, armored_secret: &str) -> Result<SigningKeyRow> {
    check_new(ctx, name).await?;
    let m = sign::import_secret(armored_secret)?;
    store(ctx, name, &m).await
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
