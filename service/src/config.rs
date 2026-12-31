//! Command-line and environment configuration.
//!
//! Every flag also reads an environment variable. k8s and GitHub pass unset
//! values as empty strings, so a blank optional value counts as unset rather
//! than a parse error that would crash-loop the pod.

use {clap::Parser, solana_pubkey::Pubkey};

const LAMPORTS_PER_SOL: u64 = 1_000_000_000;
/// Low-balance threshold for alerts and `/health` (the TS crank's default).
pub const DEFAULT_LOW_BALANCE: u64 = LAMPORTS_PER_SOL / 2;
pub const DEFAULT_TELEGRAM_API_URL: &str = "https://api.telegram.org";
pub const DEFAULT_PORT: u16 = 8080;

#[derive(Parser, Debug)]
#[command(version, about)]
pub struct Args {
    /// RPC endpoint. Required: a service must not fall back to a default
    /// cluster.
    #[arg(long, env = "RPC_URL")]
    pub url: String,
    /// Fee payer: a keypair file path, or the JSON byte array itself.
    #[arg(long, env = "CRANK_KEYPAIR", hide_env_values = true)]
    pub keypair: String,
    /// Network name for alerts, metrics labels and explorer links (mainnet,
    /// devnet, testnet, edgenet; any other name gets no explorer links).
    #[arg(long, env = "NETWORK")]
    pub network: String,
    /// Priority fee in micro-lamports per compute unit.
    #[arg(long, env = "PRIORITY_FEE")]
    pub priority_fee: Option<String>,
    /// Addresses per `quote` simulation (default 120).
    #[arg(long, env = "QUOTE_BATCH")]
    pub quote_batch: Option<String>,
    /// Your sigmabuffer deployment, with this keypair as its authority.
    /// Unset: a loader-v3 buffer.
    #[arg(long, env = "SIGMABUFFER", value_name = "PROGRAM")]
    pub sigmabuffer: Option<String>,
    /// Refuse to start without SIGMABUFFER ("true" in k8s): a loader-v3
    /// buffer's address is random, so a buffer a crash leaves open can't be
    /// found again to refund its rent.
    #[arg(long, env = "REQUIRE_SIGMABUFFER")]
    pub require_sigmabuffer: Option<String>,
    /// Alert, and turn `/health` red, below this balance in SOL (default 0.5).
    #[arg(long, env = "LOW_BALANCE_SOL")]
    pub low_balance_sol: Option<String>,
    /// Telegram bot token. Set with the chat id, or neither.
    #[arg(long, env = "TELEGRAM_BOT_TOKEN", hide_env_values = true)]
    pub telegram_bot_token: Option<String>,
    /// Telegram chat id (group ids are negative, like -100...).
    #[arg(long, env = "TELEGRAM_CHAT_ID", allow_hyphen_values = true)]
    pub telegram_chat_id: Option<String>,
    /// Telegram API base URL (default https://api.telegram.org).
    #[arg(long, env = "TELEGRAM_API_URL")]
    pub telegram_api_url: Option<String>,
    /// Port for `/health` and `/metrics` (default 8080).
    #[arg(long, env = "PORT")]
    pub port: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub rpc_url: String,
    pub keypair: String,
    pub network: String,
    pub priority_fee: Option<u64>,
    pub quote_batch: usize,
    pub sigmabuffer: Option<Pubkey>,
    /// Lamports.
    pub low_balance: u64,
    pub telegram: Option<TelegramConfig>,
    pub port: u16,
}

#[derive(Clone)]
pub struct TelegramConfig {
    pub token: String,
    pub chat_id: String,
    pub api_url: String,
}

// The token never goes to the log.
impl std::fmt::Debug for TelegramConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TelegramConfig")
            .field("token", &"<redacted>")
            .field("chat_id", &self.chat_id)
            .field("api_url", &self.api_url)
            .finish()
    }
}

