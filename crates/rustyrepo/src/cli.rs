use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context as _, Result, bail};
use clap::{Args, Parser, Subcommand};
use rr_core::config::{Config, DEFAULT_CONFIG_PATH, LEGACY_CONFIG_PATH};
use rr_core::config_load::Loaded;
use rr_core::logging::JobLogs;
use rr_core::secrets::MasterKey;

use crate::commands;

#[derive(Parser, Debug)]
#[command(name = "rustyrepo", version, about = "Mirror, filter, sign and serve RPM and APT repositories")]
pub struct Cli {
    /// Configuration: a directory whose *.yaml files are merged in the
    /// order of their names, or a single YAML or TOML file
    /// [default: /etc/rustyrepo/conf.d].
    #[arg(long, short, global = true, env = "RUSTYREPO_CONFIG")]
    pub config: Option<PathBuf>,

    /// Print machine-readable JSON instead of tables.
    #[arg(long, global = true)]
    pub json: bool,

    /// Talk to a running daemon through its API instead of using the local
    /// database, e.g. `http://127.0.0.1:8081`. The token is read from
    /// RUSTYREPO_TOKEN.
    #[arg(long, global = true, env = "RUSTYREPO_SERVER")]
    pub server: Option<String>,

    #[arg(long, global = true, env = "RUSTYREPO_TOKEN", hide = true, hide_env_values = true)]
    pub token: Option<String>,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Create the data directory, database and master key.
    Init,
    /// Configuration commands.
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Create or update signing keys, remotes, repositories and release
    /// monitors as declared
    /// in the configuration (or in the file given with -f).
    Apply(ApplyArgs),
    /// Print the current remotes, repositories and monitors as YAML for the
    /// configuration directory (secrets redacted).
    Export {
        /// Print TOML ([[remote]], [[repository]]) instead.
        #[arg(long)]
        toml: bool,
    },
    /// Make the running daemon re-read its configuration: log settings,
    /// authentication, scheduler and sync limits take effect, declared
    /// signing keys, remotes and repositories are applied, the log file is
    /// reopened. Fails without touching the daemon if the configuration is
    /// invalid.
    Reload,
    /// Show or delete remotes.
    Remote {
        #[command(subcommand)]
        command: RemoteCommand,
    },
    /// Show or delete release monitors (checks and actions: web UI or API).
    Monitor {
        #[command(subcommand)]
        command: MonitorCommand,
    },
    /// Show or delete repositories.
    Repo {
        #[command(subcommand)]
        command: RepoCommand,
    },
    /// Manage signing keys.
    Key {
        #[command(subcommand)]
        command: KeyCommand,
    },
    /// Add packages to a repository with `sources = ["upload"]`.
    Upload {
        repo: String,
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// Overwrite packages with the same file name but different content.
        #[arg(long)]
        replace: bool,
    },
    /// Remove uploaded packages (by path, NEVRA or name glob).
    Remove {
        repo: String,
        #[arg(required = true)]
        patterns: Vec<String>,
    },
    /// Synchronise repositories from their upstreams.
    Sync(SyncArgs),
    /// List, show or delete snapshots.
    Snapshot {
        #[command(subcommand)]
        command: SnapshotCommand,
    },
    /// List publications.
    Publication {
        #[command(subcommand)]
        command: PublicationCommand,
    },
    /// Publish (promote) a snapshot at a publication path.
    Publish {
        /// Publication path, e.g. `rocky/9/BaseOS/x86_64/prod`.
        path: String,
        /// Snapshot id, or another publication path whose snapshot is promoted.
        source: String,
    },
    /// Remove a publication.
    Unpublish { path: String },
    /// Remove unused trees, blobs, temp files and old jobs.
    Gc(GcArgs),
    /// Add the files of an existing tree (reposync/rsync mirror) to the pool.
    Import(ImportArgs),
    /// Re-hash every blob in the pool and check that every file a snapshot
    /// or upload refers to is there.
    Verify,
    /// Disk usage per repository and of the pool, and what `gc` would free.
    Usage,
    /// Requirements of a repository's packages that nothing in it or in the
    /// lookaside repositories satisfies (like `dnf repoclosure`). Exits
    /// with 1 if there are any.
    Closure(ClosureArgs),
    /// Show jobs and their logs.
    Job {
        #[command(subcommand)]
        command: JobCommand,
    },
    /// Generate rpm-md metadata for a directory of packages (offline,
    /// like createrepo_c).
    Createrepo(CreaterepoArgs),
    /// Run the daemon: content listener, admin API, job runner, scheduler.
    Serve,
    /// Show daemon status (with --server) or jobs running and queued.
    Status,
    /// Manage API tokens of service accounts.
    Token {
        #[command(subcommand)]
        command: TokenCommand,
    },
    /// Log in to the server given with --server (LDAP password or OIDC
    /// device login) and store a personal token for later commands.
    Login(LoginArgs),
    /// Revoke and forget the stored token for --server.
    Logout,
    /// The break-glass account `root` (on the server; needs the database).
    Root {
        #[command(subcommand)]
        command: RootCommand,
    },
    /// Check the LDAP and OIDC settings of this host's configuration.
    Auth {
        #[command(subcommand)]
        command: AuthCommand,
    },
    /// Show or end login sessions of the web UI.
    Session {
        #[command(subcommand)]
        command: SessionCommand,
    },
    /// Manage users for basic authentication on the content listener.
    ContentUser {
        #[command(subcommand)]
        command: ContentUserCommand,
    },
    /// Check that the daemon on this host is ready (GET /readyz on the admin
    /// listener); for container health checks.
    Health,
    /// Print version information.
    Version,
}

