//! Integration tests. Build first: `cargo build-sbf && cargo test`.

use {
    epoch_stakes_program as program,
    mollusk_svm::{
        Mollusk, program::keyed_account_for_system_program, result::ProgramResult,
    },
    solana_account::Account,
    solana_instruction::{AccountMeta, Instruction},
    solana_program_error::ProgramError,
    solana_pubkey::Pubkey,
};

const PROGRAM_ID: Pubkey = Pubkey::new_from_array(program::ID.to_bytes());
const CURRENT: Pubkey = Pubkey::new_from_array(program::CURRENT.to_bytes());
const PREVIOUS: Pubkey = Pubkey::new_from_array(program::PREVIOUS.to_bytes());

const H: usize = program::HEADER_LEN;

fn mollusk() -> Mollusk {
    Mollusk::new(&PROGRAM_ID, concat!(env!("CARGO_MANIFEST_DIR"), "/../target/deploy/epoch_stakes_program"))
}

fn err(e: program::Error) -> ProgramResult {
    ProgramResult::Failure(ProgramError::Custom(e as u32))
}

fn state_account(data: Vec<u8>) -> Account {
    Account {
        lamports: 1_000_000_000,
        data,
        owner: PROGRAM_ID,
        executable: false,
        rent_epoch: 0,
    }
}

fn list_account(addresses: &[Pubkey]) -> Account {
    Account {
        lamports: 1_000_000_000,
        data: addresses.iter().flat_map(|a| a.to_bytes()).collect(),
        owner: Pubkey::new_unique(),
        executable: false,
        rent_epoch: 0,
    }
}

fn update_ix(list: Pubkey) -> Instruction {
    Instruction::new_with_bytes(
        PROGRAM_ID,
        &[program::instructions::discriminator::UPDATE],
        vec![
            AccountMeta::new(CURRENT, false),
            AccountMeta::new(PREVIOUS, false),
            AccountMeta::new_readonly(list, false),
        ],
    )
}

fn grow_ix(payer: Pubkey, target_len: u32) -> Instruction {
    let mut data = vec![program::instructions::discriminator::GROW];
    data.extend_from_slice(&target_len.to_le_bytes());
    Instruction::new_with_bytes(
        PROGRAM_ID,
        &data,
        vec![
            AccountMeta::new(payer, true),
            AccountMeta::new(CURRENT, false),
            AccountMeta::new(PREVIOUS, false),
            AccountMeta::new_readonly(keyed_account_for_system_program().0, false),
        ],
    )
}

/// Canonical ordering: stake desc, then address asc.
fn canonical(stakes: &[(Pubkey, u64)]) -> Vec<(Pubkey, u64)> {
    let mut v = stakes.to_vec();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.to_bytes().cmp(&b.0.to_bytes())));
    v
}

struct Decoded {
    epoch: u64,
    total: u64,
    count: u16,
    supermajority_index: u16,
    ag_fast_index: u16,
    ag_slow_index: u16,
    entries: Vec<(Pubkey, u64)>,
}

fn decode(data: &[u8]) -> Decoded {
    let u = |o: usize| u64::from_le_bytes(data[o..o + 8].try_into().unwrap());
    let u16_at = |o: usize| u16::from_le_bytes(data[o..o + 2].try_into().unwrap());
    let count = u16_at(program::OFFSET_COUNT);
    let n = count as usize;
    let entries = (0..n)
        .map(|i| {
            let stake = u(H + 8 * i);
            let a = H + 8 * n + 32 * i;
            (Pubkey::new_from_array(data[a..a + 32].try_into().unwrap()), stake)
        })
        .collect();
    let used = H + 40 * n;
    assert!(data[used..].iter().all(|b| *b == 0), "tail must be zero");
    Decoded {
        epoch: u(program::OFFSET_EPOCH),
        total: u(program::OFFSET_TOTAL_STAKE),
        count,
        supermajority_index: u16_at(program::OFFSET_SUPERMAJORITY_INDEX),
        ag_slow_index: u16_at(program::OFFSET_AG_SLOW_INDEX),
        ag_fast_index: u16_at(program::OFFSET_AG_FAST_INDEX),
        entries, }
}

