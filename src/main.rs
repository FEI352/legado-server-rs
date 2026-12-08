use legado_server_rs::app::AppState;
use legado_server_rs::config::{LoadResult, ServerConfig};
use legado_server_rs::db::Database;
use std::net::SocketAddr;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("reset-password") {
        let Some(new_pw) = args.get(1).filter(|s| !s.trim().is_empty()) else {
            eprintln!("Usage: legado-server-rs reset-password <new-password>");
            std::process::exit(2);
        };
        let cfg = match ServerConfig::from_environment() {
            Ok(c) => c,
            Err(e) => {
                eprintln!("Config error: {e}");
                std::process::exit(2);
            }
        };
        let db = match Database::open(&cfg.database_path) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("Database error: {e}");
                std::process::exit(1);
            }
        };
        if let Err(e) = db.initialize(Some(new_pw)) {
            eprintln!("Database init error: {e}");
            std::process::exit(1);
        }
        if let Err(e) = db.reset_password(new_pw) {
            eprintln!("Reset password failed: {e}");
            std::process::exit(1);
        }
        println!("Admin password has been reset and all existing sessions invalidated.");
        return;
    }

    let config = match ServerConfig::load() {
        Ok(LoadResult::FirstRun(path)) => {
            println!("First run: generated default config file at {}", path.display());
            println!("Please configure auth.password (or set ADMIN_PASSWORD) and restart.");
            return;
        }
        Ok(LoadResult::Ready(cfg)) => cfg,
        Err(e) => {
            eprintln!("Configuration error: {e}");
            std::process::exit(2);
        }
    };

    let bind_addr = format!("{}:{}", config.host, config.port);
    let state = match AppState::initialize(config) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Startup error: {e}");
            std::process::exit(1);
        }
    };
    state.spawn_background_jobs();

    let router = state.router();
    let listener = match tokio::net::TcpListener::bind(&bind_addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("Failed to bind {bind_addr}: {e}");
            std::process::exit(1);
        }
    };

    tracing::info!("legado-server-rs listening on http://{}", bind_addr);

    if let Err(e) = axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await
    {
        eprintln!("Server error: {e}");
        std::process::exit(1);
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    tracing::info!("Received shutdown signal, exiting cleanly");
}
