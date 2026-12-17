use std::net::SocketAddr;
use std::path::PathBuf;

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
}

#[derive(Debug, Clone)]
pub struct Config {
    pub data_dir: PathBuf,
    pub listen: SocketAddr,
    pub max_file_bytes: u64,
    pub history_days: u32,
    pub history_days_max: u32,
}

impl Config {
    pub fn new(data: &DataArgs, serve: &ServeArgs) -> Self {
        let history_days_max = serve.history_days_max.max(1);
        Self {
            data_dir: data.data_dir.clone(),
            listen: serve.listen,
            max_file_bytes: serve.max_file_mb.max(1) * 1024 * 1024,
            history_days: serve.history_days.min(history_days_max),
            history_days_max,
        }
    }

    pub fn db_path(&self) -> PathBuf {
        db_path(&self.data_dir)
    }
}

pub fn db_path(data_dir: &std::path::Path) -> PathBuf {
    data_dir.join("dockersync.db")
}