/// A deterministic validator set with some equal stakes.
fn validators(n: usize) -> Vec<(Pubkey, u64)> {
    (0..n)
        .map(|i| (Pubkey::new_unique(), 1_000 + ((i as u64 * 7919) % 50) * 100))
        .collect()
}

struct Env {
    mollusk: Mollusk,
    current: Account,
    previous: Account,
}

impl Env {
    fn new(epoch: u64, stakes: &[(Pubkey, u64)], size: usize) -> Self {
        let mut mollusk = mollusk();
        mollusk.sysvars_mut().clock.epoch = epoch;
        mollusk.epoch_stake = stakes.iter().cloned().collect();
        Self {
            mollusk,
            current: state_account(vec![0; size]),
            previous: state_account(vec![0; size]),
        }
    }

    fn update(&mut self, addresses: &[Pubkey]) -> (ProgramResult, u64) {
        let list = Pubkey::new_unique();
        let r = self.mollusk.process_instruction(
            &update_ix(list),
            &[
                (CURRENT, self.current.clone()),
                (PREVIOUS, self.previous.clone()),
                (list, list_account(addresses)),
            ],
        );
        if r.program_result == ProgramResult::Success {
            self.current = r.resulting_accounts[0].1.clone();
            self.previous = r.resulting_accounts[1].1.clone();
        }
        (r.program_result, r.compute_units_consumed)
    }
}

fn addrs(v: &[(Pubkey, u64)]) -> Vec<Pubkey> {
    v.iter().map(|x| x.0).collect()
}

#[test]
fn pda_constants_match() {
    let (c, cb) = Pubkey::find_program_address(&[b"stake", b"current"], &PROGRAM_ID);
    let (p, pb) = Pubkey::find_program_address(&[b"stake", b"previous"], &PROGRAM_ID);
    assert_eq!((c, cb), (CURRENT, program::CURRENT_BUMP));
    assert_eq!((p, pb), (PREVIOUS, program::PREVIOUS_BUMP));
}

#[test]
fn update_writes_canonical_set() {
    let set = validators(50);
    let sorted = canonical(&set);
    let mut env = Env::new(10, &set, H + 40 * 64);

    let (r, cu) = env.update(&addrs(&sorted));
    assert_eq!(r, ProgramResult::Success);
    println!("update with 50 validators: {cu} CU");

    let d = decode(&env.current.data);
    let total: u64 = set.iter().map(|x| x.1).sum();
    assert_eq!(d.epoch, 10);
    assert_eq!(d.total, total);
    assert_eq!(d.count, 50);
    assert_eq!(d.entries, sorted);

    let first_crossing = |crossed: &dyn Fn(u128, u128) -> bool| {
        let mut acc = 0u128;
        sorted
            .iter()
            .position(|x| {
                acc += x.1 as u128;
                crossed(acc, total as u128)
            })
            .unwrap() as u16
    };
    assert_eq!(d.supermajority_index, first_crossing(&|c, t| c * 3 > t * 2));
    assert_eq!(d.ag_fast_index, first_crossing(&|c, t| c * 5 >= t * 4));
    assert_eq!(d.ag_slow_index, first_crossing(&|c, t| c * 5 >= t * 3));
    assert!(d.ag_slow_index <= d.supermajority_index);
    assert!(d.supermajority_index <= d.ag_fast_index);

    // Previous was invalidated (no adjacent prior epoch).
    assert!(env.previous.data.iter().all(|b| *b == 0));
}

#[test]
fn rejects_missing_validator() {
    let set = validators(10);
    let sorted = canonical(&set);
    let mut env = Env::new(10, &set, 1024);
    let (r, _) = env.update(&addrs(&sorted[..9]));
    assert_eq!(r, err(program::Error::StakeMismatch));
}