#[derive(Subcommand, Debug)]
pub enum TokenCommand {
    /// Create a service-account token; it is printed once.
    Create {
        name: String,
        /// viewer, operator or admin.
        #[arg(long)]
        role: rr_auth::Role,
        /// Limit the token to these repositories (repeatable).
        #[arg(long = "repo")]
        repositories: Vec<String>,
        /// Lifetime, e.g. `90d` (default: no expiry).
        #[arg(long)]
        expires: Option<String>,
    },
    /// List all tokens (service accounts and personal tokens).
    List,
    /// Delete a service-account token by name, or any token by --id.
    Delete {
        name: Option<String>,
        #[arg(long, conflicts_with = "name")]
        id: Option<i64>,
    },
}

#[derive(Args, Debug)]
pub struct LoginArgs {
    /// LDAP user name (default: $USER).
    #[arg(long, short)]
    pub username: Option<String>,
    /// Log in with the identity provider (device login in a browser).
    #[arg(long, conflicts_with = "username")]
    pub oidc: bool,
    /// Name of the personal token.
    #[arg(long, default_value = "cli")]
    pub name: String,
    /// Token lifetime (default: the session lifetime).
    #[arg(long)]
    pub expires: Option<String>,
}

#[derive(Subcommand, Debug)]
pub enum RootCommand {
    /// Set a new password (read from the terminal, or one line from stdin)
    /// and end all root sessions.
    ResetPassword,
}

#[derive(Subcommand, Debug)]
pub enum AuthCommand {
    /// Look a user up in LDAP and show groups and role; with a password
    /// (prompted), also check it.
    TestLdap {
        username: String,
        /// Also check the password.
        #[arg(long)]
        password: bool,
    },
    /// Load the identity provider's metadata.
    TestOidc,
}

