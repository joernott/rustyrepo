use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use rr_core::config::{Config, DEFAULT_CONFIG_PATH};
use rr_core::secrets::MasterKey;

#[derive(Parser, Debug)]
#[command(name = "rustyrepo", version, about = "Mirror, filter, sign and serve RPM and APT repositories")]
pub struct Cli {
    /// Bootstrap configuration file.
    #[arg(long, short, global = true, env = "RUSTYREPO_CONFIG", default_value = DEFAULT_CONFIG_PATH)]
    pub config: PathBuf,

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
    /// Print version information.
    Version,
}

#[derive(Subcommand, Debug)]
pub enum ConfigCommand {
    /// Validate the configuration file and print the effective settings.
    Check,
}

pub fn load_config(path: &std::path::Path) -> Result<Config> {
    if path.exists() {
        Ok(Config::load(path)?)
    } else if path == std::path::Path::new(DEFAULT_CONFIG_PATH) {
        Ok(Config::default())
    } else {
        anyhow::bail!("configuration file {} does not exist", path.display())
    }
}

pub async fn run(cli: Cli) -> Result<ExitCode> {
    let config = load_config(&cli.config)?;
    rr_core::logging::init(config.log.format, &config.log.level, None);
    match cli.command {
        Command::Version => {
            println!("rustyrepo {}", env!("CARGO_PKG_VERSION"));
        }
        Command::Config { command: ConfigCommand::Check } => {
            print!("{}", toml_string(&config)?);
            eprintln!("configuration OK");
        }
        Command::Init => init(&config).await?,
    }
    Ok(ExitCode::SUCCESS)
}

fn toml_string(c: &Config) -> Result<String> {
    Ok(toml::to_string_pretty(c)?)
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
    Ok(())
}
