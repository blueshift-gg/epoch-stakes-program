//! Decoding the `current` / `previous` accounts.

use {
    crate::list::Entry,
    epoch_stakes_program::{
        ENTRY_LEN, HEADER_LEN, OFFSET_AG_FAST_INDEX, OFFSET_AG_SLOW_INDEX, OFFSET_COUNT,
        OFFSET_EPOCH, OFFSET_SUPERMAJORITY_INDEX, OFFSET_TOTAL_STAKE,
    },
    solana_pubkey::Pubkey,
};

/// A stake threshold, as used by the program's stored indices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Threshold {
    /// Strictly more than 2/3 of total stake (TowerBFT supermajority).
    Supermajority,
    /// At least 60% of total stake (Alpenglow slow finalization).
    AlpenglowSlow,
    /// At least 80% of total stake (Alpenglow fast finalization).
    AlpenglowFast,
}

impl Threshold {
    /// Whether `stake` out of `total` meets the threshold (exact integer math,
    /// identical to the program's).
    pub fn is_met(self, stake: u64, total: u64) -> bool {
        let (s, t) = (stake as u128, total as u128);
        match self {
            Threshold::Supermajority => s * 3 > t * 2,
            Threshold::AlpenglowSlow => s * 5 >= t * 3,
            Threshold::AlpenglowFast => s * 5 >= t * 4,
        }
    }
}

/// A decoded stake set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EpochStakes {
    pub epoch: u64,
    pub total_stake: u64,
    pub supermajority_index: u16,
    pub ag_slow_index: u16,
    pub ag_fast_index: u16,
    /// Stakes, descending.
    pub stakes: Vec<u64>,
    /// Vote account addresses, in the same order as `stakes`.
    pub addresses: Vec<Pubkey>,
}

impl EpochStakes {
    /// Decode the data of `current` or `previous` (fetched from their known
    /// addresses: the accounts have no discriminator). Returns `None` for an
    /// empty / invalidated set (`count == 0`, e.g. `previous` after a skipped
    /// epoch) or malformed data.
    pub fn decode(data: &[u8]) -> Option<Self> {
        let u64_at = |o: usize| u64::from_le_bytes(data[o..o + 8].try_into().unwrap());
        let u16_at = |o: usize| u16::from_le_bytes(data[o..o + 2].try_into().unwrap());
        if data.len() < HEADER_LEN {
            return None;
        }
        let n = u16_at(OFFSET_COUNT) as usize;
        if n == 0 || data.len() < HEADER_LEN + n * ENTRY_LEN {
            return None;
        }
        let stakes = (0..n).map(|i| u64_at(HEADER_LEN + 8 * i)).collect();
        let base = HEADER_LEN + 8 * n;
        let addresses = (0..n)
            .map(|i| {
                Pubkey::new_from_array(data[base + 32 * i..base + 32 * (i + 1)].try_into().unwrap())
            })
            .collect();
        Some(Self {
            epoch: u64_at(OFFSET_EPOCH),
            total_stake: u64_at(OFFSET_TOTAL_STAKE),
            supermajority_index: u16_at(OFFSET_SUPERMAJORITY_INDEX),
            ag_slow_index: u16_at(OFFSET_AG_SLOW_INDEX),
            ag_fast_index: u16_at(OFFSET_AG_FAST_INDEX),
            stakes,
            addresses,
        })
    }

    pub fn len(&self) -> usize {
        self.stakes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.stakes.is_empty()
    }

    pub fn entries(&self) -> impl Iterator<Item = Entry> + '_ {
        self.addresses
            .iter()
            .zip(&self.stakes)
            .map(|(&address, &stake)| Entry { address, stake })
    }

    /// Position of `address` in the set, if present.
    pub fn index_of(&self, address: &Pubkey) -> Option<usize> {
        self.addresses.iter().position(|a| a == address)
    }

    /// Stake of `address` (0 if absent).
    pub fn stake_of(&self, address: &Pubkey) -> u64 {
        self.index_of(address).map_or(0, |i| self.stakes[i])
    }

    /// The stored index for `threshold`: the top `index + 1` entries alone
    /// meet it.
    pub fn threshold_index(&self, threshold: Threshold) -> usize {
        let index = match threshold {
            Threshold::Supermajority => self.supermajority_index,
            Threshold::AlpenglowSlow => self.ag_slow_index,
            Threshold::AlpenglowFast => self.ag_fast_index,
        };
        index as usize
    }

    /// Sum of the stakes selected by `bitmap`, where bit `i` (LSB-first within
    /// byte `i / 8`) selects entry `i`. Bits past `len()` are ignored.
    pub fn bitmap_stake(&self, bitmap: &[u8]) -> u64 {
        self.stakes
            .iter()
            .enumerate()
            .filter(|(i, _)| bitmap.get(i / 8).is_some_and(|b| b >> (i % 8) & 1 == 1))
            .map(|(_, s)| s)
            .sum()
    }

    /// Whether the entries selected by `bitmap` meet `threshold`.
    pub fn bitmap_meets(&self, bitmap: &[u8], threshold: Threshold) -> bool {
        threshold.is_met(self.bitmap_stake(bitmap), self.total_stake)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(epoch: u64, entries: &[(Pubkey, u64)], indices: [u16; 3], pad: usize) -> Vec<u8> {
        let total: u64 = entries.iter().map(|e| e.1).sum();
        let mut d = epoch.to_le_bytes().to_vec();
        d.extend_from_slice(&total.to_le_bytes());
        d.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        for i in indices {
            d.extend_from_slice(&i.to_le_bytes());
        }
        entries
            .iter()
            .for_each(|e| d.extend_from_slice(&e.1.to_le_bytes()));
        entries
            .iter()
            .for_each(|e| d.extend_from_slice(e.0.as_ref()));
        d.resize(d.len() + pad, 0);
        d
    }

    #[test]
    fn decode_and_bitmap() {
        let (a, b, c) = (
            Pubkey::new_unique(),
            Pubkey::new_unique(),
            Pubkey::new_unique(),
        );
        let data = encode(7, &[(a, 50), (b, 30), (c, 20)], [1, 0, 2], 100);
        let s = EpochStakes::decode(&data).unwrap();
        assert_eq!((s.epoch, s.total_stake, s.len()), (7, 100, 3));
        assert_eq!(s.addresses, [a, b, c]);
        assert_eq!(s.stake_of(&b), 30);
        assert_eq!(s.threshold_index(Threshold::AlpenglowSlow), 0);
        assert_eq!(s.bitmap_stake(&[0b101]), 70);
        assert!(s.bitmap_meets(&[0b011], Threshold::Supermajority)); // 80 > 66.6
        assert!(s.bitmap_meets(&[0b011], Threshold::AlpenglowFast)); // 80 >= 80
        assert!(!s.bitmap_meets(&[0b010], Threshold::AlpenglowSlow)); // 30 < 60
        assert!(EpochStakes::decode(&[0; 24]).is_none()); // count == 0
        assert!(EpochStakes::decode(&data[..40]).is_none()); // truncated
        assert!(EpochStakes::decode(&data[..20]).is_none()); // shorter than the header
    }
}
