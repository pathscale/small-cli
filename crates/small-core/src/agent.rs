//! Headless, low-token agent execution loop.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;

use crate::config::{ProviderEndpoint, PruneConfig, ReasoningEffort};
use crate::http::HttpClient;
use crate::protocol::{call_model, ChatMessage};
use crate::tools::{
    cap_and_tee_output, execute_tool_raw, MAX_STEP_TOOL_OUTPUT_BYTES, MAX_TOOL_OUTPUT_BYTES,
};
use crate::trace::{SessionTrace, StepUsage, ToolOutputStat};
use crate::Result;

const INJECT_PREFIX: &str = "AC: `agentcode text-search --path <dir> --query <q> --mode exact|contains|prefix --occurrences-plain --limit 80` (no grep -r/broad find); `read` (no sed/cat); `apply_patch` (no sed -i).\nPS/0.2: `@model!(k:v) limit(k:v) else @fb`, `@file:path`, `/skill`; honor or report `requested->applied` (no silent drop/sub).\n";

const SYSTEM_PROMPT: &str = "\
You are small-cli, a lean headless coding subagent. Minimize turns and tokens:
- Batch related file reads and searches into 1 compound bash call or parallel read/grep calls.
- Apply edits in 1-2 apply_patch calls (or bash for bulk file moves).
- Filter build/check output to errors only (never dump full build logs).
- Never run grep -r, sed -i, or broad find; scope searches to explicit paths.
- Stop immediately once verified and return a concise 3-5 line summary.";

#[derive(Clone, Debug)]
pub struct RunOptions {
    pub cwd: String,
    pub max_steps: usize,
    pub prune: PruneConfig,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub timeout_secs: Option<u64>,
    pub trace_jsonl: Option<String>,
    pub steer_file: Option<String>,
    pub tool_mode: crate::hijack::ToolMode,
    pub inject_hints: bool,
    pub allow_dirs: alloc::vec::Vec<String>,
    pub block_paths: alloc::vec::Vec<String>,
}

#[derive(Clone, Debug)]
pub struct RunResult {
    pub final_text: String,
    pub trace: SessionTrace,
    pub hit_max_steps: bool,
}

enum SteerEvent {
    Cancel,
    Message(String),
}

fn take_steer(steer_file: Option<&str>) -> Option<SteerEvent> {
    let path = steer_file?;
    let raw = eko::file::read_to_string(path).ok()?;
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    let _ = eko::file::write(path, b"");
    let lower = text.to_ascii_lowercase();
    if lower == "cancel" || lower == "stop" || lower == "abort" {
        return Some(SteerEvent::Cancel);
    }
    Some(SteerEvent::Message(format!("[steer] {text}")))
}

fn max_step_tool_bytes() -> usize {
    eko::env::var("SMALL_MAX_STEP_BYTES")
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(MAX_STEP_TOOL_OUTPUT_BYTES)
}

