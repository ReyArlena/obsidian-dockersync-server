use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand};
use dockersync::blobs::BlobStore;
use dockersync::config::{Config, DataArgs, Limits, ServeArgs, ServeShareArgs, ShareArgs, db_path};
use dockersync::db::Db;
use dockersync::share::store::ShareStore;
use dockersync::util::human_size;
use dockersync::{admin, check, export, start, start_share_site};

/// Server for the Docker Sync plugin for Obsidian.
#[derive(Parser)]
#[command(name = "dockersync", version)]
struct Cli {
    #[command(flatten)]
    data: DataArgs,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the server.
    Serve(ServeArgs),
    /// Serve only the pages of shared notes. Needs nothing but the shares
    /// folder inside the data folder, and never writes to it.
    ServeShare(ServeShareArgs),
    /// Manage users.
    #[command(subcommand)]
    User(UserCommand),
    /// Decrypt a vault to a plain folder. Needs the vault's passphrase.
    Export {
        /// User the vault belongs to.
        #[arg(long)]
        user: String,
        /// Label or id of the vault.
        #[arg(long)]
        vault: String,
        /// Folder to write the files to. Must be empty or not exist yet.
        #[arg(long)]
        out: PathBuf,
    },
    /// Verify that every stored file is present and undamaged.
    Check,
    /// Check that the server answers. Used by the container health check.
    Healthcheck {
        #[arg(long, env = "DOCKERSYNC_LISTEN", default_value = "0.0.0.0:8470")]
        listen: SocketAddr,
        /// Check the share pages instead of the sync API.
        #[arg(long)]
        share: bool,
        #[command(flatten)]
        share_args: ShareArgs,
    },
}

#[derive(Subcommand)]
enum UserCommand {
    /// Create a user and print their account key.
    Add {
        name: String,
        /// Storage limit in MiB. Without it the user has no limit.
        #[arg(long)]
        quota_mb: Option<u64>,
    },
    /// List users.
    List,
    /// Delete a user with all their vaults, devices and files.
    Remove {
        name: String,
        /// Do not ask for confirmation.
        #[arg(long)]
        yes: bool,
    },
    /// Replace the account key. Devices that are signed in stay signed in.
    ResetKey { name: String },
    /// Set or remove the storage limit.
    Quota {
        name: String,
        /// Limit in MiB. Leave out to remove the limit.
        mb: Option<u64>,
    },
    /// List the devices of a user.
    Devices { name: String },
    /// Sign a device out, or all devices of a user.
    Revoke {
        name: String,
        /// Device id, as shown by `user devices`.
        #[arg(long, conflicts_with = "all", required_unless_present = "all")]
        device: Option<i64>,
        #[arg(long)]
        all: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match cli.command {
        Command::Serve(args) => Config::new(&cli.data, &args).and_then(serve),
        Command::ServeShare(args) => serve_share(&cli.data, &args),
        Command::User(command) => user(&cli.data, command),
        Command::Export { user, vault, out } => export_vault(&cli.data, &user, &vault, &out),
        Command::Check => check_data(&cli.data),
        Command::Healthcheck {
            listen,
            share,
            share_args,
        } => {
            if share {
                healthcheck(share_args.share_listen, "/_/health")
            } else {
                healthcheck(listen, "/api/v1/info")
            }
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}

fn runtime() -> Result<tokio::runtime::Runtime, String> {
    let level = std::env::var("DOCKERSYNC_LOG").unwrap_or_else(|_| "info".into());
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new(level))
        // The log of a container is a file, not a terminal.
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stdout()))
        .init();
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())
}

fn serve(config: Config) -> Result<(), String> {
    runtime()?.block_on(async {
        let share_url = config.share_url.clone();
        let running = start(config, shutdown_signal()).await.map_err(|e| e.to_string())?;
        tracing::info!("dockersync {} listening on {}", env!("CARGO_PKG_VERSION"), running.addr);
        match (running.share_addr, share_url) {
            (Some(addr), Some(url)) => tracing::info!("shared notes on {addr}, public at {url}"),
            _ => tracing::info!("sharing is off: DOCKERSYNC_SHARE_URL is not set"),
        }
        running.wait().await.map_err(|e| e.to_string())
    })
}

fn serve_share(data: &DataArgs, args: &ServeShareArgs) -> Result<(), String> {
    runtime()?.block_on(async {
        let limits = Limits::new(&args.limits);
        let (addr, task) = start_share_site(&data.data_dir, args.share.share_listen, limits, shutdown_signal())
            .await
            .map_err(|e| e.to_string())?;
        tracing::info!(
            "dockersync {} serving shared notes on {addr}",
            env!("CARGO_PKG_VERSION")
        );
        task.await.map_err(|e| e.to_string())?.map_err(|e| e.to_string())
    })
}

async fn shutdown_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let mut terminate = signal(SignalKind::terminate()).expect("can listen for SIGTERM");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = terminate.recv() => {}
    }
    tracing::info!("shutting down");
}

fn megabytes(mb: Option<u64>) -> Option<i64> {
    mb.map(|mb| (mb * 1024 * 1024) as i64)
}

