//! SMS mirror + SMS-powered money tracker (India-specific).
//! Polls `termux-sms-list`; tolerates field-name variants across Termux:API
//! versions. Ledger lives only in local SQLite; OTPs redacted by default.

use crate::agents::{AgentContext, Worker};
use crate::models::event::{Event, Priority};
use crate::storage::repositories;
use anyhow::Result;
use async_trait::async_trait;
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq)]
pub struct SmsMsg {
    pub sender: String,
    pub body: String,
    pub date_str: String,
    pub read: bool,
}

fn str_field(v: &serde_json::Value, keys: &[&str]) -> String {
    for k in keys {
        if let Some(s) = v.get(*k).and_then(|x| x.as_str()) {
            if !s.trim().is_empty() {
                return s.trim().to_string();
            }
        }
        if let Some(n) = v.get(*k).and_then(|x| x.as_i64()) {
            return n.to_string();
        }
    }
    String::new()
}

pub fn parse_sms_list(text: &str) -> Vec<SmsMsg> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else { return vec![] };
    let arr = v.as_array().cloned().unwrap_or_default();
    let mut out = Vec::new();
    for item in &arr {
        let body = str_field(item, &["body", "message", "text"]);
        if body.is_empty() {
            continue;
        }
        let sender = str_field(item, &["number", "sender", "address", "from"]);
        let date_str = str_field(item, &["date", "received", "timestamp", "time"]);
        let read = item.get("read").and_then(|r| r.as_bool()).unwrap_or(true);
        out.push(SmsMsg { sender: if sender.is_empty() { "unknown".into() } else { sender }, body, date_str, read });
    }
    out
}

