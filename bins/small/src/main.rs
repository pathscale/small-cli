mod tui;

use small_core::agent::{run_headless, RunOptions};
use small_core::config::{ProviderEndpoint, PruneConfig, ReasoningEffort};

fn print_usage() {
    eprintln!(
        "small-cli 0.2.4 - ultra-lean, low-token headless coding subagent CLI\n\n\
         Usage:\n  \
           small-cli                                       Launch live TUI (when run on a TTY)\n  \
           small-cli -m <provider/model> [OPTIONS] <PROMPT...>\n  \
           small-cli tui [--balance-secs <N>] [--trace-jsonl <PATH>]\n  \
           small-cli balance\n\n\
         Options:\n  \
           -m, --model <PROVIDER/MODEL>     Model spec (e.g. deepseek/deepseek-flash, subconscious/subconscious/deepseek-v4.1-flash-1214)\n  \
           --cwd <DIR>                      Workspace directory (default: current directory)\n  \
           --max-steps <N>                  Max agent turns (default: 24)\n  \
           --prune-keep <N>                 Keep last N tool results verbatim (default: 6)\n  \
           --prune-chunk <N>                Prune stale tool results in N-item chunks for KV cache stability (default: 16)\n  \
           --prune-min-tokens <N>           Only prune once estimated prompt tokens >= N; 0 = count-based (default: 64000)\n  \
           --no-prune                       Disable stale tool-output pruning\n  \
           --reasoning-effort <LEVEL>       none | low | medium | high\n  \
           --base-url <URL>                 Override provider base URL\n  \
           --api-key <KEY>                  Override API key\n  \
           --timeout <SECS>                 Per-request HTTP timeout in seconds (default: 180)\n  \
           --trace-tokens                   Print per-step token trace to stderr\n  \
           --trace-jsonl <PATH>             Append session JSONL trace to PATH\n  \
           -p, --print                      Headless print mode (default)\n  \
           -h, --help                       Show this help\n  \
           -V, --version                    Show version\n\n\
         Local prune tuning (lowest -> highest precedence):\n  \
           defaults -> ~/.config/small-cli/config.json (prune / providers.<p> / models.<p>/<m>)\n  \
           -> env (SMALL_PRUNE, SMALL_PRUNE_KEEP, SMALL_PRUNE_CHUNK, SMALL_PRUNE_MIN_TOKENS) -> CLI flags"
    );
}

