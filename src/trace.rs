//! Per-step and session-summary token and cost tracing.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ToolOutputStat {
    pub name: String,
    pub raw_bytes: usize,
    pub kept_bytes: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub teed_to: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct StepUsage {
    pub step: usize,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub tool_calls: usize,
    pub pruned_tool_outputs: usize,
    pub elapsed_ms: u64,
    #[serde(default)]
    pub tool_elapsed_ms: u64,
    pub est_cost_usd: f64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_outputs: Vec<ToolOutputStat>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SessionTrace {
    pub provider: String,
    pub model: String,
    pub steps: Vec<StepUsage>,
    pub total_input_tokens: u64,
    pub total_cache_read_tokens: u64,
    pub total_output_tokens: u64,
    pub total_tokens: u64,
    pub total_tool_calls: usize,
    pub total_elapsed_ms: u64,
    #[serde(default)]
    pub total_tool_elapsed_ms: u64,
    pub total_cost_usd: f64,
}

pub fn default_trace_jsonl_path() -> Option<String> {
    if let Some(p) = eko::env::var("SMALL_TRACE_JSONL") {
        if !p.trim().is_empty() {
            return Some(p);
        }
    }
    let home = eko::env::var("HOME")?;
    let dir = format!("{home}/.local/state/small-cli");
    let _ = eko::file::create_dir_all(&dir);
    Some(format!("{dir}/runs.jsonl"))
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ToolCallLog {
    pub tool: String,
    pub route: String,
    pub ms: u64,
    pub summary: String,
}

pub fn default_tool_log_path() -> Option<String> {
    if let Some(p) = eko::env::var("SMALL_TOOL_LOG_JSONL") {
        if !p.trim().is_empty() {
            return Some(p);
        }
    }
    let home = eko::env::var("HOME")?;
    let dir = format!("{home}/.local/state/small-cli");
    let _ = eko::file::create_dir_all(&dir);
    Some(format!("{dir}/tools.jsonl"))
}

pub fn append_tool_call_log(entry: &ToolCallLog) {
    let Some(path) = default_tool_log_path() else {
        return;
    };
    let Ok(line) = serde_json::to_string(entry) else {
        return;
    };
    let existing = eko::file::read_to_string(&path).unwrap_or_default();
    let mut lines: Vec<&str> = existing.lines().filter(|l| !l.trim().is_empty()).collect();
    if lines.len() >= 500 {
        lines.drain(0..(lines.len() - 499));
    }
    let mut out = String::with_capacity(existing.len() + line.len() + 2);
    for l in lines {
        out.push_str(l);
        out.push('\n');
    }
    out.push_str(&line);
    out.push('\n');
    let _ = eko::file::write(&path, out.as_bytes());
}

pub fn load_recent_tool_calls(path: &str, max_entries: usize) -> Vec<ToolCallLog> {
    let Ok(raw) = eko::file::read_to_string(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in raw.lines().rev() {
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(t) = serde_json::from_str::<ToolCallLog>(line) {
            out.push(t);
            if out.len() >= max_entries {
                break;
            }
        }
    }
    out
}

pub fn load_recent_traces(path: &str, max_entries: usize) -> Vec<SessionTrace> {
    let Ok(raw) = eko::file::read_to_string(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in raw.lines().rev() {
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(t) = serde_json::from_str::<SessionTrace>(line) {
            out.push(t);
            if out.len() >= max_entries {
                break;
            }
        }
    }
    out
}

impl SessionTrace {
    pub fn new(provider: String, model: String) -> Self {
        Self {
            provider,
            model,
            ..Self::default()
        }
    }

    pub fn record(&mut self, usage: StepUsage) {
        self.total_input_tokens += usage.input_tokens;
        self.total_cache_read_tokens += usage.cache_read_tokens;
        self.total_output_tokens += usage.output_tokens;
        self.total_tokens += usage.total_tokens;
        self.total_tool_calls += usage.tool_calls;
        self.total_elapsed_ms += usage.elapsed_ms;
        self.total_tool_elapsed_ms += usage.tool_elapsed_ms;
        self.total_cost_usd += usage.est_cost_usd;
        self.steps.push(usage);
    }

    pub fn output_tps(&self) -> f64 {
        if self.total_elapsed_ms > 0 {
            self.total_output_tokens as f64 / (self.total_elapsed_ms as f64 / 1000.0)
        } else {
            0.0
        }
    }

    pub fn cache_hit_pct(&self) -> f64 {
        if self.total_input_tokens > 0 {
            let denom = if self.total_cache_read_tokens > self.total_input_tokens {
                self.total_input_tokens + self.total_cache_read_tokens
            } else {
                self.total_input_tokens
            };
            (self.total_cache_read_tokens as f64 / denom as f64) * 100.0
        } else {
            0.0
        }
    }

    pub fn summary_line(&self) -> String {
        format!(
            "[small-trace] model={}/{} steps={} tool_calls={} input={} cache_read={} output={} total={} cost=${:.5} elapsed_ms={} cache_pct={:.0}% tps={:.1} tool_ms={}",
            self.provider,
            self.model,
            self.steps.len(),
            self.total_tool_calls,
            self.total_input_tokens,
            self.total_cache_read_tokens,
            self.total_output_tokens,
            self.total_tokens,
            self.total_cost_usd,
            self.total_elapsed_ms,
            self.cache_hit_pct(),
            self.output_tps(),
            self.total_tool_elapsed_ms,
        )
    }

    pub fn append_jsonl(&self, path: &str) {
        if let Ok(line) = serde_json::to_string(self) {
            let mut out = eko::file::read_to_string(path).unwrap_or_default();
            out.push_str(&line);
            out.push('\n');
            let _ = eko::file::write(path, out.as_bytes());
        }
    }
}
