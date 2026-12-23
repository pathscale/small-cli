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
        self.total_cost_usd += usage.est_cost_usd;
        self.steps.push(usage);
    }

    pub fn summary_line(&self) -> String {
        format!(
            "[small-trace] model={}/{} steps={} tool_calls={} input={} cache_read={} output={} total={} cost=${:.5} elapsed_ms={}",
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
