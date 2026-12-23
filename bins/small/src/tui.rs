//! House-style live TUI monitor powered by `agy-tui` (same POSIX raw-mode,
//! alternate-screen, and cell-diffing engine as `pathscale/agy-swap-rs`).

use std::sync::mpsc;
use std::time::{Duration, Instant};

use agy_tui::{Attrs, BorderSet, Color, Event, Key, Rect, Style, Surface, Terminal};
use small_core::balance::{fetch_all_balances, ProviderBalances};
use small_core::trace::{default_trace_jsonl_path, load_recent_traces, SessionTrace};

pub fn is_tty() -> bool {
    agy_tui::is_tty(0) && agy_tui::is_tty(1)
}

pub fn print_balance_once() {
    let balances = fetch_all_balances();
    println!("PROVIDER BALANCES");
    match (&balances.deepseek, &balances.deepseek_error) {
        (Some(ds), _) => println!(
            "  DeepSeek      ${} {}  (topped_up={}, granted={})",
            ds.total_balance, ds.currency, ds.topped_up_balance, ds.granted_balance
        ),
        (None, Some(err)) => println!("  DeepSeek      unavailable ({err})"),
        (None, None) => {}
    }
    match (&balances.subconscious, &balances.subconscious_error) {
        (Some(sub), _) => {
            let bal = sub
                .balance_dollars
                .map(|d| format!("${d:.2}"))
                .unwrap_or_else(|| "n/a".to_string());
            println!(
                "  Subconscious  {bal}  (terms={}, overage=${:.2})",
                sub.billing_terms,
                sub.overage_dollars.unwrap_or(0.0)
            );
            for m in &sub.models {
                let short = m.slug.strip_prefix("subconscious/").unwrap_or(&m.slug);
                println!("    - {:<38} today: {}", short, fmt_tokens(m.consumed_today));
            }
        }
        (None, Some(err)) => println!("  Subconscious  unavailable ({err})"),
        (None, None) => {}
    }
}

pub fn run_tui(balance_refresh_secs: u64, trace_path_override: Option<&str>) {
    let trace_path = trace_path_override
        .map(String::from)
        .or_else(default_trace_jsonl_path)
        .unwrap_or_default();

    let mut term = match Terminal::enter(false, false) {
        Ok(t) => t,
        Err(err) => {
            eprintln!("small-cli: failed to enter TUI ({err:?}); falling back to one-shot balance:");
            print_balance_once();
            return;
        }
    };

    let balance_interval = Duration::from_secs(balance_refresh_secs.max(60));
    let mut balances = ProviderBalances::default();
    let mut loading_balances = true;
    let mut last_balance_fetch = Instant::now();
    let mut last_trace_len: Option<u64> = None;
    let mut dirty = true;

    let (tx, rx) = mpsc::channel::<ProviderBalances>();
    spawn_balance_fetch(tx.clone());

    loop {
        while let Ok(fresh) = rx.try_recv() {
            balances = fresh;
            loading_balances = false;
            last_balance_fetch = Instant::now();
            dirty = true;
        }

        if !loading_balances && last_balance_fetch.elapsed() >= balance_interval {
            loading_balances = true;
            dirty = true;
            spawn_balance_fetch(tx.clone());
        }
        let cur_trace_len = if trace_path.is_empty() {
            None
        } else {
            std::fs::metadata(&trace_path).ok().map(|m| m.len())
        };
        if cur_trace_len != last_trace_len {
            last_trace_len = cur_trace_len;
            dirty = true;
        }

        if dirty {
            let traces = if trace_path.is_empty() {
                Vec::new()
            } else {
                load_recent_traces(&trace_path, 16)
            };
            let poll_mins = balance_interval.as_secs() / 60;
            let _ = term.draw(false, |frame| {
                render_dashboard(
                    frame.surface,
                    &balances,
                    loading_balances,
                    &traces,
                    &trace_path,
                    poll_mins,
                );
            });
            dirty = false;
        }

        let wait_ms = if loading_balances { 50 } else { 2000 };
        match term.poll_event(wait_ms) {
            Ok(Event::Key(Key::Char('q' | 'Q'), _))
            | Ok(Event::Key(Key::Esc, _))
            | Ok(Event::Signal(_)) => break,
            Ok(Event::Key(Key::Char('c' | 'C'), mods)) if mods.ctrl => break,
            Ok(Event::Key(Key::Char('r' | 'R'), _)) => {
                if !loading_balances {
                    loading_balances = true;
                    dirty = true;
                    spawn_balance_fetch(tx.clone());
                }
            }
            Ok(Event::Resize(_, _)) => {
                dirty = true;
            }
            Ok(_) | Err(_) => {}
        }
    }
}