fn main() {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    if raw_args.is_empty() {
        if tui::is_tty() {
            tui::run_tui(600, None);
            std::process::exit(0);
        }
        print_usage();
        std::process::exit(2);
    }

    if raw_args[0] == "balance" {
        tui::print_balance_once();
        std::process::exit(0);
    }
    if raw_args[0] == "tui" {
        let mut balance_secs: u64 = 600;
        let mut trace_jsonl: Option<String> = None;
        let mut j = 1;
        while j < raw_args.len() {
            match raw_args[j].as_str() {
                "--refresh" | "--balance-secs" => {
                    j += 1;
                    if let Some(v) = raw_args.get(j).and_then(|s| s.parse().ok()) {
                        balance_secs = v;
                    }
                    j += 1;
                }
                "--trace-jsonl" => {
                    j += 1;
                    trace_jsonl = raw_args.get(j).cloned();
                    j += 1;
                }
                _ => j += 1,
            }
        }
        tui::run_tui(balance_secs, trace_jsonl.as_deref());
        std::process::exit(0);
    }

    let mut model: Option<String> = std::env::var("SMALL_MODEL").ok();
    let mut cwd: Option<String> = None;
    let mut max_steps: usize = 24;
    let mut cli_prune_enabled: Option<bool> = None;
    let mut cli_prune_keep: Option<usize> = None;
    let mut cli_prune_chunk: Option<usize> = None;
    let mut cli_prune_min_tokens: Option<usize> = None;
    let mut effort: Option<ReasoningEffort> = None;
    let mut base_url: Option<String> = None;
    let mut api_key: Option<String> = None;
    let mut timeout_secs: Option<u64> = None;
    let mut trace_tokens = false;
    let mut trace_jsonl: Option<String> = None;
    let mut prompt_parts: Vec<String> = Vec::new();

    let mut i = 0;
    while i < raw_args.len() {
        match raw_args[i].as_str() {
            "-h" | "--help" => {
                print_usage();
                std::process::exit(0);
            }
            "-V" | "--version" => {
                println!("small-cli 0.2.4");
                std::process::exit(0);
            }
            "-p" | "--print" | "--yolo" | "--dangerously-skip-permissions" => {
                i += 1;
            }
            "--trace-tokens" => {
                trace_tokens = true;
                i += 1;
            }
            "-m" | "--model" => {
                i += 1;
                model = raw_args.get(i).cloned();
                i += 1;
            }
            "--cwd" => {
                i += 1;
                cwd = raw_args.get(i).cloned();
                i += 1;
            }
            "--max-steps" => {
                i += 1;
                if let Some(v) = raw_args.get(i).and_then(|s| s.parse().ok()) {
                    max_steps = v;
                }
                i += 1;
            }
            "--prune-keep" => {
                i += 1;
                if let Some(v) = raw_args.get(i).and_then(|s| s.parse().ok()) {
                    cli_prune_keep = Some(v);
                }
                i += 1;
            }
            "--prune-chunk" => {
                i += 1;
                if let Some(v) = raw_args.get(i).and_then(|s| s.parse().ok()) {
                    cli_prune_chunk = Some(v);
                }
                i += 1;
            }
            "--prune-min-tokens" => {
                i += 1;
                if let Some(v) = raw_args.get(i).and_then(|s| s.parse().ok()) {
                    cli_prune_min_tokens = Some(v);
                }
                i += 1;
            }
            "--no-prune" => {
                cli_prune_enabled = Some(false);
                i += 1;
            }
            "--reasoning-effort" => {
                i += 1;
                if let Some(s) = raw_args.get(i) {
                    match ReasoningEffort::parse(s) {
                        Ok(e) => effort = Some(e),
                        Err(err) => {
                            eprintln!("small: {err}");
                            std::process::exit(2);
                        }
                    }
                }
                i += 1;
            }
            "--base-url" => {
                i += 1;
                base_url = raw_args.get(i).cloned();
                i += 1;
            }
            "--api-key" => {
                i += 1;
                api_key = raw_args.get(i).cloned();
                i += 1;
            }
            "--timeout" => {
                i += 1;
                timeout_secs = raw_args.get(i).and_then(|s| s.parse().ok());
                i += 1;
            }
            "--trace-jsonl" => {
                i += 1;
                trace_jsonl = raw_args.get(i).cloned();
                i += 1;
            }
            arg => {
                prompt_parts.push(arg.to_string());
                i += 1;
            }
        }
    }

    let model = match model {
        Some(m) if !m.is_empty() => m,
        _ => {
            eprintln!("small: error: --model <provider/model> (or SMALL_MODEL) is required");
            std::process::exit(2);
        }
    };
    let prompt = prompt_parts.join(" ");
    if prompt.trim().is_empty() {
        eprintln!("small: error: prompt is required");
        std::process::exit(2);
    }

    let cwd = cwd.unwrap_or_else(|| {
        std::env::current_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| ".".to_string())
    });

    let endpoint = match ProviderEndpoint::resolve(&model, base_url.as_deref(), api_key.as_deref())
    {
        Ok(ep) => ep,
        Err(err) => {
            eprintln!("small: {err}");
            std::process::exit(2);
        }
    };

    let prune = PruneConfig::resolve(
        &endpoint.provider,
        &endpoint.model,
        cli_prune_enabled,
        cli_prune_keep,
        cli_prune_chunk,
        cli_prune_min_tokens,
    );

    let opts = RunOptions {
        cwd,
        max_steps,
        prune,
        reasoning_effort: effort,
        timeout_secs,
        trace_jsonl,
    };

    match run_headless(&endpoint, &prompt, &opts, |step| {
        if trace_tokens {
            eprintln!(
                "[small-step] step={} in={} cache={} out={} tools={} pruned={} ms={} cost=${:.5}",
                step.step,
                step.input_tokens,
                step.cache_read_tokens,
                step.output_tokens,
                step.tool_calls,
                step.pruned_tool_outputs,
                step.elapsed_ms,
                step.est_cost_usd
            );
        }
    }) {
        Ok(res) => {
            println!("{}", res.final_text);
            eprintln!("{}", res.trace.summary_line());
        }
        Err(err) => {
            eprintln!("small: {err}");
            std::process::exit(1);
        }
    }
}