#[test]
fn rejects_duplicate() {
    let set = validators(10);
    let sorted = canonical(&set);
    let mut env = Env::new(10, &set, 1024);
    let mut list = addrs(&sorted);
    list.insert(3, list[3]);
    let (r, _) = env.update(&list);
    assert_eq!(r, err(program::Error::InvalidOrder));
}

#[test]
fn rejects_wrong_order() {
    let set = validators(10);
    let sorted = canonical(&set);
    let mut env = Env::new(10, &set, 1024);
    let mut list = addrs(&sorted);
    list.swap(0, 9);
    let (r, _) = env.update(&list);
    assert_eq!(r, err(program::Error::InvalidOrder));
}

#[test]
fn rejects_wrong_tie_break() {
    let (a, b, c) = (Pubkey::new_unique(), Pubkey::new_unique(), Pubkey::new_unique());
    let set = vec![(a, 500), (b, 500), (c, 100)];
    let sorted = canonical(&set);
    let mut env = Env::new(10, &set, 1024);
    let mut list = addrs(&sorted);
    list.swap(0, 1); // equal stakes, but address order is now descending
    let (r, _) = env.update(&list);
    assert_eq!(r, err(program::Error::InvalidOrder));
    // The canonical order passes.
    assert_eq!(env.update(&addrs(&sorted)).0, ProgramResult::Success);
}

#[test]
fn rejects_zero_stake_address() {
    let set = validators(5);
    let mut list = addrs(&canonical(&set));
    list.push(Pubkey::new_unique());
    let mut env = Env::new(10, &set, 1024);
    let (r, _) = env.update(&list);
    assert_eq!(r, err(program::Error::ZeroStake));
}

#[test]
fn rejects_bad_list_length() {
    let set = validators(2);
    let env = Env::new(10, &set, 1024);
    let list = Pubkey::new_unique();
    let mut acc = list_account(&addrs(&canonical(&set)));
    acc.data.pop();
    let r = env.mollusk.process_instruction(
        &update_ix(list),
        &[(CURRENT, env.current.clone()), (PREVIOUS, env.previous.clone()), (list, acc)],
    );
    assert_eq!(r.program_result, err(program::Error::InvalidAddressList));
}

#[test]
fn rejects_too_small_account() {
    let set = validators(10);
    let mut env = Env::new(10, &set, H + 40 * 9);
    let (r, _) = env.update(&addrs(&canonical(&set)));
    assert_eq!(r, err(program::Error::AccountTooSmall));
}

#[test]
fn rejects_swapped_state_accounts() {
    let set = validators(3);
    let env = Env::new(10, &set, 1024);
    let list = Pubkey::new_unique();
    let mut ix = update_ix(list);
    ix.accounts.swap(0, 1);
    let r = env.mollusk.process_instruction(
        &ix,
        &[
            (PREVIOUS, env.previous.clone()),
            (CURRENT, env.current.clone()),
            (list, list_account(&addrs(&canonical(&set)))),
        ],
    );
    assert_eq!(r.program_result, err(program::Error::InvalidAccount));
}

#[test]
fn once_per_epoch_then_rotates() {
    let set = validators(20);
    let sorted = canonical(&set);
    let mut env = Env::new(10, &set, 2048);
    assert_eq!(env.update(&addrs(&sorted)).0, ProgramResult::Success);
    let epoch10 = env.current.data.clone();

    // Same epoch: rejected even with a valid list.
    assert_eq!(env.update(&addrs(&sorted)).0, err(program::Error::AlreadyUpdated));

    // Next epoch with a smaller, different set.
    let set11 = validators(7);
    let sorted11 = canonical(&set11);
    env.mollusk.sysvars_mut().clock.epoch = 11;
    env.mollusk.epoch_stake = set11.iter().cloned().collect();
    assert_eq!(env.update(&addrs(&sorted11)).0, ProgramResult::Success);

    assert_eq!(env.previous.data, epoch10);
    let prev = decode(&env.previous.data);
    assert_eq!((prev.epoch, prev.entries), (10, sorted));
    let cur = decode(&env.current.data); // also asserts the stale tail was zeroed
    assert_eq!((cur.epoch, cur.entries), (11, sorted11));
}