fn user(data: &DataArgs, command: UserCommand) -> Result<(), String> {
    let db = Db::open(&db_path(&data.data_dir)).map_err(|e| e.to_string())?;
    let blobs = BlobStore::new(&data.data_dir);
    let text = |e: dockersync::error::ApiError| e.to_string();

    match command {
        UserCommand::Add { name, quota_mb } => {
            let key = admin::add_user(&db, &name, megabytes(quota_mb)).map_err(text)?;
            println!("Created user {}.", name.trim().to_lowercase());
            print_key(&key);
        }
        UserCommand::List => {
            let users = admin::list_users(&db).map_err(text)?;
            if users.is_empty() {
                println!("No users yet. Create one with: dockersync user add <name>");
            }
            for entry in users {
                let quota = entry.user.quota_bytes.map_or("no limit".to_owned(), human_size);
                println!(
                    "{}\t{} vaults\t{} devices\t{} used\t{quota}",
                    entry.user.name,
                    entry.vaults,
                    entry.devices,
                    human_size(entry.used_bytes),
                );
            }
        }
        UserCommand::Remove { name, yes } => {
            if !yes && !confirm(&format!("Delete user {name} with all vaults and files? [y/N] ")) {
                return Err("cancelled".into());
            }
            let shares = ShareStore::new(&data.data_dir);
            let vaults = admin::remove_user(&db, &blobs, &shares, &name).map_err(text)?;
            println!("Deleted user {name} and {vaults} vaults.");
        }
        UserCommand::ResetKey { name } => {
            let key = admin::reset_key(&db, &name).map_err(text)?;
            println!("New account key for {name}. Devices that are signed in stay signed in.");
            print_key(&key);
        }
        UserCommand::Quota { name, mb } => {
            admin::set_quota(&db, &name, megabytes(mb)).map_err(text)?;
            match mb {
                Some(mb) => println!("{name} may now store {mb} MiB."),
                None => println!("{name} has no storage limit now."),
            }
        }
        UserCommand::Devices { name } => {
            let devices = admin::list_devices(&db, &name).map_err(text)?;
            if devices.is_empty() {
                println!("{name} has no devices.");
            }
            for device in devices {
                let state = if device.revoked { "revoked" } else { "active" };
                println!("{}\t{}\t{state}", device.id, device.name);
            }
        }
        UserCommand::Revoke { name, device, all: _ } => {
            let count = admin::revoke_devices(&db, &name, device).map_err(text)?;
            println!("Signed out {count} devices of {name}.");
        }
    }
    Ok(())
}

fn export_vault(data: &DataArgs, user: &str, vault: &str, out: &std::path::Path) -> Result<(), String> {
    let db = Db::open(&db_path(&data.data_dir)).map_err(|e| e.to_string())?;
    let blobs = BlobStore::new(&data.data_dir);
    let vault_id = export::find_vault(&db, user, vault)?;
    if out.read_dir().is_ok_and(|mut entries| entries.next().is_some()) {
        return Err(format!("{} is not empty", out.display()));
    }
    let passphrase = match std::env::var("DOCKERSYNC_PASSPHRASE") {
        Ok(passphrase) => passphrase,
        Err(_) => rpassword::prompt_password("Vault passphrase: ").map_err(|e| e.to_string())?,
    };
    let report = export::export(&db, &blobs, &vault_id, &passphrase, out)?;
    println!("Wrote {} files to {}.", report.written, out.display());
    for problem in &report.failed {
        eprintln!("skipped: {problem}");
    }
    if report.failed.is_empty() {
        Ok(())
    } else {
        Err(format!("{} files could not be written", report.failed.len()))
    }
}

fn check_data(data: &DataArgs) -> Result<(), String> {
    let db = Db::open(&db_path(&data.data_dir)).map_err(|e| e.to_string())?;
    let report = check::check(&db, &BlobStore::new(&data.data_dir))?;
    for problem in &report.problems {
        eprintln!("{problem}");
    }
    println!(
        "Checked {} stored files, {} problems.",
        report.blobs,
        report.problems.len()
    );
    if report.problems.is_empty() {
        Ok(())
    } else {
        Err("the data folder has problems".into())
    }
}

fn print_key(key: &str) {
    println!();
    println!("    Account key: {key}");
    println!();
    println!("Enter it in the plugin together with the user name. It is not shown again.");
}

fn confirm(question: &str) -> bool {
    print!("{question}");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    let _ = std::io::stdin().read_line(&mut answer);
    matches!(answer.trim(), "y" | "Y" | "yes")
}

/// A plain HTTP request to the server in this container.
fn healthcheck(listen: SocketAddr, path: &str) -> Result<(), String> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, listen.port()));
    let timeout = Duration::from_secs(3);
    let mut stream = TcpStream::connect_timeout(&addr, timeout).map_err(|e| e.to_string())?;
    stream.set_read_timeout(Some(timeout)).map_err(|e| e.to_string())?;
    stream
        .write_all(format!("GET {path} HTTP/1.0\r\nHost: localhost\r\n\r\n").as_bytes())
        .map_err(|e| e.to_string())?;
    let mut response = String::new();
    let _ = stream.read_to_string(&mut response);
    if response.starts_with("HTTP/1.0 200") || response.starts_with("HTTP/1.1 200") {
        Ok(())
    } else {
        Err("the server did not answer with 200".into())
    }
}
