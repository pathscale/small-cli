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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PruneConfig {
    /// Whether stale tool-output pruning is enabled.
    pub enabled: bool,
    /// Number of most-recent tool outputs to keep verbatim.
    pub keep_recent: usize,
    /// Prune in stable chunks of this many tool outputs to preserve KV cache prefix stability.
    pub chunk_size: usize,
    /// Only trigger pruning once estimated prompt tokens reach this threshold (0 = always count-based).
    pub min_tokens: usize,
}

impl Default for PruneConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            keep_recent: 6,
            chunk_size: 16,
            min_tokens: 64_000,
        }
    }
}

impl PruneConfig {
    /// Resolve prune settings with precedence:
    /// built-in defaults < `~/.config/small-cli/config.json` (global -> provider -> provider/model)
    /// < env vars (`SMALL_PRUNE`, `SMALL_PRUNE_KEEP`, `SMALL_PRUNE_CHUNK`, `SMALL_PRUNE_MIN_TOKENS`)
    /// < explicit CLI overrides.
    pub fn resolve(
        provider: &str,
        model: &str,
        cli_enabled: Option<bool>,
        cli_keep_recent: Option<usize>,
        cli_chunk_size: Option<usize>,
        cli_min_tokens: Option<usize>,
    ) -> Self {
        let mut cfg = Self::default();

        if let Some(root) = load_local_config_json() {
            if let Some(obj) = root.get("prune").and_then(Value::as_object) {
                cfg.apply_json_object(obj);
            }
            if let Some(obj) = root
                .get("providers")
                .and_then(|p| p.get(provider))
                .and_then(Value::as_object)
            {
                cfg.apply_json_object(obj);
                if let Some(sub) = obj.get("prune").and_then(Value::as_object) {
                    cfg.apply_json_object(sub);
                }
            }
            let full_key = format!("{provider}/{model}");
            for key in [model, full_key.as_str()] {
                if let Some(obj) = root
                    .get("models")
                    .and_then(|m| m.get(key))
                    .and_then(Value::as_object)
                {
                    cfg.apply_json_object(obj);
                    if let Some(sub) = obj.get("prune").and_then(Value::as_object) {
                        cfg.apply_json_object(sub);
                    }
                }
            }
        }

        if let Some(v) = eko::env::var("SMALL_PRUNE") {
            let low = v.trim().to_ascii_lowercase();
            if matches!(low.as_str(), "0" | "false" | "off" | "no") {
                cfg.enabled = false;
            } else if matches!(low.as_str(), "1" | "true" | "on" | "yes") {
                cfg.enabled = true;
            }
        }
        if let Some(v) = eko::env::var("SMALL_PRUNE_KEEP").and_then(|s| s.parse().ok()) {
            cfg.keep_recent = v;
        }
        if let Some(v) = eko::env::var("SMALL_PRUNE_CHUNK").and_then(|s| s.parse().ok()) {
            cfg.chunk_size = v;
        }
        if let Some(v) = eko::env::var("SMALL_PRUNE_MIN_TOKENS").and_then(|s| s.parse().ok()) {
            cfg.min_tokens = v;
        }

        if let Some(v) = cli_enabled {
            cfg.enabled = v;
        }
        if let Some(v) = cli_keep_recent {
            cfg.keep_recent = v;
        }
        if let Some(v) = cli_chunk_size {
            cfg.chunk_size = v;
        }
        if let Some(v) = cli_min_tokens {
            cfg.min_tokens = v;
        }
        if cfg.chunk_size == 0 {
            cfg.chunk_size = 1;
        }
        cfg
    }

    fn apply_json_object(&mut self, obj: &serde_json::Map<String, Value>) {
        if let Some(v) = obj.get("enabled").or_else(|| obj.get("prune_enabled")).and_then(Value::as_bool) {
            self.enabled = v;
        }
        if let Some(v) = obj.get("keep_recent").or_else(|| obj.get("prune_keep")).and_then(Value::as_u64) {
            self.keep_recent = v as usize;
        }
        if let Some(v) = obj.get("chunk_size").or_else(|| obj.get("prune_chunk")).and_then(Value::as_u64) {
            self.chunk_size = (v as usize).max(1);
        }
        if let Some(v) = obj.get("min_tokens").or_else(|| obj.get("prune_min_tokens")).and_then(Value::as_u64) {
            self.min_tokens = v as usize;
        }
    }
}

fn load_local_config_json() -> Option<Value> {
    let path = eko::env::var("SMALL_CONFIG_PATH").or_else(|| {
        eko::env::var("HOME").map(|h| format!("{h}/.config/small-cli/config.json"))
    })?;
    let raw = eko::file::read_to_string(&path).ok()?;
    serde_json::from_str::<Value>(&raw).ok()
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
                "subconscious" => {
                    let m = model.to_ascii_lowercase();
                    let is_marathon = m.contains("marathon");
                    let (in_usd, cache_usd, out_usd) = if m.contains("inkling") {
                        if is_marathon {
                            (0.30, 0.03, 1.00)
                        } else {
                            (0.27, 0.03, 0.90)
                        }
                    } else if m.contains("1017") {
                        if is_marathon {
                            (0.30, 0.007, 1.20)
                        } else {
                            (0.27, 0.0063, 1.08)
                        }
                    } else if is_marathon {
                        (0.30, 0.006, 1.20)
                    } else {
                        (0.27, 0.006, 1.08)
                    };
                    (
                        "https://api.subconscious.dev/v1",
                        WireFormat::AnthropicMessages,
                        "SUBCONSCIOUS_API_KEY",
                        false,
                        in_usd,
                        cache_usd,
                        out_usd,
                    )
                }
                "anthropic" => (
                    "https://api.anthropic.com/v1",
                    WireFormat::AnthropicMessages,
                    "ANTHROPIC_API_KEY",
                    false,
                    3.0,
                    0.30,
                    15.0,
                ),
                "openai" => (
                    "https://api.openai.com/v1",
                    WireFormat::OpenAiChat,
                    "OPENAI_API_KEY",
                    false,
                    2.50,
                    1.25,
                    10.0,
                ),
                "openrouter" => (
                    "https://openrouter.ai/api/v1",
                    WireFormat::OpenAiChat,
                    "OPENROUTER_API_KEY",
                    model.to_ascii_lowercase().contains("deepseek"),
                    0.0,
                    0.0,
                    0.0,
                ),
                "ollama" | "local" => {
                    let base = base_url_override
                        .map(String::from)
                        .or_else(|| eko::env::var("OLLAMA_HOST"))
                        .or_else(|| eko::env::var("SMALL_BASE_URL"))
                        .unwrap_or_else(|| "http://127.0.0.1:11434/v1".to_string());
                    let base = base.trim_end_matches('/');
                    let url = if base.ends_with("/chat/completions") {
                        base.to_string()
                    } else if base.ends_with("/v1") {
                        format!("{base}/chat/completions")
                    } else {
                        format!("{base}/v1/chat/completions")
                    };
                    let api_key = api_key_override
                        .map(String::from)
                        .or_else(|| eko::env::var("SMALL_API_KEY"))
                        .unwrap_or_else(|| "ollama".to_string());
                    return Ok(Self {
                        provider: provider.clone(),
                        model,
                        url,
                        api_key,
                        wire: WireFormat::OpenAiChat,
                        requires_reasoning_content: false,
                        input_usd_per_m: 0.0,
                        cache_read_usd_per_m: 0.0,
                        output_usd_per_m: 0.0,
                    });
                }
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
