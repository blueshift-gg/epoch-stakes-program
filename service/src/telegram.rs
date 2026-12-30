//! Alerts to the log and to Telegram.
//!
//! A Telegram outage must not hold up the loop or `/health`: each send has a
//! timeout, and its errors are logged, never returned.

use {crate::config::TelegramConfig, std::time::Duration};

/// How long one Telegram request may take.
pub const TELEGRAM_TIMEOUT: Duration = Duration::from_secs(10);

pub struct Notifier {
    telegram: Option<TelegramConfig>,
    http: reqwest::Client,
}

/// `html` without its tags, for the log.
pub fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for c in html.chars() {
        match (in_tag, c) {
            (false, '<') => in_tag = true,
            (true, '>') => in_tag = false,
            (false, c) => out.push(c),
            (true, _) => {}
        }
    }
    out
}

impl Notifier {
    pub fn new(telegram: Option<TelegramConfig>) -> Self {
        let http = reqwest::Client::builder().timeout(TELEGRAM_TIMEOUT).build().expect("building the HTTP client");
        Self { telegram, http }
    }

    /// The `sendMessage` request body.
    pub fn body(chat_id: &str, html: &str) -> serde_json::Value {
        serde_json::json!({
            "chat_id": chat_id,
            "text": html,
            "parse_mode": "HTML",
            "link_preview_options": { "is_disabled": true },
        })
    }

    /// Log `html` (tags stripped) and send it to Telegram if configured.
    /// `html` is Telegram HTML: escape anything that isn't markup.
    pub async fn send(&self, html: &str) {
        tracing::info!("alert: {}", strip_tags(html));
        let Some(telegram) = &self.telegram else { return };
        let url = format!("{}/bot{}/sendMessage", telegram.api_url, telegram.token);
        match self.http.post(url).json(&Self::body(&telegram.chat_id, html)).send().await {
            Ok(response) if response.status().is_success() => {}
            Ok(response) => {
                let status = response.status();
                let text = response.text().await.unwrap_or_default();
                tracing::warn!("telegram: {status} {text}");
            }
            // The URL holds the bot token: keep it out of the log.
            Err(e) => tracing::warn!("telegram: {}", e.without_url()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_matches_the_ts_crank() {
        assert_eq!(
            Notifier::body("-100", "<b>x</b>"),
            serde_json::json!({
                "chat_id": "-100", "text": "<b>x</b>", "parse_mode": "HTML",
                "link_preview_options": {"is_disabled": true}})
        );
    }

    #[test]
    fn strips_tags_for_the_log() {
        assert_eq!(strip_tags("❌ <b>devnet</b>: x\n<pre>a &lt;b&gt;</pre>"), "❌ devnet: x\na &lt;b&gt;");
    }

    #[tokio::test]
    async fn send_to_unreachable_telegram_returns() {
        let n = Notifier::new(Some(TelegramConfig { token: "t".into(), chat_id: "1".into(), api_url: "http://127.0.0.1:9".into() }));
        tokio::time::timeout(Duration::from_secs(15), n.send("hi")).await.expect("send must not hang");
    }
}
