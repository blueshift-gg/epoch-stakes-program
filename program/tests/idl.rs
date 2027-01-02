//! Checks that the generated Codama IDL (`idl/codama.json`,
//! written by `build.rs`) agrees with the program's constants.

use {epoch_stakes_program as program, serde_json::Value};

fn idl() -> Value {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../idl/codama.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn named<'a>(items: &'a Value, name: &str) -> &'a Value {
    items.as_array().unwrap().iter().find(|i| i["name"] == name).unwrap_or_else(|| panic!("{name} not in IDL"))
}

#[test]
fn program_address() {
    assert_eq!(idl()["program"]["publicKey"], program::ID.to_string());
}

#[test]
fn instruction_discriminators() {
    let idl = idl();
    let ixs = &idl["program"]["instructions"];
    use program::instructions::discriminator::{GROW, QUOTE, UPDATE};
    for (name, disc) in [("update", UPDATE), ("grow", GROW), ("quote", QUOTE)] {
        let arg = named(&named(ixs, name)["arguments"], "discriminator");
        assert_eq!(arg["type"]["format"], "u8");
        assert_eq!(arg["defaultValue"]["number"], disc, "{name}");
    }
}

#[test]
fn account_header_layout() {
    let idl = idl();
    let account = named(&idl["program"]["accounts"], "epochStakes");
    // No discriminator: the accounts are identified by their addresses.
    assert!(account["discriminators"].as_array().is_none_or(|d| d.is_empty()));
    let fields = account["data"]["fields"].as_array().unwrap();
    let expected = [
        ("epoch", "u64", program::OFFSET_EPOCH),
        ("totalStake", "u64", program::OFFSET_TOTAL_STAKE),
        ("count", "u16", program::OFFSET_COUNT),
        ("supermajorityIndex", "u16", program::OFFSET_SUPERMAJORITY_INDEX),
        ("agSlowIndex", "u16", program::OFFSET_AG_SLOW_INDEX),
        ("agFastIndex", "u16", program::OFFSET_AG_FAST_INDEX),
    ];
    let mut offset = 0;
    for (field, (name, format, program_offset)) in fields.iter().zip(expected) {
        assert_eq!(field["name"], name);
        assert_eq!(field["type"]["format"], format, "{name}");
        assert_eq!(field["type"]["endian"], "le", "{name}");
        assert_eq!(offset, program_offset, "{name}");
        offset += if format == "u64" { 8 } else { 2 };
    }
    assert_eq!(offset, program::HEADER_LEN);
    assert_eq!(fields.len(), expected.len() + 2);

    // `stakes: [u64; count]`, then `addresses: [Address; count]`. Each count
    // is a u16 read at `count`'s offset, after which the cursor returns to
    // where the array starts.
    for (field, (name, item)) in fields[expected.len()..].iter().zip([("stakes", "numberTypeNode"), ("addresses", "publicKeyTypeNode")]) {
        assert_eq!(field["name"], name);
        let array = &field["type"];
        assert_eq!(array["kind"], "arrayTypeNode", "{name}");
        assert_eq!(array["item"]["kind"], item, "{name}");
        let prefix = &array["count"]["prefix"];
        assert_eq!(array["count"]["kind"], "prefixedCountNode", "{name}");
        assert_eq!(prefix["kind"], "postOffsetTypeNode", "{name}");
        assert_eq!(prefix["strategy"], "preOffset", "{name}");
        assert_eq!(prefix["offset"], 0, "{name}");
        let read = &prefix["type"];
        assert_eq!(read["kind"], "preOffsetTypeNode", "{name}");
        assert_eq!(read["strategy"], "absolute", "{name}");
        assert_eq!(read["offset"], program::OFFSET_COUNT, "{name}");
        assert_eq!(read["type"]["format"], "u16", "{name}");
    }
    assert_eq!(fields[expected.len()]["type"]["item"]["format"], "u64");
}

#[test]
fn pda_seeds() {
    let idl = idl();
    for (name, seed) in [("current", program::SEED_CURRENT), ("previous", program::SEED_PREVIOUS)] {
        let seeds: Vec<&str> = named(&idl["program"]["pdas"], name)["seeds"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["value"]["string"].as_str().unwrap())
            .collect();
        assert_eq!(seeds, [std::str::from_utf8(program::SEED_PREFIX).unwrap(), std::str::from_utf8(seed).unwrap()]);
    }
}

#[test]
fn error_codes() {
    use program::Error::*;
    let idl = idl();
    let errors = &idl["program"]["errors"];
    let all = [
        ("alreadyUpdated", AlreadyUpdated),
        ("invalidAddressList", InvalidAddressList),
        ("zeroStake", ZeroStake),
        ("invalidOrder", InvalidOrder),
        ("stakeMismatch", StakeMismatch),
        ("accountTooSmall", AccountTooSmall),
        ("invalidAccount", InvalidAccount),
    ];
    assert_eq!(errors.as_array().unwrap().len(), all.len());
    for (name, e) in all {
        assert_eq!(named(errors, name)["code"], e as u32, "{name}");
    }
}

#[test]
fn state_account_addresses_are_pinned() {
    // Every `current` / `previous` instruction account defaults to the
    // program's pinned PDA.
    let codama = idl();
    let expected = [("current", program::CURRENT.to_string()), ("previous", program::PREVIOUS.to_string())];

    for ix in ["update", "grow"] {
        let codama_accounts = &named(&codama["program"]["instructions"], ix)["accounts"];
        for (account, address) in &expected {
            let default = &named(codama_accounts, account)["defaultValue"];
            assert_eq!(default["kind"], "publicKeyValueNode", "{ix}.{account}");
            assert_eq!(default["publicKey"], *address, "{ix}.{account}");
        }
    }
}

/// What a wallet shows before signing (Solana Clear Signing): every
/// instruction has a title, and a sentence only names its own accounts and
/// arguments (a wallet drops a sentence it cannot fill in).
#[test]
fn intents() {
    let idl = idl();
    for ix in idl["program"]["instructions"].as_array().unwrap() {
        let display = &ix["display"];
        assert!(display["intent"].is_string(), "{}", ix["name"]);
        let sentence = display["interpolatedIntent"].as_str().unwrap_or_default();
        for placeholder in sentence.split("${").skip(1) {
            let (path, _) = placeholder.split_once('}').unwrap();
            let (root, name) = path.split_once('.').unwrap();
            named(&ix[if root == "data" { "arguments" } else { root }], name);
        }
    }
}
