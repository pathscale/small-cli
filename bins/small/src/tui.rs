//! Minimal, zero-dependency ANSI TUI monitor for `small-cli` balances,
//! live token usage, KV cache hit rates, and recent subagent runs.

use std::io::{self, Write};
use std::time::{Duration, Instant};

use small_core::balance::{fetch_all_balances, ProviderBalances};
use small_core::trace::{default_trace_jsonl_path, load_recent_traces, SessionTrace};

const ESC_CLEAR: &str = "\x1b[2J\x1b[H";
const ESC_HIDE_CURSOR: &str = "\x1b[?25l";
const ESC_SHOW_CURSOR: &str = "\x1b[?25h";
const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const CYAN: &str = "\x1b[36m";
const GREEN: &str = "\x1b[32m";
const YELLOW: &str = "\x1b[33m";
const RED: &str = "\x1b[31m";
const RESET: &str = "\x1b[0m";

pub fn is_tty() -> bool {
    unsafe { eko::libc::isatty(0) != 0 && eko::libc::isatty(1) != 0 }
}

pub fn print_balance_once() {
    let balances = fetch_all_balances();
    let mut out = String::new();
    render_balances(&mut out, &balances);
    print!("{out}");
}

pub fn run_tui(balance_refresh_secs: u64, trace_path_override: Option<&str>) {
    let trace_path = trace_path_override
        .map(String::from)
        .or_else(default_trace_jsonl_path)
        .unwrap_or_default();

    let raw_guard = RawModeGuard::enter();
    let mut balances = fetch_all_balances();
    let mut last_balance_fetch = Instant::now();
    let balance_interval = Duration::from_secs(balance_refresh_secs.max(10));
    let ui_interval = Duration::from_secs(2);

    let mut stdout = io::stdout();
    let _ = write!(stdout, "{ESC_HIDE_CURSOR}");
    let _ = stdout.flush();

    loop {
        if last_balance_fetch.elapsed() >= balance_interval {
            balances = fetch_all_balances();
            last_balance_fetch = Instant::now();
        }
        let traces = if trace_path.is_empty() {
            Vec::new()
        } else {
            load_recent_traces(&trace_path, 12)
        };

        let rem = balance_interval
            .saturating_sub(last_balance_fetch.elapsed())
            .as_secs();
        let mut frame = String::with_capacity(2048);
        frame.push_str(ESC_CLEAR);
        frame.push_str(&format!(
            "{BOLD}{CYAN}small-cli monitor{RESET}  {DIM}[r] refresh balances  [q] quit  (next balance poll {}m{:02}s){RESET}\n",
            rem / 60,
            rem % 60
        ));
        frame.push_str(&format!(
            "{DIM}────────────────────────────────────────────────────────────────────────────────{RESET}\n"
        ));
        render_balances(&mut frame, &balances);
        frame.push_str(&format!(
            "{DIM}────────────────────────────────────────────────────────────────────────────────{RESET}\n"
        ));
        render_traces(&mut frame, &traces, &trace_path);

        let _ = write!(stdout, "{frame}");
        let _ = stdout.flush();

        if let Some(ch) = read_key_with_timeout(ui_interval) {
            match ch {
                b'q' | b'Q' | 3 | 27 => break,
                b'r' | b'R' => {
                    balances = fetch_all_balances();
                    last_balance_fetch = Instant::now();
                }
                _ => {}
            }
        }
    }

    let _ = write!(stdout, "{ESC_SHOW_CURSOR}{RESET}\n");
    let _ = stdout.flush();
    drop(raw_guard);
}

fn render_balances(out: &mut String, balances: &ProviderBalances) {
    out.push_str(&format!("{BOLD}PROVIDER BALANCES{RESET}\n"));
    match (&balances.deepseek, &balances.deepseek_error) {
        (Some(ds), _) => {
            let color = if ds.is_available { GREEN } else { RED };
            out.push_str(&format!(
                "  {BOLD}DeepSeek{RESET}      {color}${} {}{RESET}  {DIM}(topped_up={}, granted={}){RESET}\n",
                ds.total_balance, ds.currency, ds.topped_up_balance, ds.granted_balance
            ));
        }
        (None, Some(err)) => {
            out.push_str(&format!(
                "  {BOLD}DeepSeek{RESET}      {YELLOW}unavailable{RESET} {DIM}({err}){RESET}\n"
            ));
        }
        (None, None) => {}
    }

    match (&balances.subconscious, &balances.subconscious_error) {
        (Some(sub), _) => {
            let bal = sub
                .balance_dollars
                .map(|d| format!("${d:.2}"))
                .unwrap_or_else(|| "n/a".to_string());
            out.push_str(&format!(
                "  {BOLD}Subconscious{RESET}  {GREEN}{bal}{RESET}  {DIM}(terms={}, overage=${:.2}){RESET}\n",
                sub.billing_terms,
                sub.overage_dollars.unwrap_or(0.0)
            ));
            for m in &sub.models {
                let short = m.slug.strip_prefix("subconscious/").unwrap_or(&m.slug);
                out.push_str(&format!(
                    "    {DIM}• {:<38} today: {}{RESET}\n",
                    short,
                    fmt_tokens(m.consumed_today)
                ));
            }
        }
        (None, Some(err)) => {
            out.push_str(&format!(
                "  {BOLD}Subconscious{RESET}  {YELLOW}unavailable{RESET} {DIM}({err}){RESET}\n"
            ));
        }
        (None, None) => {}
    }
}