#[derive(Subcommand, Debug)]
pub enum SessionCommand {
    List,
    /// End all sessions of a principal (`root`, `ldap:alice`, `oidc:bob`) and
    /// revoke their personal tokens.
    End {
        principal: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum ContentUserCommand {
    /// Create a user or change the password (read from stdin).
    Set {
        name: String,
    },
    List,
    Delete {
        name: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum ConfigCommand {
    /// Validate the configuration and print the merged, effective settings
    /// as YAML.
    Check,
}

#[derive(Args, Debug)]
pub struct ApplyArgs {
    /// YAML file (or directory of YAML files) with `remotes`,
    /// `repositories`, `signing_keys` and `monitors`, or a TOML file with [[remote]]
    /// and [[repository]] tables. Default: the declarations in the
    /// configuration.
    #[arg(short, long)]
    pub file: Option<PathBuf>,
    /// Only show what would change.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Subcommand, Debug)]
pub enum RemoteCommand {
    List,
    Show {
        name: String,
    },
    Delete {
        name: String,
    },
    /// List packages that are skipped because upstream refuses them.
    Skips {
        name: String,
    },
    /// Ask upstream again for all skipped packages at the next sync.
    Recheck {
        name: String,
    },
    /// Connection test: fetch and verify the upstream metadata (no snapshot).
    Test {
        name: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum MonitorCommand {
    /// Monitors with the newest version found upstream.
    List,
    Show {
        name: String,
    },
    Delete {
        name: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum KeyCommand {
    List,
    /// Generate a new signing key (stored sealed with the master key).
    Generate {
        name: String,
        /// User id, e.g. "Example Repo Signing <repo@example.com>".
        #[arg(long)]
        uid: String,
        /// rsa4096 (default, works with every client) or ed25519.
        #[arg(long, default_value = "rsa4096")]
        algo: rr_pgp::KeyAlgo,
    },
    /// Import an existing OpenPGP secret key (armored or binary), e.g. from
    /// `gpg --export-secret-keys`. It is stored sealed with the master key.
    Import {
        name: String,
        /// File with the secret key; `-` reads stdin.
        file: PathBuf,
        /// File with the key's passphrase (asked for on a terminal otherwise).
        #[arg(long)]
        passphrase_file: Option<PathBuf>,
    },
    /// Use an external signing command (e.g. gpg with an HSM-backed agent).
    AddExternal {
        name: String,
        /// The armored public key.
        #[arg(long)]
        public_key: PathBuf,
        /// Command that reads data on stdin and writes an armored signature,
        /// e.g. "gpg --batch --local-user ABCD --armor". `--detach-sign` or
        /// `--clearsign` is appended.
        #[arg(long)]
        command: String,
    },
    /// Print the armored public key.
    Export {
        name: String,
    },
    /// Delete a key that no repository uses.
    Delete {
        name: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum RepoCommand {
    List,
    Show {
        name: String,
    },
    /// List uploaded packages.
    Uploads {
        name: String,
    },
    Delete {
        name: String,
    },
}

#[derive(Args, Debug)]
pub struct SyncArgs {
    /// Repositories to sync.
    pub repos: Vec<String>,
    /// Sync all repositories that have a remote.
    #[arg(long, conflicts_with = "repos")]
    pub all: bool,
    /// Build a new snapshot even if upstream did not change.
    #[arg(long)]
    pub force: bool,
    /// With --server: only queue the jobs.
    #[arg(long)]
    pub no_wait: bool,
}

#[derive(Subcommand, Debug)]
pub enum SnapshotCommand {
    List {
        repo: String,
    },
    Show {
        id: i64,
        /// List the files.
        #[arg(long)]
        files: bool,
    },
    Delete {
        id: i64,
    },
    /// Packages added, removed, updated and skipped since another snapshot.
    Diff {
        id: i64,
        /// Snapshot to compare with (default: the previous one).
        #[arg(long)]
        base: Option<i64>,
    },
}

#[derive(Subcommand, Debug)]
pub enum PublicationCommand {
    List,
}

#[derive(Args, Debug)]
pub struct ClosureArgs {
    pub repo: String,
    /// Repository whose latest snapshot may satisfy requirements (repeat
    /// for several), e.g. the distribution a vendor repository builds on.
    #[arg(long, short = 'l')]
    pub lookaside: Vec<String>,
    /// Snapshot to check (default: the latest).
    #[arg(long)]
    pub snapshot: Option<i64>,
    /// Check only the newest version of each package.
    #[arg(long)]
    pub newest: bool,
}

#[derive(Args, Debug)]
pub struct GcArgs {
    /// Only report what would be removed.
    #[arg(long)]
    pub dry_run: bool,
    /// Keep unreferenced data younger than this (e.g. `1h`, `0s`).
    #[arg(long, default_value = "1h")]
    pub grace: String,
}

#[derive(Args, Debug)]
pub struct ImportArgs {
    pub dir: PathBuf,
    /// Hardlink instead of copying. The imported files become read-only,
    /// because they share their inode with the pool.
    #[arg(long)]
    pub link: bool,
}

#[derive(Args, Debug)]
pub struct CreaterepoArgs {
    pub dir: PathBuf,
    /// Reuse metadata of unchanged packages (same path, size and mtime).
    #[arg(long)]
    pub update: bool,
    /// Compression of the generated metadata: gz, xz, zstd or bz2.
    #[arg(long, default_value = "gz")]
    pub compress_type: String,
    /// comps.xml to include as group data.
    #[arg(long, short = 'g')]
    pub groupfile: Option<PathBuf>,
    /// Keep other metadata (updateinfo, modules, …) from the existing repodata.
    #[arg(long)]
    pub keep_all_metadata: bool,
    /// Parallel workers (default: number of CPUs).
    #[arg(long)]
    pub workers: Option<usize>,
    /// Revision string for repomd.xml (default: current time).
    #[arg(long)]
    pub revision: Option<String>,
}

#[derive(Subcommand, Debug)]
pub enum JobCommand {
    List {
        #[arg(long)]
        repo: Option<String>,
        #[arg(long, default_value_t = 20)]
        limit: i64,
    },
    Show {
        id: i64,
    },
    Log {
        id: i64,
        /// Follow the log until the job ends (with --server).
        #[arg(long, short)]
        follow: bool,
    },
    /// Cancel a queued job (or, with --server, a running one).
    Cancel {
        id: i64,
    },
}

/// The configuration path: the one given, else the configuration
/// directory, else the single file of older installations.
pub fn config_path(given: Option<&std::path::Path>) -> Option<PathBuf> {
    if let Some(p) = given {
        return Some(p.to_path_buf());
    }
    [DEFAULT_CONFIG_PATH, LEGACY_CONFIG_PATH].into_iter().map(PathBuf::from).find(|p| p.exists())
}

pub fn load_config(given: Option<&std::path::Path>) -> Result<Loaded> {
    match config_path(given) {
        Some(p) if p.exists() => Ok(rr_core::config_load::load(&p)?),
        Some(p) => bail!("configuration {} does not exist", p.display()),
        // Nothing installed: the defaults.
        None => Ok(Loaded::default()),
    }
}

/// Effective user id (from /proc; no unsafe code).
fn euid() -> Option<u32> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with("Uid:"))?;
    line.split_whitespace().nth(2)?.parse().ok()
}

/// Run as root, local commands would leave files (database journal, job
/// logs, pool blobs) that the daemon's user cannot use. If the data
/// directory belongs to another user, re-execute as that user through
/// setpriv(1). Set RUSTYREPO_NO_SETPRIV=1 to skip.
fn run_as_data_owner(config: &Config) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::process::CommandExt;
    if std::env::var_os("RUSTYREPO_NO_SETPRIV").is_some() || euid() != Some(0) {
        return Ok(());
    }
    let Ok(meta) = std::fs::metadata(&config.data_dir) else { return Ok(()) };
    if meta.uid() == 0 {
        return Ok(());
    }
    let exe = std::env::current_exe()?;
    let err = std::process::Command::new("setpriv")
        .arg(format!("--reuid={}", meta.uid()))
        .arg(format!("--regid={}", meta.gid()))
        .arg("--init-groups")
        .arg("--")
        .arg(exe)
        .args(std::env::args_os().skip(1))
        .env("RUSTYREPO_NO_SETPRIV", "1")
        .exec();
    bail!(
        "cannot switch to the owner (uid {}) of {}: setpriv: {err}; run the command as that user",
        meta.uid(),
        config.data_dir.display()
    )
}

pub async fn run(cli: Cli) -> Result<ExitCode> {
    // Offline commands do not need a configuration file.
    let loaded = if matches!(cli.command, Command::Createrepo(_) | Command::Version | Command::Health) {
        load_config(cli.config.as_deref()).unwrap_or_else(|_| Loaded::default())
    } else {
        load_config(cli.config.as_deref())?
    };
    let config = loaded.config.clone();
    // Commands write their messages as text to standard error; only the
    // daemon uses the configured log format and target.
    let init_log = |level: &str, logs: Option<&JobLogs>| {
        rr_core::logging::init(rr_core::config::LogFormat::Text, level, &rr_core::logging::LogTarget::Stderr, logs)
            .map_err(|e| anyhow::anyhow!(e))
    };
    let out = commands::Output { json: cli.json };
    if matches!(cli.command, Command::Login(_) | Command::Logout) && cli.server.is_none() {
        bail!("login and logout need --server (or RUSTYREPO_SERVER)");
    }
    if let Some(server) = &cli.server
        && !matches!(
            cli.command,
            Command::Version
                | Command::Createrepo(_)
                | Command::Health
                | Command::Reload
                | Command::Root { .. }
                | Command::Auth { .. }
        )
    {
        init_log("warn", None)?;
        match cli.command {
            Command::Login(a) => return crate::client::login(server, a).await,
            Command::Logout => return crate::client::logout(server, cli.token.clone()).await,
            cmd => {
                let api = crate::client::Api::new(server, cli.token.clone())?;
                return crate::client::dispatch(&api, cmd, &out).await;
            }
        }
    }
    // Commands that write to the data directory run as its owner.
    if !matches!(
        cli.command,
        Command::Init
            | Command::Version
            | Command::Createrepo(_)
            | Command::Health
            | Command::Config { .. }
            | Command::Auth { .. }
    ) {
        run_as_data_owner(&config)?;
    }
    let job_logs = JobLogs::new(&config.paths().job_logs);
    let uses_jobs =
        matches!(cli.command, Command::Sync(_) | Command::Upload { .. } | Command::Remove { .. } | Command::Serve);
    let log = if matches!(cli.command, Command::Serve) {
        rr_core::logging::init(
            config.log.format,
            &config.log.level,
            &rr_core::logging::daemon_target(&config.log),
            Some(&job_logs),
        )
        .map_err(|e| anyhow::anyhow!(e))?
    } else {
        init_log(&config.log.level, uses_jobs.then_some(&job_logs))?
    };
    match cli.command {
        Command::Serve => crate::serve::serve(loaded, cli.config.clone(), job_logs, log).await,
        Command::Reload => crate::serve::request_reload(loaded).await,
        Command::Health => {
            let mut addr = config.admin.listen;
            if addr.ip().is_unspecified() {
                addr.set_ip(if addr.is_ipv4() { [127, 0, 0, 1].into() } else { std::net::Ipv6Addr::LOCALHOST.into() });
            }
            let scheme = if config.admin.tls.is_some() { "https" } else { "http" };
            rr_fetch::http::init_crypto();
            let client = reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(5))
                .danger_accept_invalid_certs(true)
                .build()?;
            let r = client.get(format!("{scheme}://{addr}/readyz")).send().await;
            match r {
                Ok(r) if r.status().is_success() => {
                    println!("ready");
                    Ok(ExitCode::SUCCESS)
                }
                Ok(r) => {
                    eprintln!("not ready: HTTP {}", r.status());
                    Ok(ExitCode::FAILURE)
                }
                Err(e) => {
                    eprintln!("not ready: {e}");
                    Ok(ExitCode::FAILURE)
                }
            }
        }
        Command::Version => {
            println!("rustyrepo {}", env!("CARGO_PKG_VERSION"));
            Ok(ExitCode::SUCCESS)
        }
        Command::Config { command: ConfigCommand::Check } => {
            print!(
                "{}",
                rr_core::config_load::to_yaml(Some(&config), &loaded.declared).map_err(|e| anyhow::anyhow!(e))?
            );
            match loaded.files.as_slice() {
                [] => eprintln!("no configuration found; these are the defaults"),
                files => {
                    eprintln!("configuration OK, read from:");
                    for f in files {
                        eprintln!("  {}", f.display());
                    }
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Init => {
            init(&config).await?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Createrepo(a) => commands::createrepo(a, &out).await,
        Command::Auth { command } => commands::auth_test(&config, command).await,
        cmd => {
            if !config.database_path().exists() {
                bail!("{} does not exist; run `rustyrepo init` first", config.database_path().display());
            }
            let ctx = rr_sync::Context::open(config).await?;
            commands::dispatch(&ctx, cmd, &loaded.declared, &out, &job_logs).await
        }
    }
}

async fn init(config: &Config) -> Result<()> {
    let paths = config.paths();
    paths.create_all().with_context(|| format!("creating {}", paths.root.display()))?;
    MasterKey::load_or_create(&config.master_key).context("master key")?;
    let db_path = config.database_path();
    rr_db::Db::open(&db_path).await.with_context(|| format!("opening {}", db_path.display()))?;
    rr_store::LocalStore::new(&paths.pool, &paths.tmp)?;
    println!("initialised data directory {}", paths.root.display());
    println!("database   {}", db_path.display());
    println!("master key {} (back it up!)", config.master_key.display());
    let db = rr_db::Db::open(&db_path).await?;
    if db.local_password("root").await?.is_none() {
        use std::io::IsTerminal;
        if std::io::stdin().is_terminal() {
            eprintln!("Set the password of the break-glass account root (empty: later).");
            let pw = commands::read_secret("root password", 0)?;
            if pw.is_empty() {
                eprintln!("skipped; set it with `rustyrepo root reset-password`");
            } else {
                commands::set_root_password(&db, pw).await?;
                println!("root password set");
            }
        } else {
            println!("root has no password yet; set it with `rustyrepo root reset-password`");
        }
    }
    Ok(())
}