fn spawn_balance_fetch(tx: mpsc::Sender<ProviderBalances>) {
    let _ = std::thread::spawn(move || {
        let _ = tx.send(fetch_all_balances());
    });
}

fn render_dashboard(
    surf: &mut Surface,
    balances: &ProviderBalances,
    loading_balances: bool,
    traces: &[SessionTrace],
    trace_path: &str,
    poll_mins: u64,
) {
    let w = surf.width();
    let h = surf.height();
    if w < 20 || h < 10 {
        return;
    }

    let st_title = Style { fg: Color::Ansi(6), bg: Color::Reset, attrs: Attrs::BOLD };
    let st_dim = Style { fg: Color::Reset, bg: Color::Reset, attrs: Attrs::DIM };
    let st_bold = Style { fg: Color::Reset, bg: Color::Reset, attrs: Attrs::BOLD };
    let st_green = Style { fg: Color::Ansi(2), bg: Color::Reset, attrs: Attrs::BOLD };
    let st_yellow = Style::new().fg(Color::Ansi(3));
    let st_red = Style { fg: Color::Ansi(1), bg: Color::Reset, attrs: Attrs::BOLD };
    let st_border = Style::new().fg(Color::Ansi(8));
    let st_normal = Style::new();

    // Header bar
    surf.put_str(1, 0, w.saturating_sub(2), "small-cli monitor", st_title);
    let hint = format!("[r] refresh balances  [q] quit  (auto-poll every {poll_mins}m)");
    let hint_x = w.saturating_sub(hint.len() as u16 + 1).max(20);
    surf.put_str(hint_x, 0, w.saturating_sub(hint_x + 1), &hint, st_dim);

    // Balances box
    let sub_rows = balances
        .subconscious
        .as_ref()
        .map(|s| s.models.len() as u16)
        .unwrap_or(0);
    let bal_h = (4 + sub_rows).min(h.saturating_sub(5));
    let bal_rect = Rect::new(0, 1, w, bal_h);
    surf.draw_box(bal_rect, BorderSet::ROUNDED, st_border, None);
    let bal_title = if loading_balances {
        " Provider Balances (refreshing...) "
    } else {
        " Provider Balances "
    };
    surf.put_str(2, 1, w.saturating_sub(4), bal_title, st_bold);

    let inner_w = w.saturating_sub(4);
    let mut y = 2u16;
    if y < bal_rect.bottom().saturating_sub(1) {
        match (&balances.deepseek, &balances.deepseek_error) {
            (Some(ds), _) => {
                surf.put_str(2, y, 14, "DeepSeek", st_bold);
                let val = format!("${} {}", ds.total_balance, ds.currency);
                let col = if ds.is_available { st_green } else { st_red };
                surf.put_str(16, y, 18, &val, col);
                let meta = format!("(topped_up={}, granted={})", ds.topped_up_balance, ds.granted_balance);
                surf.put_str(35, y, w.saturating_sub(37), &meta, st_dim);
            }
            (None, Some(err)) => {
                surf.put_str(2, y, 14, "DeepSeek", st_bold);
                surf.put_str(16, y, inner_w.saturating_sub(14), &format!("unavailable ({err})"), st_yellow);
            }
            (None, None) => {
                surf.put_str(2, y, 14, "DeepSeek", st_bold);
                surf.put_str(16, y, 18, "loading...", st_dim);
            }
        }
        y += 1;
    }

    if y < bal_rect.bottom().saturating_sub(1) {
        match (&balances.subconscious, &balances.subconscious_error) {
            (Some(sub), _) => {
                surf.put_str(2, y, 14, "Subconscious", st_bold);
                let bal = sub
                    .balance_dollars
                    .map(|d| format!("${d:.2}"))
                    .unwrap_or_else(|| "n/a".to_string());
                surf.put_str(16, y, 18, &bal, st_green);
                let meta = format!(
                    "(terms={}, overage=${:.2})",
                    sub.billing_terms,
                    sub.overage_dollars.unwrap_or(0.0)
                );
                surf.put_str(35, y, w.saturating_sub(37), &meta, st_dim);
                y += 1;
                for m in &sub.models {
                    if y >= bal_rect.bottom().saturating_sub(1) {
                        break;
                    }
                    let short = m.slug.strip_prefix("subconscious/").unwrap_or(&m.slug);
                    let line = format!("  {:<38} today: {}", short, fmt_tokens(m.consumed_today));
                    surf.put_str(2, y, inner_w, &line, st_dim);
                    y += 1;
                }
            }
            (None, Some(err)) => {
                surf.put_str(2, y, 14, "Subconscious", st_bold);
                surf.put_str(16, y, inner_w.saturating_sub(14), &format!("unavailable ({err})"), st_yellow);
            }
            (None, None) => {
                surf.put_str(2, y, 14, "Subconscious", st_bold);
                surf.put_str(16, y, 18, "loading...", st_dim);
            }
        }
    }

    // Recent runs box
    let runs_y = bal_rect.bottom();
    let runs_h = h.saturating_sub(runs_y);
    if runs_h < 4 {
        return;
    }
    let runs_rect = Rect::new(0, runs_y, w, runs_h);
    surf.draw_box(runs_rect, BorderSet::ROUNDED, st_border, None);

    let mut sum_in = 0u64;
    let mut sum_cache = 0u64;
    let mut sum_out = 0u64;
    let mut sum_cost = 0.0f64;
    let mut sum_calls = 0usize;
    let mut sum_ms = 0u64;
    for t in traces {
        sum_in += t.total_input_tokens;
        sum_cache += t.total_cache_read_tokens;
        sum_out += t.total_output_tokens;
        sum_cost += t.total_cost_usd;
        sum_calls += t.total_tool_calls;
        sum_ms += t.total_elapsed_ms;
    }
    let cache_pct = if sum_in > 0 {
        (sum_cache as f64 / sum_in as f64) * 100.0
    } else {
        0.0
    };
    let avg_tps = if sum_ms > 0 {
        sum_out as f64 / (sum_ms as f64 / 1000.0)
    } else {
        0.0
    };
    let runs_title = format!(
        " Recent Runs ({})  in={} cache={:.0}% out={} tools={} cost=${:.4} avg_tps={:.1} ",
        traces.len(),
        fmt_tokens(sum_in),
        cache_pct,
        fmt_tokens(sum_out),
        sum_calls,
        sum_cost,
        avg_tps
    );
    surf.put_str(2, runs_y, w.saturating_sub(4), &runs_title, st_bold);

    let mut ry = runs_y + 1;
    if traces.is_empty() {
        surf.put_str(
            2,
            ry,
            inner_w,
            &format!("No runs logged yet at {trace_path}"),
            st_dim,
        );
        return;
    }

    let header = format!(
        "{:<28} {:>5} {:>5} {:>8} {:>6} {:>7} {:>8} {:>7} {:>8}",
        "MODEL", "STEPS", "TOOLS", "INPUT", "CACHE", "OUTPUT", "COST", "TIME", "TPS"
    );
    surf.put_str(2, ry, inner_w, &header, st_dim);
    ry += 1;

    for t in traces {
        if ry >= runs_rect.bottom().saturating_sub(1) {
            break;
        }
        let model = format!("{}/{}", t.provider, t.model);
        let short_model = if model.len() > 28 {
            &model[..28]
        } else {
            &model
        };
        let pct = if t.total_input_tokens > 0 {
            let denom = if t.total_cache_read_tokens > t.total_input_tokens {
                t.total_input_tokens + t.total_cache_read_tokens
            } else {
                t.total_input_tokens
            };
            (t.total_cache_read_tokens as f64 / denom as f64) * 100.0
        } else {
            0.0
        };
        let row = format!(
            "{:<28} {:>5} {:>5} {:>8} {:>5.0}% {:>7} {:>8} {:>6.1}s {:>8}",
            short_model,
            t.steps.len(),
            t.total_tool_calls,
            fmt_tokens(t.total_input_tokens),
            pct,
            fmt_tokens(t.total_output_tokens),
            format!("${:.4}", t.total_cost_usd),
            t.total_elapsed_ms as f64 / 1000.0,
            format!("{:.0}t/s", t.output_tps()),
        );
        surf.put_str(2, ry, inner_w, &row, st_normal);
        ry += 1;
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
