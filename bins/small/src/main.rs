mod tui;

use small_core::agent::{run_headless, RunOptions};
use small_core::config::{ProviderEndpoint, PruneConfig, ReasoningEffort};
use small_core::hijack::ToolMode;

fn parse_tool_mode(s: &str) -> Option<ToolMode> {
    match s.trim().to_ascii_lowercase().as_str() {
        "native" => Some(ToolMode::Native),
        "hijack" => Some(ToolMode::Hijack),
        "block" => Some(ToolMode::Block),
        "passthrough" => Some(ToolMode::Passthrough),
        _ => None,
    }
}

fn config_block_paths() -> Vec<String> {
    let Some(home) = std::env::var("HOME").ok().filter(|h| !h.is_empty()) else {
        return Vec::new();
    };
    let path = format!("{home}/.config/small-cli/config.json");
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return Vec::new();
    };
    json.get("block_paths")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn print_usage() {
    eprintln!(
        "small-cli 0.2.5 - ultra-lean, low-token headless coding subagent CLI\n\n\
         Usage:\n  \
           small-cli                                       Launch live TUI (when run on a TTY)\n  \
           small-cli -m <provider/model> [OPTIONS] <PROMPT...>\n  \
           small-cli tui [--balance-secs <N>] [--trace-jsonl <PATH>]\n  \
           small-cli balance\n  \
           small-cli steer [--steer-file <PATH>] <MESSAGE...>\n\n\
         Options:\n  \
           -m, --model <PROVIDER/MODEL>     Model spec (e.g. deepseek/deepseek-flash, subconscious/subconscious/deepseek-v4.1-flash-1214)\n  \
           --cwd <DIR>                      Workspace directory (default: current directory)\n  \
           --max-steps <N>                  Max agent turns; 0 = unlimited (default: 50; env SMALL_MAX_STEPS)\n  \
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
           --steer-file <PATH>              Mid-turn steering file (default: $SMALL_STEER_FILE or ~/.local/state/small-cli/steer.txt)\n  \
           --tool-mode <MODE>               native | hijack | block | passthrough (default: hijack; env SMALL_TOOL_MODE)\n  \
           --no-hijack                      Force passthrough tool mode (env SMALL_HIJACK=0)\n  \
           --no-inject                      Omit the compact tool-hint prefix (env SMALL_INJECT=0)\n  \
           --allow-dir <DIR>                Allow directory for search tools (repeatable; env SMALL_ALLOW_DIRS colon-separated)\n  \
           --block-path <PATH>              Extra path treated as a broad search target (repeatable; env SMALL_BLOCK_PATHS colon-separated)\n  \
           --agentcode-bin <PATH>           Path to agentcode binary (env SMALL_AGENTCODE_BIN; default: agentcode on PATH)\n  \
           -p, --print                      Headless print mode (default)\n  \
           -h, --help                       Show this help\n  \
           -V, --version                    Show version\n\n\
         Local prune tuning (lowest -> highest precedence):\n  \
           defaults -> ~/.config/small-cli/config.json (prune / providers.<p> / models.<p>/<m>)\n  \
           -> env (SMALL_PRUNE, SMALL_PRUNE_KEEP, SMALL_PRUNE_CHUNK, SMALL_PRUNE_MIN_TOKENS) -> CLI flags"
    );
}

fn default_steer_file() -> String {
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() => format!("{home}/.local/state/small-cli/steer.txt"),
        _ => ".small-cli-steer.txt".to_string(),
    }
}