pub fn sms_hash(msg: &SmsMsg) -> String {
    let mut h = Sha256::new();
    h.update(msg.sender.as_bytes());
    h.update(b"\n");
    h.update(msg.date_str.as_bytes());
    h.update(b"\n");
    h.update(msg.body.as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Replace digit runs near OTP-ish keywords with ••••.
pub fn redact_otp_text(body: &str) -> String {
    let lower = body.to_lowercase();
    let sensitive = ["otp", "code", "password", "pin", "cvv", "verification"];
    if !sensitive.iter().any(|k| lower.contains(k)) {
        return body.to_string();
    }
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_ascii_digit() {
            let mut run = String::new();
            run.push(c);
            while let Some(&n) = chars.peek() {
                if n.is_ascii_digit() {
                    run.push(n);
                    chars.next();
                } else {
                    break;
                }
            }
            if (4..=8).contains(&run.len()) {
                out.push_str("••••");
            } else {
                out.push_str(&run);
            }
        } else {
            out.push(c);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Money parsing (no regex crate: marker scans)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedTx {
    pub amount: f64,
    pub direction: String, // debit|credit
    pub merchant: Option<String>,
    pub balance: Option<f64>,
}

fn parse_number_after(s: &str, start: usize) -> Option<f64> {
    let rest = &s[start..];
    let mut num = String::new();
    let mut seen_digit = false;
    for c in rest.chars() {
        if c.is_ascii_digit() {
            seen_digit = true;
            num.push(c);
        } else if (c == ',' || c == '.') && seen_digit {
            if c == ',' { continue; }
            num.push(c);
        } else if seen_digit {
            break;
        } else if c == ' ' {
            continue;
        } else {
            break;
        }
    }
    if !seen_digit { return None; }
    num.parse::<f64>().ok()
}

fn amount_after_marker(s: &str) -> Option<f64> {
    let lower = s.to_lowercase();
    for marker in ["₹", "rs.", "rs ", "rs:", "inr"] {
        if let Some(idx) = lower.find(marker) {
            // Work on the original string at the same byte index (markers are
            // ASCII except ₹; byte indices agree because find is on lowercased
            // copy of the same string prefix).
            if let Some(v) = parse_number_after(s, idx + marker.len()) {
                if v > 0.0 {
                    return Some(v);
                }
            }
        }
    }
    None
}

fn balance_near(s: &str) -> Option<f64> {
    let lower = s.to_lowercase();
    for kw in ["bal:", "balance", "bal ", "avl bal"] {
        if let Some(idx) = lower.find(kw) {
            // Search a window after the keyword for a currency amount.
            let window_end = (idx + 40).min(s.len());
            if let Some(v) = amount_after_marker(&s[idx..window_end]) {
                return Some(v);
            }
            if let Some(v) = parse_number_after(s, idx + kw.len()) {
                return Some(v);
            }
        }
    }
    None
}

fn merchant_near(s: &str, sender: &str) -> Option<String> {
    let lower = s.to_lowercase();
    for kw in [" at ", " to ", " from ", "payment to ", "paid to "] {
        if let Some(idx) = lower.find(kw) {
            let rest = s[idx + kw.len()..].trim();
            let cleaned: String = rest
                .chars()
                .take_while(|c| *c != '.' && *c != ',' && *c != '\n')
                .collect();
            let stop = ["on", "via", "dated", "ref", "txn", "date", "using"];
            let words: Vec<&str> = cleaned
                .split_whitespace()
                .take_while(|w| !stop.contains(&w.to_lowercase().as_str()))
                .take(3)
                .collect();
            let merchant = words.join(" ");
            let merchant = merchant.trim().trim_matches(|c| c == '-' || c == ':');
            if merchant.len() >= 2 && merchant.len() <= 40 && !merchant.chars().all(|c| c.is_ascii_digit()) {
                return Some(merchant.to_string());
            }
        }
    }
    // Fallback: alphabetic sender ids like "HDFCBK" / "AMAZON" are merchants-ish.
    let sender_clean: String = sender.chars().filter(|c| c.is_alphabetic() || *c == ' ').collect();
    let sender_clean = sender_clean.trim();
    if sender_clean.len() >= 3 && sender_clean.len() <= 30 {
        Some(sender_clean.to_string())
    } else {
        None
    }
}

pub fn parse_transaction(body: &str, sender: &str) -> Option<ParsedTx> {
    let lower = body.to_lowercase();
    let debit_words = ["debited", "debit", "spent", "withdrawn", "sent to", "paid to", "payment of"];
    let credit_words = ["credited", "credit", "received", "deposited", "refund", "salary"];
    let is_debit = debit_words.iter().any(|w| lower.contains(w));
    let is_credit = credit_words.iter().any(|w| lower.contains(w));
    if is_debit == is_credit {
        return None; // ambiguous or not a transaction
    }
    let amount = amount_after_marker(body)?;
    if amount <= 0.0 || amount > 10_000_000.0 {
        return None;
    }
    Some(ParsedTx {
        amount,
        direction: if is_debit { "debit".into() } else { "credit".into() },
        merchant: merchant_near(body, sender),
        balance: balance_near(body),
    })
}

pub fn is_subscription_alert(body: &str) -> bool {
    let lower = body.to_lowercase();
    ["renew", "subscription", "premium", "auto-debit", "recurring payment"]
        .iter()
        .any(|k| lower.contains(k))
}

pub fn format_amount(amount: f64) -> String {
    format!("₹{}", amount.round() as i64)
}

pub struct SmsAgent {
    pub enabled: bool,
    pub interval_seconds: u64,
    pub limit: usize,
    pub redact_otp: bool,
    pub money_enabled: bool,
}

#[async_trait]
impl Worker for SmsAgent {
    fn name(&self) -> &'static str {
        "sms"
    }
    fn interval_seconds(&self) -> u64 {
        self.interval_seconds
    }
    fn enabled(&self) -> bool {
        self.enabled
    }
    async fn tick(&self, ctx: &AgentContext) -> Result<Vec<Event>> {
        let limit = self.limit.clamp(1, 100).to_string();
        let Some(text) = crate::device::run_cmd("termux-sms-list", &["-l", &limit, "-t", "inbox"], 10).await else {
            tracing::debug!("sms: termux-sms-list unavailable (install termux-api + grant SMS permission)");
            return Ok(vec![]);
        };
        let mut events = Vec::new();
        for msg in parse_sms_list(&text) {
            let hash = sms_hash(&msg);
            let body_display = if self.redact_otp { redact_otp_text(&msg.body) } else { msg.body.clone() };
            let looks_otp = ["otp", "verification code", "one-time"].iter().any(|k| msg.body.to_lowercase().contains(k));
            events.push(Event::new(
                "sms",
                "new_sms",
                format!("SMS from {}", msg.sender),
                format!("From {}: {}", msg.sender, body_display.chars().take(400).collect::<String>()),
                if looks_otp { Priority::Medium } else { Priority::Low },
                hash.clone(),
            ));
            if self.money_enabled {
                if let Some(tx) = parse_transaction(&msg.body, &msg.sender) {
                    let inserted = repositories::insert_transaction_if_new(
                        &ctx.db,
                        &hash,
                        tx.amount,
                        &tx.direction,
                        tx.merchant.as_deref(),
                        tx.balance,
                        Some(&msg.sender),
                        &msg.body.chars().take(500).collect::<String>(),
                    )
                    .await
                    .unwrap_or(false);
                    if inserted {
                        let verb = if tx.direction == "debit" { "Spent" } else { "Received" };
                        let who = tx.merchant.clone().unwrap_or_else(|| msg.sender.clone());
                        let bal = tx.balance.map(|b| format!(" · balance ₹{b:.0}")).unwrap_or_default();
                        events.push(Event::new(
                            "sms",
                            "transaction",
                            format!("{verb} {} — {who}", format_amount(tx.amount)),
                            format!("{verb} {} via {} ({}){bal}", format_amount(tx.amount), who, tx.direction),
                            if tx.direction == "debit" { Priority::Medium } else { Priority::Low },
                            format!("sms-tx:{hash}"),
                        ));
                    }
                }
                if is_subscription_alert(&msg.body) {
                    events.push(Event::new(
                        "sms",
                        "subscription",
                        "Subscription / renewal notice".to_string(),
                        format!("From {}: {}", msg.sender, body_display.chars().take(300).collect::<String>()),
                        Priority::Medium,
                        format!("sms-sub:{hash}"),
                    ));
                }
            }
        }
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sms_variants_and_redacts() {
        let text = r#"[{"number":"+919876543210","body":"Your OTP is 48291. Do not share.","read":false,"date":"2026-12-15 10:00"},{"sender":"HDFCBK","message":"Rs.500 debited","received":"2026-12-15"}]"#;
        let msgs = parse_sms_list(text);
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].sender, "+919876543210");
        let red = redact_otp_text(&msgs[0].body);
        assert!(red.contains("••••"), "got {red}");
        assert!(!red.contains("48291"));
        // No sensitive keyword -> untouched.
        assert_eq!(redact_otp_text("Meeting at 12345 places"), "Meeting at 12345 places");
    }

    #[test]
    fn parses_indian_transactions() {
        let body = "Rs.1,234.00 debited from A/C XX1234 at AMAZON on 12-12-26. Bal: Rs.5,678.90";
        let tx = parse_transaction(body, "HDFCBK").unwrap();
        assert_eq!(tx.direction, "debit");
        assert!((tx.amount - 1234.0).abs() < 0.01);
        assert_eq!(tx.merchant.as_deref(), Some("AMAZON"));
        assert!((tx.balance.unwrap() - 5678.90).abs() < 0.01);

        let credit = "INR 25,000 credited to your account from EMPLOYER. Salary received.";
        let tx2 = parse_transaction(credit, "SBIINB").unwrap();
        assert_eq!(tx2.direction, "credit");
        assert_eq!(tx2.amount, 25000.0);

        assert!(parse_transaction("Your balance is Rs.900", "BANK").is_none());
        assert!(parse_transaction("Meeting moved to 5pm, code 1234", "HR").is_none());
        assert!(is_subscription_alert("Your Netflix subscription will renew tomorrow for Rs.649"));
        assert!(!is_subscription_alert("Lunch at 1pm?"));
    }
}
