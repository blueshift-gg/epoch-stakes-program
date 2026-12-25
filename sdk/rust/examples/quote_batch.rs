//! Quotes N random addresses in one 4 KiB v1 transaction (no fallback), then
//! through `quote` (with fallback).
//!
//! `RPC_URL=http://127.0.0.1:8899 PAYER=payer.json N=120 cargo run --example quote_batch`

use {
    epoch_stakes_sdk::client::EpochStakesClient,
    solana_keypair::Keypair,
    solana_pubkey::Pubkey,
    std::sync::Arc,
};

#[tokio::main]
async fn main() {
    let url = std::env::var("RPC_URL").expect("RPC_URL");
    let bytes: Vec<u8> = serde_json::from_str(&std::fs::read_to_string(std::env::var("PAYER").expect("PAYER")).unwrap()).unwrap();
    let n: usize = std::env::var("N").map_or(120, |n| n.parse().unwrap());
    let client = EpochStakesClient::new(url, Arc::new(Keypair::try_from(bytes.as_slice()).unwrap()));
    let addresses: Vec<Pubkey> = (0..n).map(|_| Pubkey::new_unique()).collect();
    match client.quote_batched(&addresses, n, true).await {
        Ok(stakes) => println!("v1: quoted {} addresses in one simulation", stakes.len()),
        Err(e) => println!("v1: rejected: {e}"),
    }
    let stakes = client.quote(&addresses).await.expect("quote");
    println!("quote (with fallback): {} addresses; total stake {}", stakes.len(), client.total_stake().await.unwrap());
}
