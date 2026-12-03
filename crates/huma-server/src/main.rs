//! Runnable single-binary entrypoint for `huma-server` (Phase 4 Enterprise Sync Catalog Server).
//!
//! Configuration via environment variables (with optional CLI overrides):
//! - `HUMA_SERVER_BIND` (default: `127.0.0.1:8787`)
//! - `HUMA_SERVER_DATABASE_URL` (`sqlite://./huma-server.db` or `postgres://...`)
//! - `HUMA_SERVER_DEFAULT_ORG` (default: `default`)
//! - `HUMA_SERVER_ADMIN_TOKEN` (optional bootstrap `OrgAdmin` bearer token)
//! - `HUMA_SERVER_S3_BUCKET`, `HUMA_SERVER_S3_REGION`, `HUMA_SERVER_S3_ENDPOINT`,
//!   `HUMA_SERVER_S3_PREFIX`, `HUMA_SERVER_S3_PATH_STYLE`, `HUMA_SERVER_S3_ACCESS_KEY_ID`,
//!   `HUMA_SERVER_S3_SECRET_ACCESS_KEY`, `HUMA_SERVER_S3_SESSION_TOKEN`,
//!   `HUMA_SERVER_S3_PRESIGN_TTL_SECS`

use huma_server::{build_router, build_server_state, ServerConfig, SERVER_PROTOCOL_VERSION};
use std::env;
use tokio::net::TcpSocket;
use tracing::{error, info};
use tracing_subscriber::EnvFilter;

fn print_help() {
    println!(
        "huma-server v{} (protocol v{})\n\
         \n\
         USAGE:\n\
           huma-server [OPTIONS]\n\
         \n\
         OPTIONS:\n\
           --bind <ADDR>            Bind address (env: HUMA_SERVER_BIND, default: 127.0.0.1:8787)\n\
           --database-url <URL>     Database URL: sqlite://... or postgres://... (env: HUMA_SERVER_DATABASE_URL)\n\
           --default-org <ORG>      Default org ID for bootstrap admin (env: HUMA_SERVER_DEFAULT_ORG)\n\
           --admin-token <TOKEN>    Bootstrap OrgAdmin bearer token (env: HUMA_SERVER_ADMIN_TOKEN)\n\
           --s3-bucket <BUCKET>     Enterprise S3/R2/MinIO/OSS bucket (env: HUMA_SERVER_S3_BUCKET)\n\
           --s3-endpoint <URL>      Custom S3-compatible endpoint URL (env: HUMA_SERVER_S3_ENDPOINT)\n\
           --s3-region <REGION>     S3 signing region (env: HUMA_SERVER_S3_REGION)\n\
           -h, --help               Print this help message\n\
           -V, --version            Print version information",
        env!("CARGO_PKG_VERSION"),
        SERVER_PROTOCOL_VERSION
    );
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        print_help();
        return;
    }
    if args.iter().any(|a| a == "-V" || a == "--version") {
        println!(
            "huma-server {} (protocol v{})",
            env!("CARGO_PKG_VERSION"),
            SERVER_PROTOCOL_VERSION
        );
        return;
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("huma_server=info,tower_http=info")),
        )
        .init();

    let config = match ServerConfig::from_env_and_args(args) {
        Ok(cfg) => cfg,
        Err(err) => {
            error!("configuration error: {err}");
            std::process::exit(2);
        }
    };

    let state = match build_server_state(&config).await {
        Ok(s) => s,
        Err(err) => {
            error!("failed initializing server state: {err}");
            std::process::exit(1);
        }
    };

    let driver = state.store.driver_name();
    let app = build_router(state);

    let socket = match if config.bind.is_ipv4() {
        TcpSocket::new_v4()
    } else {
        TcpSocket::new_v6()
    } {
        Ok(s) => s,
        Err(err) => {
            error!("failed creating TCP socket: {err}");
            std::process::exit(1);
        }
    };
    let _ = socket.set_reuseaddr(true);
    if let Err(err) = socket.bind(config.bind) {
        error!("failed binding to {}: {err}", config.bind);
        std::process::exit(1);
    }
    let listener = match socket.listen(2048) {
        Ok(l) => l,
        Err(err) => {
            error!("failed listening on {}: {err}", config.bind);
            std::process::exit(1);
        }
    };
    let local_addr = listener.local_addr().unwrap_or(config.bind);

    info!(
        bind = %local_addr,
        driver = driver,
        protocol = SERVER_PROTOCOL_VERSION,
        "huma-server started"
    );

    if let Err(err) = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
    {
        error!("server runtime error: {err}");
        std::process::exit(1);
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    info!("shutdown signal received, draining connections");
}