fn render_traces(out: &mut String, traces: &[SessionTrace], path: &str) {
    let mut sum_in = 0u64;
    let mut sum_cache = 0u64;
    let mut sum_out = 0u64;
    let mut sum_cost = 0.0f64;
    let mut sum_calls = 0usize;
    for t in traces {
        sum_in += t.total_input_tokens;
        sum_cache += t.total_cache_read_tokens;
        sum_out += t.total_output_tokens;
        sum_cost += t.total_cost_usd;
        sum_calls += t.total_tool_calls;
    }
    let cache_pct = if sum_in > 0 {
        (sum_cache as f64 / sum_in as f64) * 100.0
    } else {
        0.0
    };

    out.push_str(&format!(
        "{BOLD}RECENT SMALL-CLI RUNS{RESET}  {DIM}(last {} runs: in={} cache={:.0}% out={} tools={} cost=${:.4}){RESET}\n",
        traces.len(),
        fmt_tokens(sum_in),
        cache_pct,
        fmt_tokens(sum_out),
        sum_calls,
        sum_cost
    ));

    if traces.is_empty() {
        out.push_str(&format!("  {DIM}No runs logged yet at {path}{RESET}\n"));
        return;
    }

    out.push_str(&format!(
        "  {DIM}{:<28} {:>5} {:>5} {:>8} {:>6} {:>7} {:>8} {:>7}{RESET}\n",
        "MODEL", "STEPS", "TOOLS", "INPUT", "CACHE", "OUTPUT", "COST", "TIME"
    ));
    for t in traces {
        let model = format!("{}/{}", t.provider, t.model);
        let short_model = if model.len() > 28 {
            &model[..28]
        } else {
            &model
        };
        let pct = if t.total_input_tokens > 0 {
            (t.total_cache_read_tokens as f64 / t.total_input_tokens as f64) * 100.0
        } else {
            0.0
        };
        out.push_str(&format!(
            "  {:<28} {:>5} {:>5} {:>8} {:>5.0}% {:>7} {:>8} {:>6.1}s\n",
            short_model,
            t.steps.len(),
            t.total_tool_calls,
            fmt_tokens(t.total_input_tokens),
            pct,
            fmt_tokens(t.total_output_tokens),
            format!("${:.4}", t.total_cost_usd),
            t.total_elapsed_ms as f64 / 1000.0,
        ));
    }
}

fn fmt_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.2}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}K", n as f64 / 1_000.0)
    } else {
        format!("{n}")
    }
}

struct RawModeGuard {
    saved_stty: Option<String>,
}

impl RawModeGuard {
    fn enter() -> Self {
        let saved = eko::command::Command::new("/bin/sh")
            .args(["-c", "stty -g </dev/tty"])
            .output()
            .filter(|o| o.code == 0)
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty());
        if saved.is_some() {
            let _ = eko::command::Command::new("/bin/sh")
                .args(["-c", "stty -icanon -echo min 0 time 0 </dev/tty"])
                .output();
        }
        Self { saved_stty: saved }
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        if let Some(ref saved) = self.saved_stty {
            let cmd = format!("stty '{}' </dev/tty", saved.replace('\'', ""));
            let _ = eko::command::Command::new("/bin/sh")
                .args(["-c", &cmd])
                .output();
        }
    }
}

fn read_key_with_timeout(timeout: Duration) -> Option<u8> {
    let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
    let mut pfd = eko::libc::pollfd {
        fd: 0,
        events: eko::libc::POLLIN,
        revents: 0,
    };
    let rc = unsafe { eko::libc::poll(&mut pfd, 1, ms) };
    if rc > 0 && (pfd.revents & eko::libc::POLLIN) != 0 {
        let mut buf = [0u8; 1];
        let n = unsafe { eko::libc::read(0, buf.as_mut_ptr().cast(), 1) };
        if n == 1 {
            return Some(buf[0]);
        }
    }
    None
}
