//! `epoch-stakes-service`: keep the epoch stakes program's `current` set on
//! the clock epoch for one network, alert on Telegram, and serve `/health`
//! and `/metrics`.
//!
//! ```text
//! RPC_URL=https://api.devnet.solana.com CRANK_KEYPAIR=~/keys/crank.json NETWORK=devnet \
//!   SIGMABUFFER=<program> epoch-stakes-service
//! ```

use {
    clap::Parser,
    epoch_stakes_sdk::{cli::load_keypair, client::EpochStakesClient},
    epoch_stakes_service::{
        alerts::Alerts,
        config::{Args, Config},
        http::{Shared, router},
        run::run,
        telegram::Notifier,
    },
    solana_signer::Signer,
    std::{process::ExitCode, sync::Arc},
    tracing_subscriber::EnvFilter,
};

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        // Plain text in pod logs; colors only on a terminal.
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stdout()))
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .init();

    let config = match Config::from_args(Args::parse()) {
        Ok(config) => config,
        Err(e) => {
            tracing::error!("configuration: {e}");
            return ExitCode::FAILURE;
        }
    };
    // Never log the keypair itself: the error names only the path or the parse failure.
    let payer = match load_keypair(&config.keypair) {
        Ok(keypair) => Arc::new(keypair),
        Err(e) => {
            tracing::error!("CRANK_KEYPAIR: {e}");
            return ExitCode::FAILURE;
        }
    };

    let mut client = EpochStakesClient::new(config.rpc_url.clone(), payer.clone());
    client.priority_fee = config.priority_fee;
    client.quote_batch = config.quote_batch;
    client.sigmabuffer = config.sigmabuffer;
    match config.sigmabuffer {
        Some(program) => tracing::info!("cranking {} as {} via sigmabuffer {program}", config.network, payer.pubkey()),
        None => tracing::info!("cranking {} as {} via a loader-v3 buffer", config.network, payer.pubkey()),
    }
    if config.telegram.is_none() {
        tracing::info!("TELEGRAM_BOT_TOKEN / TELEGRAM_CHAT_ID not set: alerts go to the log only");
    }

    let shared = Arc::new(Shared {
        network: config.network.clone(),
        low_balance: config.low_balance,
        status: Default::default(),
    });
    let listener = match tokio::net::TcpListener::bind(("0.0.0.0", config.port)).await {
        Ok(listener) => listener,
        Err(e) => {
            tracing::error!("binding port {}: {e}", config.port);
            return ExitCode::FAILURE;
        }
    };
    tracing::info!("serving /health and /metrics on port {}", config.port);
    let app = router(shared.clone());
    tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, app).await {
            tracing::error!("HTTP server stopped: {e}");
        }
        // Without the server the uptime monitor sees nothing: let k8s restart us.
        std::process::exit(1);
    });

    run(client, shared, Alerts::new(&config.network, payer.pubkey()), Notifier::new(config.telegram)).await
}
