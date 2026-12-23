//! Live provider balance and usage queries for DeepSeek and Subconscious.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use serde_json::Value;

use crate::config::ProviderEndpoint;
use crate::http::HttpClient;

#[derive(Clone, Debug)]
pub struct DeepSeekBalance {
    pub is_available: bool,
    pub currency: String,
    pub total_balance: String,
    pub topped_up_balance: String,
    pub granted_balance: String,
}

#[derive(Clone, Debug)]
pub struct SubconsciousModelUsage {
    pub slug: String,
    pub consumed_today: u64,
}

#[derive(Clone, Debug)]
pub struct SubconsciousUsage {
    pub billing_terms: String,
    pub balance_dollars: Option<f64>,
    pub overage_dollars: Option<f64>,
    pub models: Vec<SubconsciousModelUsage>,
}

#[derive(Clone, Debug, Default)]
pub struct ProviderBalances {
    pub deepseek: Option<DeepSeekBalance>,
    pub deepseek_error: Option<String>,
    pub subconscious: Option<SubconsciousUsage>,
    pub subconscious_error: Option<String>,
}

pub fn fetch_all_balances() -> ProviderBalances {
    let mut out = ProviderBalances::default();
    let Ok(http) = HttpClient::new(Some(10)) else {
        out.deepseek_error = Some("http init failed".to_string());
        out.subconscious_error = Some("http init failed".to_string());
        return out;
    };

    match fetch_deepseek_balance(&http) {
        Ok(b) => out.deepseek = Some(b),
        Err(e) => out.deepseek_error = Some(e),
    }
    match fetch_subconscious_usage(&http) {
        Ok(u) => out.subconscious = Some(u),
        Err(e) => out.subconscious_error = Some(e),
    }
    out
}

fn fetch_deepseek_balance(http: &HttpClient) -> core::result::Result<DeepSeekBalance, String> {
    let ep = ProviderEndpoint::resolve("deepseek/deepseek-flash", None, None)
        .map_err(|e| e.to_string())?;
    let auth = format!("Bearer {}", ep.api_key);
    let resp = http
        .get(
            "https://api.deepseek.com/user/balance",
            &[("Authorization", auth.as_str())],
        )
        .map_err(|e| e.to_string())?;
    if !resp.is_success() {
        return Err(format!("HTTP {}", resp.status));
    }
    let root: Value = serde_json::from_slice(&resp.body).map_err(|e| e.to_string())?;
    let is_available = root
        .get("is_available")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let info = root
        .get("balance_infos")
        .and_then(Value::as_array)
        .and_then(|a| a.first());
    Ok(DeepSeekBalance {
        is_available,
        currency: info
            .and_then(|i| i.get("currency"))
            .and_then(Value::as_str)
            .unwrap_or("USD")
            .to_string(),
        total_balance: info
            .and_then(|i| i.get("total_balance"))
            .and_then(Value::as_str)
            .unwrap_or("0.00")
            .to_string(),
        topped_up_balance: info
            .and_then(|i| i.get("topped_up_balance"))
            .and_then(Value::as_str)
            .unwrap_or("0.00")
            .to_string(),
        granted_balance: info
            .and_then(|i| i.get("granted_balance"))
            .and_then(Value::as_str)
            .unwrap_or("0.00")
            .to_string(),
    })
}

fn fetch_subconscious_usage(http: &HttpClient) -> core::result::Result<SubconsciousUsage, String> {
    let ep = ProviderEndpoint::resolve("subconscious/subconscious/deepseek-v4.1-flash-1214", None, None)
        .map_err(|e| e.to_string())?;
    let auth = format!("Bearer {}", ep.api_key);
    let base = eko::env::var("SUBCONSCIOUS_URL")
        .unwrap_or_else(|| "https://platform.subconscious.dev".to_string());
    let url = format!("{}/api/v1/usage", base.trim_end_matches('/'));
    let resp = http
        .get(&url, &[("Authorization", auth.as_str())])
        .map_err(|e| e.to_string())?;
    if !resp.is_success() {
        return Err(format!("HTTP {}", resp.status));
    }
    let root: Value = serde_json::from_slice(&resp.body).map_err(|e| e.to_string())?;
    let billing_terms = root
        .get("billingTerms")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    let credits = root.get("credits");
    let balance_dollars = credits
        .and_then(|c| c.get("balanceDollars"))
        .and_then(Value::as_f64);
    let overage_dollars = credits
        .and_then(|c| c.get("overageThisPeriodDollars"))
        .and_then(Value::as_f64);
    let mut models = Vec::new();
    if let Some(arr) = root.get("models").and_then(Value::as_array) {
        for item in arr {
            let slug = item
                .get("slug")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let consumed_today = item
                .get("consumedToday")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            if !slug.is_empty() {
                models.push(SubconsciousModelUsage {
                    slug,
                    consumed_today,
                });
            }
        }
    }
    Ok(SubconsciousUsage {
        billing_terms,
        balance_dollars,
        overage_dollars,
        models,
    })
}
