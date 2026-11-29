//! XBA server binary: tracing init, environment-based configuration, and the
//! Axum server (PRD section 4).

use tracing_subscriber::EnvFilter;
use xba::server::{self, config_from_env};

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let config = match config_from_env() {
        Ok(config) => config,
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(1);
        }
    };
    tracing::info!(
        host = %config.host,
        port = config.port,
        db_path = %config.db_path.display(),
        static_dir = %config.static_dir.display(),
        max_body_bytes = config.max_body_bytes,
        max_browser_sessions = config.max_browser_sessions,
        "starting XBA server"
    );

    if let Err(err) = server::run(config).await {
        tracing::error!(error = %err, "server stopped");
        eprintln!("server error: {err}");
        std::process::exit(1);
    }
}