fn write_steer_file(path: &str, message: &str) -> std::io::Result<()> {
    if let Some(parent) = std::path::Path::new(path).parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    std::fs::write(path, message)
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
    if raw_args[0] == "steer" {
        let mut steer_path: Option<String> = std::env::var("SMALL_STEER_FILE").ok();
        let mut parts: Vec<String> = Vec::new();
        let mut k = 1;
        while k < raw_args.len() {
            match raw_args[k].as_str() {
                "--steer-file" => {
                    k += 1;
                    if let Some(v) = raw_args.get(k) {
                        steer_path = Some(v.clone());
                    }
                    k += 1;
                }
                other => {
                    parts.push(other.to_string());
                    k += 1;
                }
            }
        }
        let path = steer_path.unwrap_or_else(default_steer_file);
        let message = parts.join(" ");
        if message.trim().is_empty() {
            eprintln!("small: error: steer message is required");
            std::process::exit(2);
        }
        if let Err(err) = write_steer_file(&path, &message) {
            eprintln!("small: error: failed to write steer file {path}: {err}");
            std::process::exit(1);
        }
        eprintln!("[steer] wrote to {path}");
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
    let mut max_steps: usize = std::env::var("SMALL_MAX_STEPS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(50);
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
    let mut steer_file: Option<String> = std::env::var("SMALL_STEER_FILE").ok();
    let mut tool_mode: ToolMode = std::env::var("SMALL_TOOL_MODE")
        .ok()
        .and_then(|s| parse_tool_mode(&s))
        .unwrap_or(ToolMode::Hijack);
    if std::env::var("SMALL_HIJACK").ok().as_deref() == Some("0") {
        tool_mode = ToolMode::Passthrough;
    }
    let mut inject_hints = std::env::var("SMALL_INJECT").ok().as_deref() != Some("0");
    let mut allow_dirs: Vec<String> = std::env::var("SMALL_ALLOW_DIRS")
        .map(|s| {
            s.split(':')
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let mut prompt_parts: Vec<String> = Vec::new();
    let mut block_paths: Vec<String> = config_block_paths();
    if let Ok(env_paths) = std::env::var("SMALL_BLOCK_PATHS") {
        for p in env_paths.split(':').map(str::trim).filter(|p| !p.is_empty()) {
            let p = p.to_string();
            if !block_paths.contains(&p) {
                block_paths.push(p);
            }
        }
    }

    let mut i = 0;
    while i < raw_args.len() {
        match raw_args[i].as_str() {
            "-h" | "--help" => {
                print_usage();
                std::process::exit(0);
            }
            "-V" | "--version" => {
                println!("small-cli 0.2.5");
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
            "--steer-file" => {
                i += 1;
                steer_file = raw_args.get(i).cloned();
                i += 1;
            }
            "--tool-mode" => {
                i += 1;
                match raw_args.get(i).and_then(|s| parse_tool_mode(s)) {
                    Some(m) => tool_mode = m,
                    None => {
                        eprintln!(
                            "small: error: --tool-mode expects native | hijack | passthrough"
                        );
                        std::process::exit(2);
                    }
                }
                i += 1;
            }
            "--no-hijack" => {
                tool_mode = ToolMode::Passthrough;
                i += 1;
            }
            "--no-inject" => {
                inject_hints = false;
                i += 1;
            }
            "--allow-dir" => {
                i += 1;
                if let Some(v) = raw_args.get(i) {
                    if !v.trim().is_empty() {
                        allow_dirs.push(v.trim().to_string());
                    }
                }
                i += 1;
            }
            "--agentcode-bin" => {
                i += 1;
                if let Some(v) = raw_args.get(i) {
                    if !v.trim().is_empty() {
                        std::env::set_var("SMALL_AGENTCODE_BIN", v.trim());
                    }
                }
                i += 1;
            }
            "--block-path" => {
                i += 1;
                if let Some(v) = raw_args.get(i) {
                    if !v.trim().is_empty() {
                        block_paths.push(v.trim().to_string());
                    }
                }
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
        steer_file,
        tool_mode,
        inject_hints,
        allow_dirs,
        block_paths,
    };

    match run_headless(&endpoint, &prompt, &opts, |step| {
        if trace_tokens {
            let cache_pct = if step.input_tokens > 0 {
                (step.cache_read_tokens as f64 / step.input_tokens as f64) * 100.0
            } else {
                0.0
            };
            let tps = if step.elapsed_ms > 0 {
                step.output_tokens as f64 / (step.elapsed_ms as f64 / 1000.0)
            } else {
                0.0
            };
            eprintln!(
                "[small-step] step={} in={} cache={} out={} tools={} pruned={} ms={} cost=${:.5} cache%={:.0}% tps={:.1} tool_ms={}",
                step.step,
                step.input_tokens,
                step.cache_read_tokens,
                step.output_tokens,
                step.tool_calls,
                step.pruned_tool_outputs,
                step.elapsed_ms,
                step.est_cost_usd,
                cache_pct,
                tps,
                step.tool_elapsed_ms
            );
        }
    }) {
        Ok(res) => {
            if !res.final_text.is_empty() {
                println!("{}", res.final_text);
            }
            eprintln!("{}", res.trace.summary_line());
            if res.hit_max_steps {
                eprintln!(
                    "small: warning: reached --max-steps ({max_steps}) while model was still emitting tool calls"
                );
                std::process::exit(3);
            }
        }
        Err(err) => {
            eprintln!("small: {err}");
            std::process::exit(1);
        }
    }
}
