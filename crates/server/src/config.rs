use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use clap::Args;

/// Where the data lives. Shared by every command.
#[derive(Debug, Clone, Args)]
pub struct DataArgs {
    /// Folder that holds the database, blobs and shared pages.
    #[arg(long = "data", env = "DOCKERSYNC_DATA", default_value = "/data", global = true)]
    pub data_dir: PathBuf,
}

#[derive(Debug, Clone, Args)]
pub struct ServeArgs {
    /// Address of the sync API.
    #[arg(long, env = "DOCKERSYNC_LISTEN", default_value = "0.0.0.0:8080")]
    pub listen: SocketAddr,

    /// Largest file a client may upload, in MiB (size after encryption).
    #[arg(long, env = "DOCKERSYNC_MAX_FILE_MB", default_value_t = 200)]
    pub max_file_mb: u64,

    /// Days of history a new vault keeps.
    #[arg(long, env = "DOCKERSYNC_HISTORY_DAYS", default_value_t = 30)]
    pub history_days: u32,

    /// Most days of history a vault owner may ask for.
    #[arg(long, env = "DOCKERSYNC_HISTORY_DAYS_MAX", default_value_t = 365)]
    pub history_days_max: u32,

    /// Public address of the share pages, for example https://share.example.com.
    /// Sharing is off, and the share port closed, while this is not set.
    #[arg(long, env = "DOCKERSYNC_SHARE_URL")]
    pub share_url: Option<String>,

    #[command(flatten)]
    pub share: ShareArgs,

    #[command(flatten)]
    pub limits: LimitArgs,
}

#[derive(Debug, Clone, Args)]
pub struct ShareArgs {
    /// Address the share pages are served on.
    #[arg(long, env = "DOCKERSYNC_SHARE_LISTEN", default_value = "0.0.0.0:8081")]
    pub share_listen: SocketAddr,
}

#[derive(Debug, Clone, Args)]
pub struct ServeShareArgs {
    #[command(flatten)]
    pub share: ShareArgs,

    #[command(flatten)]
    pub limits: LimitArgs,
}

#[derive(Debug, Clone, Args)]
pub struct LimitArgs {
    /// Most connections open at once, on each port. Further ones wait.
    #[arg(long, env = "DOCKERSYNC_MAX_CONNECTIONS", default_value_t = 256)]
    pub max_connections: usize,
}

/// What keeps slow or greedy clients from tying the server up.
#[derive(Debug, Clone)]
pub struct Limits {
    /// Most connections open at once, on each port.
    pub max_connections: usize,
    /// How long a client may take to send the head of a request. A connection
    /// that is kept open may wait this long for its next request too.
    pub head_timeout: Duration,
    /// How long a request may take to be answered. Not for uploads, which
    /// take as long as the file needs.
    pub request_timeout: Duration,
    /// How long an upload may go without a byte arriving.
    pub upload_idle_timeout: Duration,
    /// Most live connections that have not signed in yet.
    pub max_live_waiting: usize,
    /// How long a live connection may take to sign in.
    pub live_auth_timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_connections: 256,
            head_timeout: Duration::from_secs(60),
            request_timeout: Duration::from_secs(60),
            upload_idle_timeout: Duration::from_secs(60),
            max_live_waiting: 32,
            live_auth_timeout: Duration::from_secs(10),
        }
    }
}

impl Limits {
    pub fn new(args: &LimitArgs) -> Self {
        Self {
            max_connections: args.max_connections.clamp(1, 1_000_000),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub data_dir: PathBuf,
    pub listen: SocketAddr,
    pub max_file_bytes: u64,
    pub history_days: u32,
    pub history_days_max: u32,
    pub share_listen: SocketAddr,
    /// Public address of the share pages, without a slash at the end. None
    /// means sharing is off.
    pub share_url: Option<String>,
    pub limits: Limits,
}

impl Config {
    pub fn new(data: &DataArgs, serve: &ServeArgs) -> Result<Self, String> {
        let history_days_max = serve.history_days_max.max(1);
        let share_url = match serve.share_url.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(url) if url.starts_with("https://") || url.starts_with("http://") => {
                Some(url.trim_end_matches('/').to_owned())
            }
            Some(url) => {
                return Err(format!(
                    "the share address must start with https:// or http://, got {url}"
                ));
            }
        };
        Ok(Self {
            data_dir: data.data_dir.clone(),
            listen: serve.listen,
            max_file_bytes: serve.max_file_mb.max(1) * 1024 * 1024,
            history_days: serve.history_days.min(history_days_max),
            history_days_max,
            share_listen: serve.share.share_listen,
            share_url,
            limits: Limits::new(&serve.limits),
        })
    }

    pub fn db_path(&self) -> PathBuf {
        db_path(&self.data_dir)
    }
}

pub fn db_path(data_dir: &std::path::Path) -> PathBuf {
    data_dir.join("dockersync.db")
}