#[test]
fn skipped_epoch_invalidates_previous() {
    let set = validators(5);
    let sorted = canonical(&set);
    let mut env = Env::new(10, &set, 1024);
    assert_eq!(env.update(&addrs(&sorted)).0, ProgramResult::Success);

    env.mollusk.sysvars_mut().clock.epoch = 12;
    assert_eq!(env.update(&addrs(&sorted)).0, ProgramResult::Success);
    assert!(env.previous.data.iter().all(|b| *b == 0));
    assert_eq!(decode(&env.current.data).epoch, 12);
}

#[test]
fn grow_creates_and_extends_even_if_prefunded() {
    let mollusk = mollusk();
    let payer = Pubkey::new_unique();
    let payer_account = Account { lamports: 100_000_000_000, ..Account::default() };
    // Someone griefs by pre-funding the `current` PDA.
    let prefunded = Account { lamports: 1, ..Account::default() };
    let empty = Account::default();

    let r = mollusk.process_instruction(
        &grow_ix(payer, 25_000),
        &[
            (payer, payer_account),
            (CURRENT, prefunded),
            (PREVIOUS, empty),
            keyed_account_for_system_program(),
        ],
    );
    assert_eq!(r.program_result, ProgramResult::Success);
    let rent = mollusk.rent();
    for (_, a) in &r.resulting_accounts[1..3] {
        assert_eq!(a.owner, PROGRAM_ID);
        assert!(a.data.iter().all(|b| *b == 0), "created as an empty set");
        assert_eq!(a.data.len(), program::MAX_GROWTH);
        assert!(a.lamports >= rent.minimum_balance(a.data.len()));
    }

    // Two more calls reach the target, then it's a no-op.
    let mut accounts = r.resulting_accounts;
    for expected in [20_480, 25_000, 25_000] {
        let r = mollusk.process_instruction(&grow_ix(payer, 25_000), &accounts);
        assert_eq!(r.program_result, ProgramResult::Success);
        accounts = r.resulting_accounts;
        for (_, a) in &accounts[1..3] {
            assert_eq!(a.data.len(), expected);
            assert!(a.lamports >= rent.minimum_balance(a.data.len()));
        }
    }
}

#[test]
fn compute_budget_mainnet_scale() {
    // Mainnet has on the order of 1-2k staked vote accounts.
    let set = validators(2_000);
    let sorted = canonical(&set);
    let mut env = Env::new(900, &set, H + 40 * 2_000);
    let (r, cu) = env.update(&addrs(&sorted));
    assert_eq!(r, ProgramResult::Success);
    println!("update with 2000 validators: {cu} CU");
    assert!(cu < 1_400_000);
}

#[test]
fn list_with_header_via_offset() {
    let set = validators(10);
    let sorted = canonical(&set);
    let env = Env::new(10, &set, 1024);
    // e.g. a loader-v3 Buffer: 37-byte header, then the raw list.
    let list = Pubkey::new_unique();
    let mut acc = list_account(&addrs(&sorted));
    acc.data.splice(0..0, [0xAAu8; 37]);
    let mut ix = update_ix(list);
    ix.data.extend_from_slice(&37u32.to_le_bytes());
    let accounts = [(CURRENT, env.current.clone()), (PREVIOUS, env.previous.clone()), (list, acc)];
    let r = env.mollusk.process_instruction(&ix, &accounts);
    assert_eq!(r.program_result, ProgramResult::Success);
    assert_eq!(decode(&r.resulting_accounts[0].1.data).entries, sorted);

    // Without the offset the header is read as an address and rejected.
    let r = env.mollusk.process_instruction(&update_ix(list), &accounts);
    assert_ne!(r.program_result, ProgramResult::Success);
}

