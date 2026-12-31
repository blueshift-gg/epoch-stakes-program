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
        alerts::{Alerts, redact},
        config::{Args, Config},
        http::{Shared, router},
        run::{Context, run},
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

    close_leftover_buffers(&client, &config.rpc_url).await;

    let context = Context { network: config.network.clone(), low_balance: config.low_balance, rpc_url: config.rpc_url.clone() };
    let alerts = Alerts::new(&config.network, payer.pubkey());
    tokio::select! {
        never = run(client, shared, context, alerts, Notifier::new(config.telegram)) => match never {},
        signal = shutdown_signal() => {
            tracing::info!("{signal}: shutting down");
            ExitCode::SUCCESS
        }
    }
}

/// Close this payer's sigmabuffer buffers for the current and previous epoch
/// if a crash or a failed close left them open, refunding their rent. Best
/// effort: failures are logged and the next start tries again.
async fn close_leftover_buffers(client: &EpochStakesClient, rpc_url: &str) {
    if client.sigmabuffer.is_none() {
        return;
    }
    let epoch = match client.rpc().get_epoch_info().await {
        Ok(info) => info.epoch,
        Err(e) => {
            tracing::warn!("leftover buffers: reading the epoch: {}", redact(&e.to_string(), rpc_url));
            return;
        }
    };
    // The next epoch's too: a list prepared before a restart.
    for epoch in [epoch.saturating_sub(1), epoch, epoch + 1] {
        match client.close_leftover_sigmabuffer(epoch).await {
            Ok(Some(signature)) => tracing::info!("closed the leftover buffer for epoch {epoch}, signature {signature}"),
            Ok(None) => {}
            Err(e) => tracing::warn!("leftover buffer for epoch {epoch}: {}", redact(&e.to_string(), rpc_url)),
        }
    }
}

/// SIGTERM (k8s stopping the pod) or Ctrl-C.
async fn shutdown_signal() -> &'static str {
    let mut term = match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
        Ok(term) => term,
        Err(e) => {
            tracing::warn!("cannot listen for SIGTERM: {e}");
            let _ = tokio::signal::ctrl_c().await;
            return "SIGINT";
        }
    };
    tokio::select! {
        _ = term.recv() => "SIGTERM",
        _ = tokio::signal::ctrl_c() => "SIGINT",
    }
}
