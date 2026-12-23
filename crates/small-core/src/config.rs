//! Provider resolution, pricing metadata, and credential loading.
//!
//! Credentials are read exclusively from environment variables or local user
//! auth files (`~/.config/small-cli/auth.json`, with optional read-only
//! fallback to `~/.local/state/crabcode/auth.json`). No keys are ever
//! embedded or logged.

use alloc::format;
use alloc::string::{String, ToString};
use serde_json::Value;

use crate::{Error, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireFormat {
    OpenAiChat,
    AnthropicMessages,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReasoningEffort {
    None,
    Low,
    Medium,
    High,
}

impl ReasoningEffort {
    pub fn parse(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "none" | "off" => Ok(Self::None),
            "low" => Ok(Self::Low),
            "medium" | "med" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            other => Err(Error::Config(format!(
                "invalid reasoning effort '{other}' (expected none, low, medium, high)"
            ))),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ProviderEndpoint {
    pub provider: String,
    pub model: String,
    pub url: String,
    pub api_key: String,
    pub wire: WireFormat,
    pub requires_reasoning_content: bool,
    /// USD per 1M input tokens (uncached).
    pub input_usd_per_m: f64,
    /// USD per 1M cache-read tokens.
    pub cache_read_usd_per_m: f64,
    /// USD per 1M output tokens.
    pub output_usd_per_m: f64,
}

impl ProviderEndpoint {
    pub fn resolve(
        model_spec: &str,
        base_url_override: Option<&str>,
        api_key_override: Option<&str>,
    ) -> Result<Self> {
        let (provider, model) = match model_spec.split_once('/') {
            Some((p, m)) if !p.is_empty() && !m.is_empty() => (p.to_ascii_lowercase(), m.to_string()),
            _ => {
                return Err(Error::Config(format!(
                    "model must be formatted as <provider>/<model>, got '{model_spec}'"
                )));
            }
        };

        let (default_base, wire, env_var, requires_reasoning_content, in_usd, cache_usd, out_usd) =
            match provider.as_str() {
                "deepseek" => (
                    "https://api.deepseek.com/v1",
                    WireFormat::OpenAiChat,
                    "DEEPSEEK_API_KEY",
                    true,
                    0.28,
                    0.028,
                    0.42,
                ),
                "openai" => (
                    "https://api.openai.com/v1",
                    WireFormat::OpenAiChat,
                    "OPENAI_API_KEY",
                    false,
                    1.0,
                    0.25,
                    4.0,
                ),
                "subconscious" => (
                    "https://api.subconscious.dev/v1",
                    WireFormat::AnthropicMessages,
                    "SUBCONSCIOUS_API_KEY",
                    false,
                    0.0,
                    0.0,
                    0.0,
                ),
                "anthropic" => (
                    "https://api.anthropic.com/v1",
                    WireFormat::AnthropicMessages,
                    "ANTHROPIC_API_KEY",
                    false,
                    3.0,
                    0.30,
                    15.0,
                ),
                other => {
                    let custom_base = base_url_override
                        .map(String::from)
                        .or_else(|| eko::env::var("SMALL_BASE_URL"))
                        .ok_or_else(|| {
                            Error::Config(format!(
                                "unknown provider '{other}': pass --base-url or SMALL_BASE_URL"
                            ))
                        })?;
                    let api_key = resolve_api_key(other, "SMALL_API_KEY", api_key_override)?;
                    let url = format!("{}/chat/completions", custom_base.trim_end_matches('/'));
                    let req_rc = model.to_ascii_lowercase().contains("deepseek")
                        || model.to_ascii_lowercase().contains("kimi");
                    return Ok(Self {
                        provider: other.to_string(),
                        model,
                        url,
                        api_key,
                        wire: WireFormat::OpenAiChat,
                        requires_reasoning_content: req_rc,
                        input_usd_per_m: 0.0,
                        cache_read_usd_per_m: 0.0,
                        output_usd_per_m: 0.0,
                    });
                }
            };

        let base = base_url_override
            .map(String::from)
            .or_else(|| eko::env::var("SMALL_BASE_URL"))
            .or_else(|| {
                if provider == "openai" {
                    eko::env::var("OPENAI_BASE_URL")
                } else {
                    None
                }
            })
            .unwrap_or_else(|| default_base.to_string());

        let endpoint_path = match wire {
            WireFormat::OpenAiChat => "chat/completions",
            WireFormat::AnthropicMessages => "messages",
        };
        let url = format!("{}/{endpoint_path}", base.trim_end_matches('/'));
        let api_key = resolve_api_key(&provider, env_var, api_key_override)?;

        Ok(Self {
            provider,
            model,
            url,
            api_key,
            wire,
            requires_reasoning_content,
            input_usd_per_m: in_usd,
            cache_read_usd_per_m: cache_usd,
            output_usd_per_m: out_usd,
        })
    }

    pub fn estimate_cost_usd(&self, input_tokens: u64, cache_read_tokens: u64, output_tokens: u64) -> f64 {
        let uncached = input_tokens.saturating_sub(cache_read_tokens);
        (uncached as f64 / 1_000_000.0) * self.input_usd_per_m
            + (cache_read_tokens as f64 / 1_000_000.0) * self.cache_read_usd_per_m
            + (output_tokens as f64 / 1_000_000.0) * self.output_usd_per_m
    }
}

fn resolve_api_key(provider: &str, env_var: &str, override_key: Option<&str>) -> Result<String> {
    if let Some(k) = override_key.filter(|s| !s.trim().is_empty()) {
        return Ok(k.trim().to_string());
    }
    if let Some(k) = eko::env::var(env_var).filter(|s| !s.trim().is_empty()) {
        return Ok(k.trim().to_string());
    }
    if let Some(k) = eko::env::var("SMALL_API_KEY").filter(|s| !s.trim().is_empty()) {
        return Ok(k.trim().to_string());
    }
    if let Some(k) = load_key_from_auth_files(provider) {
        return Ok(k);
    }
    Err(Error::Config(format!(
        "missing API key for provider '{provider}': set {env_var} or add it to ~/.config/small-cli/auth.json"
    )))
}

fn load_key_from_auth_files(provider: &str) -> Option<String> {
    let home = eko::env::var("HOME")?;
    let mut candidates = alloc::vec![
        format!("{home}/.config/small-cli/auth.json"),
        format!("{home}/.local/state/crabcode/auth.json"),
    ];
    if let Some(custom) = eko::env::var("SMALL_AUTH_PATH") {
        candidates.insert(0, custom);
    }

    for path in candidates {
        let Ok(raw) = eko::file::read_to_string(&path) else {
            continue;
        };
        let Ok(json) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        if let Some(entry) = json.get(provider) {
            if let Some(s) = entry.as_str().filter(|s| !s.trim().is_empty()) {
                return Some(s.trim().to_string());
            }
            if let Some(obj) = entry.as_object() {
                for field in ["api_key", "key", "token", "access_token"] {
                    if let Some(s) = obj
                        .get(field)
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                    {
                        return Some(s.trim().to_string());
                    }
                }
            }
        }
    }
    None
}
