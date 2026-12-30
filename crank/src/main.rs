//! `epoch-stakes-crank`: publish the current epoch's stake set if it isn't
//! already, once (`--watch` to keep doing it).
//!
//! ```text
//! epoch-stakes-crank --url https://api.devnet.solana.com --keypair ~/.config/solana/crank.json
//! CRANK_KEYPAIR='[12,34,...]' RPC_URL=... epoch-stakes-crank --watch 600
//! # Just this epoch's canonical address list, as raw 32-byte addresses:
//! epoch-stakes-crank --keypair ... --dump-list list.bin
//! ```

use {
    clap::Parser,
    epoch_stakes_sdk::{
        cli::{load_keypair, optional_pubkey},
        client::{CrankOutcome, EpochStakesClient},
    },
    solana_signer::Signer,
    std::{process::ExitCode, sync::Arc, time::Duration},
};

#[derive(Parser)]
#[command(version, about)]
struct Args {
    /// RPC endpoint.
    #[arg(long, env = "RPC_URL", default_value = "https://api.devnet.solana.com")]
    url: String,
    /// Fee payer: a keypair file path, or the JSON byte array itself.
    #[arg(long, env = "CRANK_KEYPAIR")]
    keypair: String,
    /// Priority fee in micro-lamports per compute unit.
    #[arg(long, env = "PRIORITY_FEE")]
    priority_fee: Option<u64>,
    /// Addresses per `quote` simulation. Above 32 they go in 4 KiB v1
    /// transactions (120 fits), falling back to v0 batches of 32 if the
    /// cluster rejects v1.
    #[arg(long, env = "QUOTE_BATCH", default_value_t = epoch_stakes_sdk::client::QUOTE_BATCH)]
    quote_batch: usize,
    /// Your sigmabuffer deployment, with this keypair as its authority. The
    /// list is uploaded there instead of to a loader-v3 buffer.
    #[arg(long, env = "SIGMABUFFER", value_name = "PROGRAM")]
    sigmabuffer: Option<String>,
    /// Keep running, checking every N seconds.
    #[arg(long, value_name = "SECONDS")]
    watch: Option<u64>,
    /// Don't crank: write this epoch's canonical list (raw 32-byte addresses,
    /// stake desc then address asc) to PATH, or stdout for `-`, and exit.
    /// Sends no transactions; the keypair is only the simulation fee payer.
    #[arg(long, value_name = "PATH", conflicts_with = "watch")]
    dump_list: Option<String>,
}

async fn dump_list(client: &EpochStakesClient, path: &str) -> Result<(), String> {
    use std::io::Write;
    let list = client.build_list().await.map_err(|e| e.to_string())?;
    let bytes = epoch_stakes_sdk::list::encode_addresses(&list.entries);
    if path == "-" {
        std::io::stdout().write_all(&bytes).map_err(|e| e.to_string())?;
    } else {
        std::fs::write(path, &bytes).map_err(|e| format!("writing {path}: {e}"))?;
    }
    eprintln!(
        "epoch {}: {} vote accounts, total stake {}, {} bytes",
        list.epoch,
        list.entries.len(),
        list.total_stake,
        bytes.len()
    );
    Ok(())
}

async fn run_once(client: &EpochStakesClient) -> bool {
    match client.crank().await {
        Ok(CrankOutcome::UpToDate { epoch }) => {
            println!("up to date: epoch {epoch}");
            true
        }
        Ok(CrankOutcome::Updated { list, signature, buffer_left_open }) => {
            println!("updated: epoch {}, {} vote accounts, signature {signature}", list.epoch, list.entries.len());
            if let Some(e) = buffer_left_open {
                eprintln!("warning: the buffer was left open (rerun to close it): {e}");
            }
            true
        }
        Err(e) => {
            eprintln!("crank failed: {e}");
            false
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = Args::parse();
    let payer = match load_keypair(&args.keypair) {
        Ok(k) => Arc::new(k),
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let mut client = EpochStakesClient::new(args.url.clone(), payer.clone());
    client.priority_fee = args.priority_fee;
    client.quote_batch = args.quote_batch;
    // An unset CI variable arrives as an empty string.
    match optional_pubkey(args.sigmabuffer.as_deref()) {
        Ok(program) => client.sigmabuffer = program,
        Err(e) => {
            eprintln!("invalid --sigmabuffer: {e}");
            return ExitCode::FAILURE;
        }
    }

    if let Some(path) = &args.dump_list {
        return match dump_list(&client, path).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("dump failed: {e}");
                ExitCode::FAILURE
            }
        };
    }
    match client.sigmabuffer {
        Some(program) => println!("cranking {} as {} via sigmabuffer {program}", args.url, payer.pubkey()),
        None => println!("cranking {} as {} via a loader-v3 buffer", args.url, payer.pubkey()),
    }

    match args.watch {
        None => {
            if run_once(&client).await { ExitCode::SUCCESS } else { ExitCode::FAILURE }
        }
        Some(seconds) => loop {
            run_once(&client).await;
            tokio::time::sleep(Duration::from_secs(seconds)).await;
        },
    }
}
