//! Mainnet-scale check of the whole list pipeline in Mollusk, using today's
//! mainnet stake distribution (`tests/fixtures/mainnet.json`, refreshed by
//! `scripts/fetch-mainnet-fixture.sh`).
//!
//! The fixture's stakes come from `getVoteAccounts`, so they are a realistic
//! distribution (including real ties) rather than the exact onchain epoch
//! stakes. Mollusk serves them through `sol_get_epoch_stake`, and the test:
//!
//! 1. quotes every candidate (the staked set plus unstaked addresses) with
//!    the compiled program, in 4 KiB-sized batches,
//! 2. drops zero stakes and sorts with the SDK's `sort_canonical`,
//! 3. runs `update` on the result and checks what it stored, and
//! 4. checks `update` rejects a swapped tie, a swapped stake order, and a
//!    missing validator.
//!
//! Build the program first: `cargo build-sbf --manifest-path program/Cargo.toml`.

use {
    epoch_stakes_sdk::{
        CURRENT, ENTRY_LEN, HEADER_LEN, PREVIOUS, PROGRAM_ID, ProgramError,
        client::QUOTE_BATCH,
        instructions,
        list::{self, Entry},
        state::{EpochStakes, Threshold},
    },
    mollusk_svm::{Mollusk, result::ProgramResult},
    solana_account::Account,
    solana_program_error::ProgramError as RuntimeError,
    solana_pubkey::Pubkey,
    std::collections::HashMap,
};

struct Fixture {
    epoch: u64,
    stakes: Vec<(Pubkey, u64)>,
}

fn fixture() -> Fixture {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/mainnet.json");
    let json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let stakes = json["staked"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e[0].as_str().unwrap().parse().unwrap(), e[1].as_u64().unwrap()))
        .collect();
    Fixture { epoch: json["epoch"].as_u64().unwrap(), stakes }
}

fn mollusk(f: &Fixture) -> Mollusk {
    let mut mollusk = Mollusk::new(
        &PROGRAM_ID,
        concat!(env!("CARGO_MANIFEST_DIR"), "/../../target/deploy/epoch_stakes_program"),
    );
    mollusk.sysvars_mut().clock.epoch = f.epoch;
    mollusk.epoch_stake = f.stakes.iter().copied().collect::<HashMap<_, _>>();
    mollusk
}

fn account(owner: Pubkey, data: Vec<u8>) -> Account {
    Account { lamports: 1_000_000_000, data, owner, executable: false, rent_epoch: 0 }
}

fn state_account(len: usize) -> Account {
    account(PROGRAM_ID, vec![0; len])
}

/// Quote `addresses` through the compiled program, as the client does.
fn quote(mollusk: &Mollusk, addresses: &[Pubkey]) -> (u64, Vec<u64>) {
    let total = mollusk.process_instruction(&instructions::quote(&[]), &[]);
    assert_eq!(total.program_result, ProgramResult::Success);
    let total = instructions::decode_quote(&total.return_data, 0).unwrap()[0];

    let mut stakes = Vec::with_capacity(addresses.len());
    for batch in addresses.chunks(QUOTE_BATCH) {
        let r = mollusk.process_instruction(&instructions::quote(batch), &[]);
        assert_eq!(r.program_result, ProgramResult::Success);
        stakes.extend(instructions::decode_quote(&r.return_data, batch.len()).unwrap());
    }
    (total, stakes)
}

/// Run `update` with `entries` as the address list.
fn update(mollusk: &Mollusk, entries: &[Entry]) -> (ProgramResult, u64, Vec<u8>) {
    let list = Pubkey::new_unique();
    let len = HEADER_LEN + ENTRY_LEN * entries.len();
    let r = mollusk.process_instruction(
        &instructions::update(list, 0),
        &[
            (CURRENT, state_account(len)),
            (PREVIOUS, state_account(len)),
            (list, account(Pubkey::new_unique(), list::encode_addresses(entries))),
        ],
    );
    (r.program_result, r.compute_units_consumed, r.resulting_accounts[0].1.data.clone())
}

