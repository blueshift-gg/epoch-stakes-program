//! Leaves a sigmabuffer buffer open for EPOCH, as a crank that died midway
//! would, so tests can check that it gets closed. Local validators only.
//!
//! `RPC_URL=http://127.0.0.1:8899 PAYER=payer.json SIGMABUFFER=<program> EPOCH=3 cargo run --example open_buffer`

use {
    epoch_stakes_sdk::{client::EpochStakesClient, instructions::sigmabuffer},
    solana_commitment_config::CommitmentConfig,
    solana_keypair::Keypair,
    solana_pubkey::Pubkey,
    solana_rpc_client::nonblocking::rpc_client::RpcClient,
    solana_signer::Signer,
    solana_transaction::Transaction,
};

#[tokio::main]
async fn main() {
    let env = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name}"));
    let bytes: Vec<u8> = serde_json::from_str(&std::fs::read_to_string(env("PAYER")).unwrap()).unwrap();
    let payer = Keypair::try_from(bytes.as_slice()).unwrap();
    let program: Pubkey = env("SIGMABUFFER").parse().unwrap();
    let epoch: u64 = env("EPOCH").parse().unwrap();
    let rpc = RpcClient::new_with_commitment(env("RPC_URL"), CommitmentConfig::confirmed());

    let seed = EpochStakesClient::sigmabuffer_seed(epoch);
    let space = 32 * 4;
    let lamports = rpc.get_minimum_balance_for_rent_exemption(space).await.unwrap();
    let create = sigmabuffer::create(payer.pubkey(), &seed, lamports, space as u64, program);
    let blockhash = rpc.get_latest_blockhash().await.unwrap();
    let tx = Transaction::new_signed_with_payer(&[create], Some(&payer.pubkey()), &[&payer], blockhash);
    rpc.send_and_confirm_transaction(&tx).await.unwrap();
    println!("{}", sigmabuffer::buffer_address(&payer.pubkey(), &seed, &program));
}