#[test]
fn threshold_boundaries() {
    let v: Vec<Pubkey> = (0..6).map(|_| Pubkey::new_unique()).collect();
    let indices = |stakes: &[u64]| {
        let set: Vec<_> = v.iter().cloned().zip(stakes.iter().cloned()).collect();
        let mut env = Env::new(10, &set, 1024);
        assert_eq!(env.update(&addrs(&canonical(&set))).0, ProgramResult::Success);
        let d = decode(&env.current.data);
        (d.ag_slow_index, d.supermajority_index, d.ag_fast_index)
    };
    // Cumulative 60 / 80 / 100: 60% and 80% hit exactly (>=), > 2/3 at 80.
    assert_eq!(indices(&[60, 20, 20]), (0, 1, 1));
    // Exactly 2/3 is not a supermajority; 80% needs the last entry.
    assert_eq!(indices(&[2, 1]), (0, 1, 1));
    // Cumulative 25 / 45 / 61 / 75 / 88 / 100: each threshold on its own entry.
    assert_eq!(indices(&[25, 20, 16, 14, 13, 12]), (2, 3, 4));
    // Cumulative 59 / 80 / 93 / 100: just under 60%, then one entry crosses
    // all three thresholds at once.
    assert_eq!(indices(&[59, 21, 13, 7]), (1, 1, 1));
    // One validator holds everything.
    assert_eq!(indices(&[1_000]), (0, 0, 0));
}

fn quote_ix(addresses: &[Pubkey]) -> Instruction {
    let mut data = vec![program::instructions::discriminator::QUOTE];
    data.extend(addresses.iter().flat_map(|a| a.to_bytes()));
    Instruction::new_with_bytes(PROGRAM_ID, &data, vec![])
}

#[test]
fn quote_returns_per_address_stakes_or_total() {
    let set = validators(5);
    let env = Env::new(10, &set, 1024);
    let unknown = Pubkey::new_unique();
    let mut query = addrs(&set);
    query.insert(2, unknown);

    let r = env.mollusk.process_instruction(&quote_ix(&query), &[]);
    assert_eq!(r.program_result, ProgramResult::Success);
    let words: Vec<u64> = r
        .return_data
        .chunks_exact(8)
        .map(|c| u64::from_le_bytes(c.try_into().unwrap()))
        .collect();
    let expected: Vec<u64> =
        query.iter().map(|a| set.iter().find(|x| x.0 == *a).map_or(0, |x| x.1)).collect();
    assert_eq!(words, expected);

    // No addresses: the cluster total.
    let r = env.mollusk.process_instruction(&quote_ix(&[]), &[]);
    assert_eq!(r.program_result, ProgramResult::Success);
    let total: u64 = set.iter().map(|x| x.1).sum();
    assert_eq!(r.return_data, total.to_le_bytes());
}

#[test]
fn quote_limits() {
    let set = validators(1);
    let env = Env::new(10, &set, 1024);
    let max = program::instructions::quote::MAX_QUOTE_ADDRESSES;
    let many: Vec<Pubkey> = (0..max).map(|_| Pubkey::new_unique()).collect();
    let r = env.mollusk.process_instruction(&quote_ix(&many), &[]);
    assert_eq!(r.program_result, ProgramResult::Success);
    assert_eq!(max, 128);
    assert_eq!(r.return_data.len(), 8 * max);
    println!("quote with {max} addresses: {} CU", r.compute_units_consumed);

    let too_many: Vec<Pubkey> = (0..=max).map(|_| Pubkey::new_unique()).collect();
    let r = env.mollusk.process_instruction(&quote_ix(&too_many), &[]);
    assert_eq!(r.program_result, ProgramResult::Failure(ProgramError::InvalidInstructionData));

    let mut ix = quote_ix(&many[..1]);
    ix.data.pop();
    let r = env.mollusk.process_instruction(&ix, &[]);
    assert_eq!(r.program_result, ProgramResult::Failure(ProgramError::InvalidInstructionData));
}

