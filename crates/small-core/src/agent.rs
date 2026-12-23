//! Headless, low-token agent execution loop.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;

use crate::config::{ProviderEndpoint, ReasoningEffort};
use crate::http::HttpClient;
use crate::protocol::{call_model, ChatMessage};
use crate::tools::execute_tool;
use crate::trace::{SessionTrace, StepUsage};
use crate::Result;

const SYSTEM_PROMPT: &str = "\
You are small-cli, a lean headless coding subagent. Minimize turns and tokens:
- Batch related file reads and searches into 1 compound bash call or parallel read/grep calls.
- Apply edits in 1-2 apply_patch calls (or bash for bulk file moves).
- Filter build/check output to errors only (never dump full build logs).
- Stop immediately once verified and return a concise 3-5 line summary.";

#[derive(Clone, Debug)]
pub struct RunOptions {
    pub cwd: String,
    pub max_steps: usize,
    pub prune_keep_recent: usize,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub timeout_secs: Option<u64>,
    pub trace_jsonl: Option<String>,
}

#[derive(Clone, Debug)]
pub struct RunResult {
    pub final_text: String,
    pub trace: SessionTrace,
}

pub fn run_headless(
    endpoint: &ProviderEndpoint,
    prompt: &str,
    opts: &RunOptions,
    mut on_step: impl FnMut(&StepUsage),
) -> Result<RunResult> {
    let http = HttpClient::new(opts.timeout_secs)?;
    let system = format!("{SYSTEM_PROMPT}\n\nWorkspace: {}", opts.cwd);
    let mut messages = vec![
        ChatMessage::System(system),
        ChatMessage::User(prompt.to_string()),
    ];
    let mut trace = SessionTrace::new(endpoint.provider.clone(), endpoint.model.clone());
    let mut final_text = String::new();

    for step in 1..=opts.max_steps {
        let t0 = eko::time::Instant::now();
        let (resp, pruned) = call_model(
            &http,
            endpoint,
            &messages,
            opts.reasoning_effort,
            opts.prune_keep_recent,
        )?;
        let elapsed_ms = t0.elapsed().as_millis() as u64;
        let est_cost = endpoint.estimate_cost_usd(
            resp.input_tokens,
            resp.cache_read_tokens,
            resp.output_tokens,
        );
        let usage = StepUsage {
            step,
            input_tokens: resp.input_tokens,
            cache_read_tokens: resp.cache_read_tokens,
            output_tokens: resp.output_tokens,
            total_tokens: resp.total_tokens,
            tool_calls: resp.tool_calls.len(),
            pruned_tool_outputs: pruned,
            elapsed_ms,
            est_cost_usd: est_cost,
        };
        on_step(&usage);
        trace.record(usage);

        if resp.tool_calls.is_empty() {
            final_text = resp.text;
            break;
        }

        let calls = resp.tool_calls.clone();
        messages.push(ChatMessage::Assistant {
            text: resp.text,
            reasoning_content: resp.reasoning_content,
            tool_calls: resp.tool_calls,
        });

        let tool_timeout = opts.timeout_secs.unwrap_or(60);
        for tc in calls {
            let output = execute_tool(&opts.cwd, &tc.name, &tc.arguments, tool_timeout);
            messages.push(ChatMessage::ToolResult {
                call_id: tc.id,
                name: tc.name,
                output,
            });
        }
    }

    if let Some(ref path) = opts.trace_jsonl {
        trace.append_jsonl(path);
    } else if let Some(default_path) = crate::trace::default_trace_jsonl_path() {
        trace.append_jsonl(&default_path);
    }

    Ok(RunResult { final_text, trace })
}
