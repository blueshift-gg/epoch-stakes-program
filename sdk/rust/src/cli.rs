//! Command-line helpers shared by the crank and the service.

use {solana_keypair::Keypair, solana_pubkey::Pubkey};

/// A keypair from its JSON byte array, or from a file holding one (`~/` is
/// expanded to `$HOME`).
pub fn load_keypair(value: &str) -> Result<Keypair, String> {
    let json = if value.trim_start().starts_with('[') {
        value.to_string()
    } else {
        let path = expand_home(value, std::env::var("HOME").ok().as_deref());
        std::fs::read_to_string(&path).map_err(|e| format!("reading {path}: {e}"))?
    };
    let bytes: Vec<u8> = serde_json::from_str(&json).map_err(|e| format!("parsing keypair: {e}"))?;
    Keypair::try_from(bytes.as_slice()).map_err(|e| format!("invalid keypair: {e}"))
}

/// `path` with a leading `~/` replaced by `home`, if there is one.
pub fn expand_home(path: &str, home: Option<&str>) -> String {
    match (path.strip_prefix("~/"), home) {
        (Some(rest), Some(home)) => format!("{home}/{rest}"),
        _ => path.to_string(),
    }
}

/// An optional address. `None`, empty or whitespace is unset, since an unset
/// CI or k8s variable arrives as an empty string.
pub fn optional_pubkey(value: Option<&str>) -> Result<Option<Pubkey>, String> {
    match value.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(s) => s.parse().map(Some).map_err(|e| format!("invalid address: {s}: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_inline_json_and_files() {
        use solana_signer::Signer;
        let k = Keypair::new();
        let json = serde_json::to_string(&k.to_bytes().to_vec()).unwrap();
        assert_eq!(load_keypair(&json).unwrap().pubkey(), k.pubkey());
        let path = std::env::temp_dir().join(format!("cli-test-{}.json", k.pubkey()));
        std::fs::write(&path, &json).unwrap();
        assert_eq!(load_keypair(path.to_str().unwrap()).unwrap().pubkey(), k.pubkey());
        std::fs::remove_file(&path).unwrap();
        assert!(load_keypair("[1,2,3]").unwrap_err().contains("invalid keypair"));
    }

    #[test]
    fn expands_only_a_leading_tilde() {
        assert_eq!(expand_home("~/k.json", Some("/home/a")), "/home/a/k.json");
        assert_eq!(expand_home("/x/~/k.json", Some("/home/a")), "/x/~/k.json");
        assert_eq!(expand_home("~/k.json", None), "~/k.json");
    }

    #[test]
    fn optional_pubkey_treats_blank_as_unset() {
        assert_eq!(optional_pubkey(None).unwrap(), None);
        assert_eq!(optional_pubkey(Some("  ")).unwrap(), None);
        assert_eq!(optional_pubkey(Some(&crate::PROGRAM_ID.to_string())).unwrap(), Some(crate::PROGRAM_ID));
        assert!(optional_pubkey(Some("nope")).is_err());
    }
}
