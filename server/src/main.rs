use simple_conversation_relay::{
    config::ServerConfig,
    logging, server,
    state::{AppState, Overrides},
};
use std::process::ExitCode;

async fn run() -> Result<(), String> {
    let config = ServerConfig::from_env().map_err(|e| e.to_string())?;
    tracing::info!(target: "Server", "Configuration loaded for {} environment", config.node_env);
    let port = config.port;
    let state = AppState::initialize(config, Overrides::default()).await?;
    let handle = server::start(state, port)?;
    // Node has no shutdown handler; the process simply dies on a signal. Parity is "SIGINT/SIGTERM stop it".
    tokio::select! {
        _ = handle.wait() => {}
        _ = shutdown_signal() => tracing::info!(target: "Server", "Shutting down"),
    }
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = tokio::signal::ctrl_c();
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("SIGTERM handler");
        tokio::select! { _ = ctrl_c => {}, _ = term.recv() => {} }
    }
    #[cfg(not(unix))]
    {
        let _ = ctrl_c.await;
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    logging::init();
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            tracing::error!(target: "Server", "Fatal error during startup: {message}");
            ExitCode::FAILURE
        }
    }
}
