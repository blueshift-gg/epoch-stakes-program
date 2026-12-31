//! Canonical stake list ordering.

use solana_pubkey::Pubkey;

/// A vote account and its epoch stake.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    pub address: Pubkey,
    pub stake: u64,
}

/// Sort entries into the order `update` requires: stake descending, then raw
/// address bytes ascending. (Not base58 string order!)
pub fn sort_canonical(entries: &mut [Entry]) {
    entries.sort_unstable_by(|a, b| {
        b.stake
            .cmp(&a.stake)
            .then_with(|| a.address.to_bytes().cmp(&b.address.to_bytes()))
    });
}

/// The next epoch's list as predicted from live vote-account stakes
/// (`getVoteAccounts`' `activatedStake`): the runtime fixes an epoch's stakes
/// an epoch ahead, so during epoch N the live stakes are the best guess at
/// N + 1's. Zero stakes, unparsable addresses and duplicates are dropped.
/// Only a guess: `update` verifies every stake, so a wrong one fails there.
pub fn predict<'a>(live: impl IntoIterator<Item = (&'a str, u64)>) -> Vec<Entry> {
    let mut seen = std::collections::BTreeSet::new();
    let mut entries: Vec<Entry> = live
        .into_iter()
        .filter(|(_, stake)| *stake > 0)
        .filter_map(|(address, stake)| Some(Entry { address: address.parse().ok()?, stake }))
        .filter(|e| seen.insert(e.address))
        .collect();
    sort_canonical(&mut entries);
    entries
}

/// Whether `entries` is in canonical order with no duplicates or zero stakes.
pub fn is_canonical(entries: &[Entry]) -> bool {
    entries.iter().all(|e| e.stake > 0)
        && entries.windows(2).all(|w| {
            w[0].stake > w[1].stake
                || (w[0].stake == w[1].stake && w[0].address.to_bytes() < w[1].address.to_bytes())
        })
}

/// Raw `[Address; n]` bytes as `update` reads them.
pub fn encode_addresses(entries: &[Entry]) -> Vec<u8> {
    entries.iter().flat_map(|e| e.address.to_bytes()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_prediction_is_the_staked_vote_accounts_in_canonical_order() {
        let a = Pubkey::new_from_array([1; 32]);
        let b = Pubkey::new_from_array([2; 32]);
        let c = Pubkey::new_from_array([3; 32]);
        let (sa, sb, sc) = (a.to_string(), b.to_string(), c.to_string());
        let live = [(sb.as_str(), 7), (sa.as_str(), 7), (sc.as_str(), 0), ("not a key", 9), (sb.as_str(), 7)];
        assert_eq!(predict(live), vec![Entry { address: a, stake: 7 }, Entry { address: b, stake: 7 }]);
    }

    #[test]
    fn sorts_by_stake_then_bytes() {
        let lo = Pubkey::new_from_array([1; 32]);
        let hi = Pubkey::new_from_array([2; 32]);
        let mut v = vec![
            Entry { address: hi, stake: 5 },
            Entry { address: lo, stake: 1 },
            Entry { address: lo, stake: 5 },
        ];
        sort_canonical(&mut v);
        assert_eq!(v.iter().map(|e| (e.address, e.stake)).collect::<Vec<_>>(), [(lo, 5), (hi, 5), (lo, 1)]);
        assert!(is_canonical(&v));
        v.swap(0, 1);
        assert!(!is_canonical(&v));
    }
}