#[test]
fn rejects_state_account_not_owned_by_program() {
    // With no discriminator, ownership (plus the fixed address) is what
    // identifies a state account.
    let set = validators(3);
    for which in 0..2 {
        let mut env = Env::new(10, &set, 1024);
        let account = if which == 0 { &mut env.current } else { &mut env.previous };
        account.owner = Pubkey::new_unique();
        let (r, _) = env.update(&addrs(&canonical(&set)));
        assert_eq!(r, err(program::Error::InvalidAccount));
    }
}

#[test]
fn rejects_state_account_as_its_own_address_list() {
    // Publish epoch 10, then at epoch 11 try to read the list straight out of
    // `current` (its stored addresses) or `previous`. The runtime's borrow
    // tracking refuses the aliased mutable borrow.
    let set = validators(5);
    let n = set.len();
    let mut env = Env::new(10, &set, H + 40 * n);
    assert_eq!(env.update(&addrs(&canonical(&set))).0, ProgramResult::Success);
    env.mollusk.sysvars_mut().clock.epoch = 11;

    for (alias, offset) in [(CURRENT, (H + 8 * n) as u32), (PREVIOUS, 0)] {
        let mut ix = update_ix(alias);
        ix.data.extend_from_slice(&offset.to_le_bytes());
        let r = env.mollusk.process_instruction(
            &ix,
            &[(CURRENT, env.current.clone()), (PREVIOUS, env.previous.clone())],
        );
        assert_ne!(r.program_result, ProgramResult::Success, "aliased {alias}");
        println!("aliased list {alias}: {:?}", r.program_result);
    }
}

/// `grow` is permissionless, so anyone can grow the state accounts to the
/// 10 MiB maximum. Update must cost the same as with right-sized accounts
/// (it only clears the old used region), and must still leave every byte
/// past the used region zero as sets shrink, rotate and are invalidated.
#[test]
fn bloated_accounts_cost_the_same() {
    const BLOATED: usize = 10 * 1024 * 1024;

    fn assert_zero_past_used(data: &[u8]) {
        let count = u16::from_le_bytes([data[16], data[17]]) as usize;
        let used = H + count * program::ENTRY_LEN;
        assert!(data[used..].iter().all(|b| *b == 0), "stale bytes past the used region");
    }

    let sets: Vec<_> = [20usize, 7, 3, 3].iter().map(|n| validators(*n)).collect();
    // Epoch 13 is skipped, so the last update invalidates `previous`.
    let epochs = [10u64, 11, 12, 14];

    let mut bloated = Env::new(epochs[0], &sets[0], BLOATED);
    let mut sized = Env::new(epochs[0], &sets[0], H + 20 * program::ENTRY_LEN);
    for (epoch, set) in epochs.iter().zip(&sets) {
        let sorted = addrs(&canonical(set));
        let mut cu = [0; 2];
        for (env, cu) in [&mut bloated, &mut sized].into_iter().zip(&mut cu) {
            env.mollusk.sysvars_mut().clock.epoch = *epoch;
            env.mollusk.epoch_stake = set.iter().cloned().collect();
            let (r, used) = env.update(&sorted);
            assert_eq!(r, ProgramResult::Success);
            *cu = used;
        }
        assert_zero_past_used(&bloated.current.data);
        assert_zero_past_used(&bloated.previous.data);
        assert_eq!(bloated.current.data[..sized.current.data.len()], sized.current.data[..]);
        assert_eq!(bloated.previous.data[..sized.previous.data.len()], sized.previous.data[..]);
        assert!(cu[0] <= cu[1] + 100, "epoch {epoch}: bloated {} CU vs sized {} CU", cu[0], cu[1]);
    }
    assert!(bloated.previous.data.iter().all(|b| *b == 0));
}