pub fn run_headless(
    endpoint: &ProviderEndpoint,
    prompt: &str,
    opts: &RunOptions,
    mut on_step: impl FnMut(&StepUsage),
) -> Result<RunResult> {
    let http = HttpClient::new(opts.timeout_secs)?;
    let system = if opts.inject_hints {
        format!("{INJECT_PREFIX}{SYSTEM_PROMPT}\n\nWorkspace: {}", opts.cwd)
    } else {
        format!("{SYSTEM_PROMPT}\n\nWorkspace: {}", opts.cwd)
    };
    let mut messages = vec![
        ChatMessage::System(system),
        ChatMessage::User(prompt.to_string()),
    ];
    let mut trace = SessionTrace::new(endpoint.provider.clone(), endpoint.model.clone());
    let mut final_text = String::new();
    let mut completed = false;

    let step_limit = if opts.max_steps == 0 {
        usize::MAX
    } else {
        opts.max_steps
    };
    for step in 1..=step_limit {
        if let Some(event) = take_steer(opts.steer_file.as_deref()) {
            match event {
                SteerEvent::Cancel => {
                    final_text = "[steered: cancelled]".into();
                    completed = true;
                    break;
                }
                SteerEvent::Message(text) => messages.push(ChatMessage::User(text)),
            }
        }
        let t0 = eko::time::Instant::now();
        let (resp, pruned) = call_model(
            &http,
            endpoint,
            &messages,
            opts.reasoning_effort,
            opts.prune,
        )?;
        let elapsed_ms = t0.elapsed().as_millis() as u64;
        let est_cost = endpoint.estimate_cost_usd(
            resp.input_tokens,
            resp.cache_read_tokens,
            resp.output_tokens,
        );
        if resp.tool_calls.is_empty() {
            let usage = StepUsage {
                step,
                input_tokens: resp.input_tokens,
                cache_read_tokens: resp.cache_read_tokens,
                output_tokens: resp.output_tokens,
                total_tokens: resp.total_tokens,
                tool_calls: 0,
                pruned_tool_outputs: pruned,
                elapsed_ms,
                tool_elapsed_ms: 0,
                est_cost_usd: est_cost,
                tool_outputs: alloc::vec::Vec::new(),
            };
            on_step(&usage);
            trace.record(usage);
            final_text = resp.text;
            completed = true;
            break;
        }

        let calls = resp.tool_calls.clone();
        let tool_call_count = calls.len();
        messages.push(ChatMessage::Assistant {
            text: resp.text,
            reasoning_content: resp.reasoning_content,
            tool_calls: resp.tool_calls,
        });

        let tool_timeout = opts.timeout_secs.unwrap_or(60);
        let mut step_budget = max_step_tool_bytes();
        let mut stats = alloc::vec::Vec::with_capacity(tool_call_count);
        let t_tools = eko::time::Instant::now();
        for (idx, tc) in calls.into_iter().enumerate() {
            let call_idx = idx + 1;
            let raw = execute_tool_raw(
                &opts.cwd,
                &tc.name,
                &tc.arguments,
                tool_timeout,
                opts.tool_mode,
                &opts.allow_dirs,
                &opts.block_paths,
            );
            let per_call = MAX_TOOL_OUTPUT_BYTES.min(step_budget);
            let (kept, raw_bytes, teed_to) =
                cap_and_tee_output(raw, per_call, step, call_idx);
            let kept_bytes = kept.len();
            step_budget = step_budget.saturating_sub(kept_bytes);
            stats.push(ToolOutputStat {
                name: tc.name.clone(),
                raw_bytes,
                kept_bytes,
                teed_to,
            });
            messages.push(ChatMessage::ToolResult {
                call_id: tc.id,
                name: tc.name,
                output: kept,
            });
        }
        let tool_elapsed_ms = t_tools.elapsed().as_millis() as u64;

        let usage = StepUsage {
            step,
            input_tokens: resp.input_tokens,
            cache_read_tokens: resp.cache_read_tokens,
            output_tokens: resp.output_tokens,
            total_tokens: resp.total_tokens,
            tool_calls: tool_call_count,
            pruned_tool_outputs: pruned,
            elapsed_ms,
            tool_elapsed_ms,
            est_cost_usd: est_cost,
            tool_outputs: stats,
        };
        on_step(&usage);
        trace.record(usage);

        if let Some(event) = take_steer(opts.steer_file.as_deref()) {
            match event {
                SteerEvent::Cancel => {
                    final_text = "[steered: cancelled]".into();
                    completed = true;
                    break;
                }
                SteerEvent::Message(text) => messages.push(ChatMessage::User(text)),
            }
        }
    }

    if let Some(ref path) = opts.trace_jsonl {
        trace.append_jsonl(path);
    } else if let Some(default_path) = crate::trace::default_trace_jsonl_path() {
        trace.append_jsonl(&default_path);
    }

    Ok(RunResult {
        final_text,
        trace,
        hit_max_steps: !completed && opts.max_steps > 0,
    })
}