/// `value` trimmed, or `None` if it is missing or blank.
fn present(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

fn parse_number<T: std::str::FromStr>(value: &Option<String>, name: &str) -> Result<Option<T>, String> {
    present(value)
        .map(|s| s.parse().map_err(|_| format!("{name} must be a non-negative integer, not \"{s}\"")))
        .transpose()
}

impl Config {
    pub fn from_args(args: Args) -> Result<Config, String> {
        let rpc_url = args.url.trim().to_string();
        if rpc_url.is_empty() {
            return Err("RPC_URL is empty".into());
        }
        let network = args.network.trim().to_lowercase();
        if network.is_empty() {
            return Err("NETWORK is empty".into());
        }
        let quote_batch = parse_number::<usize>(&args.quote_batch, "QUOTE_BATCH")?
            .unwrap_or(epoch_stakes_sdk::client::QUOTE_BATCH);
        if quote_batch == 0 {
            return Err("QUOTE_BATCH must be at least 1".into());
        }
        let sigmabuffer =
            epoch_stakes_sdk::cli::optional_pubkey(args.sigmabuffer.as_deref()).map_err(|e| format!("SIGMABUFFER: {e}"))?;
        let require_sigmabuffer = match present(&args.require_sigmabuffer).map(str::to_lowercase).as_deref() {
            None | Some("false" | "0" | "no") => false,
            Some("true" | "1" | "yes") => true,
            Some(other) => return Err(format!("REQUIRE_SIGMABUFFER must be true or false, not \"{other}\"")),
        };
        if require_sigmabuffer && sigmabuffer.is_none() {
            return Err("SIGMABUFFER is required here (REQUIRE_SIGMABUFFER is set)".into());
        }
        let low_balance = present(&args.low_balance_sol)
            .map(|s| parse_sol(s, "LOW_BALANCE_SOL"))
            .transpose()?
            .unwrap_or(DEFAULT_LOW_BALANCE);
        let telegram = match (present(&args.telegram_bot_token), present(&args.telegram_chat_id)) {
            (None, None) => None,
            (Some(token), Some(chat_id)) => Some(TelegramConfig {
                token: token.to_string(),
                chat_id: chat_id.to_string(),
                api_url: present(&args.telegram_api_url)
                    .unwrap_or(DEFAULT_TELEGRAM_API_URL)
                    .trim_end_matches('/')
                    .to_string(),
            }),
            _ => return Err("set both TELEGRAM_BOT_TOKEN and TELEGRAM_CHAT_ID, or neither".into()),
        };
        Ok(Config {
            rpc_url,
            keypair: args.keypair,
            network,
            priority_fee: parse_number(&args.priority_fee, "PRIORITY_FEE")?,
            quote_batch,
            sigmabuffer,
            low_balance,
            telegram,
            port: parse_number(&args.port, "PORT")?.unwrap_or(DEFAULT_PORT),
        })
    }
}

/// Lamports in a decimal SOL amount, exactly: up to 9 fraction digits.
pub fn parse_sol(value: &str, name: &str) -> Result<u64, String> {
    let invalid = || format!("{name} must be a SOL amount like 0.5, not \"{value}\"");
    let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if whole.is_empty() || !digits(whole) || !digits(fraction) || fraction.len() > 9 || value.ends_with('.') {
        return Err(invalid());
    }
    let whole: u64 = whole.parse().map_err(|_| invalid())?;
    let fraction: u64 = format!("{fraction:0<9}").parse().map_err(|_| invalid())?;
    whole.checked_mul(LAMPORTS_PER_SOL).and_then(|w| w.checked_add(fraction)).ok_or_else(invalid)
}

/// Explorer link for a transaction on a public network, `None` elsewhere.
pub fn explorer_tx(network: &str, signature: &str) -> Option<String> {
    let cluster = match network {
        "mainnet" => "",
        "devnet" => "?cluster=devnet",
        "testnet" => "?cluster=testnet",
        // Explorer has no edgenet preset: point it at the public RPC.
        "edgenet" => "?cluster=custom&customUrl=https%3A%2F%2Fedgenet.solana.com",
        _ => return None,
    };
    Some(format!("https://explorer.solana.com/tx/{signature}{cluster}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(extra: &[&str]) -> Args {
        let mut v = vec!["svc", "--url", "http://x", "--keypair", "[1]", "--network", " Devnet "];
        v.extend_from_slice(extra);
        Args::try_parse_from(v).unwrap()
    }

    #[test]
    fn defaults() {
        let c = Config::from_args(args(&[])).unwrap();
        assert_eq!((c.network.as_str(), c.port, c.low_balance, c.priority_fee), ("devnet", 8080, 500_000_000, None));
        assert_eq!(c.quote_batch, epoch_stakes_sdk::client::QUOTE_BATCH);
        assert!(c.telegram.is_none() && c.sigmabuffer.is_none());
    }

    #[test]
    fn empty_optional_values_are_unset() {
        let c = Config::from_args(args(&[
            "--priority-fee", "", "--sigmabuffer", " ", "--low-balance-sol", "",
            "--telegram-bot-token", "", "--telegram-chat-id", "", "--port", "",
        ]))
        .unwrap();
        assert_eq!((c.priority_fee, c.sigmabuffer, c.low_balance, c.port), (None, None, 500_000_000, 8080));
    }

    #[test]
    fn sigmabuffer_can_be_required() {
        assert!(Config::from_args(args(&["--require-sigmabuffer", "true"])).unwrap_err().contains("SIGMABUFFER"));
        assert!(Config::from_args(args(&["--require-sigmabuffer", "true", "--sigmabuffer", " "])).is_err());
        let program = epoch_stakes_sdk::PROGRAM_ID.to_string();
        assert!(Config::from_args(args(&["--require-sigmabuffer", "true", "--sigmabuffer", &program])).is_ok());
        assert!(Config::from_args(args(&["--require-sigmabuffer", ""])).is_ok());
        assert!(Config::from_args(args(&["--require-sigmabuffer", "maybe"])).is_err());
    }

    #[test]
    fn telegram_needs_both() {
        assert!(Config::from_args(args(&["--telegram-bot-token", "t"])).unwrap_err().contains("or neither"));
        let c = Config::from_args(args(&["--telegram-bot-token", "t", "--telegram-chat-id", "-100"])).unwrap();
        assert_eq!(c.telegram.unwrap().api_url, "https://api.telegram.org");
    }

    #[test]
    fn parses_sol_exactly() {
        assert_eq!(parse_sol("0.5", "X"), Ok(500_000_000));
        assert_eq!(parse_sol("2", "X"), Ok(2_000_000_000));
        assert_eq!(parse_sol("0.000000001", "X"), Ok(1));
        assert!(parse_sol("1.0000000001", "X").is_err());
        assert!(parse_sol("-1", "X").unwrap_err().contains("X must be a SOL amount"));
    }

    #[test]
    fn explorer_links() {
        assert_eq!(explorer_tx("mainnet", "S").as_deref(), Some("https://explorer.solana.com/tx/S"));
        assert_eq!(explorer_tx("devnet", "S").as_deref(), Some("https://explorer.solana.com/tx/S?cluster=devnet"));
        assert_eq!(
            explorer_tx("edgenet", "S").as_deref(),
            Some("https://explorer.solana.com/tx/S?cluster=custom&customUrl=https%3A%2F%2Fedgenet.solana.com")
        );
        assert_eq!(explorer_tx("localnet", "S"), None);
    }
}