fn custom(e: ProgramError) -> ProgramResult {
    ProgramResult::Failure(RuntimeError::Custom(e as u32))
}

/// The canonical list, built exactly as `EpochStakesClient::build_list` does.
fn build_list(mollusk: &Mollusk, f: &Fixture) -> (u64, Vec<Entry>) {
    // Candidates: the staked set plus unstaked vote accounts (here, random
    // addresses), in an arbitrary order.
    let mut candidates: Vec<Pubkey> = f.stakes.iter().map(|s| s.0).collect();
    candidates.extend((0..200).map(|_| Pubkey::new_unique()));
    candidates.reverse();

    let (total, stakes) = quote(mollusk, &candidates);
    let mut entries: Vec<Entry> = candidates
        .into_iter()
        .zip(stakes)
        .filter(|(_, stake)| *stake > 0)
        .map(|(address, stake)| Entry { address, stake })
        .collect();
    list::sort_canonical(&mut entries);
    (total, entries)
}

#[test]
fn mainnet_distribution_round_trips() {
    let f = fixture();
    let mollusk = mollusk(&f);
    let (total, entries) = build_list(&mollusk, &f);

    // The quotes matched the fixture exactly, and the list is complete.
    assert_eq!(total, f.stakes.iter().map(|s| s.1).sum::<u64>());
    assert_eq!(entries.len(), f.stakes.len());
    assert_eq!(entries.iter().map(|e| e.stake).sum::<u64>(), total);
    assert!(list::is_canonical(&entries));

    let (result, cu, data) = update(&mollusk, &entries);
    assert_eq!(result, ProgramResult::Success);
    println!("epoch {}: {} validators, update used {cu} CU", f.epoch, entries.len());

    // Stored set: same entries, same order, header consistent.
    let stored = EpochStakes::decode(&data).unwrap();
    assert_eq!((stored.epoch, stored.total_stake), (f.epoch, total));
    assert_eq!(stored.entries().collect::<Vec<_>>(), entries);

    // Each index is the first prefix meeting its threshold.
    for threshold in [Threshold::AlpenglowSlow, Threshold::Supermajority, Threshold::AlpenglowFast] {
        let index = stored.threshold_index(threshold);
        let prefix = |n: usize| stored.stakes[..n].iter().sum::<u64>();
        assert!(threshold.is_met(prefix(index + 1), total), "{threshold:?}");
        assert!(index == 0 || !threshold.is_met(prefix(index), total), "{threshold:?}");
        println!("  {threshold:?}: top {} validators", index + 1);
    }
}

#[test]
fn mainnet_distribution_rejects_bad_lists() {
    let f = fixture();
    let mollusk = mollusk(&f);
    let (_, entries) = build_list(&mollusk, &f);

    // Real ties: equal stakes must be ordered by address ascending.
    let ties: Vec<usize> = (1..entries.len()).filter(|&i| entries[i - 1].stake == entries[i].stake).collect();
    assert!(!ties.is_empty(), "fixture has no tied stakes to test");
    println!("{} adjacent ties in the fixture", ties.len());
    for &i in &ties {
        let mut swapped = entries.clone();
        swapped.swap(i - 1, i);
        assert_eq!(update(&mollusk, &swapped).0, custom(ProgramError::InvalidOrder), "tie at {i}");
    }

    // A stake out of order.
    let mut swapped = entries.clone();
    swapped.swap(0, 1);
    assert_eq!(update(&mollusk, &swapped).0, custom(ProgramError::InvalidOrder));

    // A validator missing, even the smallest one.
    let mut missing = entries.clone();
    missing.pop();
    assert_eq!(update(&mollusk, &missing).0, custom(ProgramError::StakeMismatch));

    // A duplicate in place of the missing one.
    let mut duplicate = entries.clone();
    let last = duplicate.len() - 1;
    duplicate[last] = duplicate[last - 1];
    assert_eq!(update(&mollusk, &duplicate).0, custom(ProgramError::InvalidOrder));
}
