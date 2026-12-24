//! House-style live TUI monitor powered by `agy-tui` (same POSIX raw-mode,
//! alternate-screen, and cell-diffing engine as `pathscale/agy-swap-rs`).

use std::sync::mpsc;
use std::time::{Duration, Instant};

use agy_tui::{Attrs, BorderSet, Color, Event, Key, Rect, Style, Surface, Terminal};
use small_cli::balance::{fetch_all_balances, ProviderBalances};
use small_cli::trace::{
    default_tool_log_path, default_trace_jsonl_path, load_recent_tool_calls, load_recent_traces,
    SessionTrace, ToolCallLog,
};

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
    let tool_log_path = default_tool_log_path().unwrap_or_default();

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
    let mut last_tool_len: Option<u64> = None;
    let mut selected_run: usize = 0;
    let mut selected_tool: usize = 0;
    let mut pinned_tool_sig: Option<(String, String, u64, String)> = None;
    let mut focus_right: bool = false;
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
        let cur_tool_len = if tool_log_path.is_empty() {
            None
        } else {
            std::fs::metadata(&tool_log_path).ok().map(|m| m.len())
        };
        if cur_tool_len != last_tool_len {
            last_tool_len = cur_tool_len;
            dirty = true;
        }

        let traces = if trace_path.is_empty() {
            Vec::new()
        } else {
            load_recent_traces(&trace_path, 64)
        };
        let tool_calls = if tool_log_path.is_empty() {
            Vec::new()
        } else {
            load_recent_tool_calls(&tool_log_path, 200)
        };
        if selected_tool > 0 {
            if let Some(ref sig) = pinned_tool_sig {
                if let Some(pos) = tool_calls
                    .iter()
                    .enumerate()
                    .skip(selected_tool)
                    .find(|(_, c)| {
                        c.tool == sig.0
                            && c.route == sig.1
                            && c.ms == sig.2
                            && c.summary == sig.3
                    })
                    .map(|(i, _)| i)
                {
                    selected_tool = pos;
                }
            }
        }
        if traces.is_empty() {
            selected_run = 0;
        } else if selected_run >= traces.len() {
            selected_run = traces.len() - 1;
        }
        if tool_calls.is_empty() {
            selected_tool = 0;
            pinned_tool_sig = None;
        } else {
            if selected_tool >= tool_calls.len() {
                selected_tool = tool_calls.len() - 1;
            }
            if selected_tool > 0 {
                let c = &tool_calls[selected_tool];
                pinned_tool_sig = Some((c.tool.clone(), c.route.clone(), c.ms, c.summary.clone()));
            } else {
                pinned_tool_sig = None;
            }
        }

        if dirty {
            let poll_mins = balance_interval.as_secs() / 60;
            let _ = term.draw(false, |frame| {
                render_dashboard(
                    frame.surface,
                    &balances,
                    loading_balances,
                    &traces,
                    &tool_calls,
                    &trace_path,
                    poll_mins,
                    selected_run,
                    selected_tool,
                    focus_right,
                );
            });
            dirty = false;
        }

        let wait_ms = if loading_balances { 50 } else { 1000 };
        match term.poll_event(wait_ms) {
            Ok(Event::Key(Key::Char('q' | 'Q'), _))
            | Ok(Event::Key(Key::Esc, _))
            | Ok(Event::Signal(_)) => break,
            Ok(Event::Key(Key::Char('c' | 'C'), mods)) if mods.ctrl => break,
            Ok(Event::Key(Key::Tab, _)) => {
                focus_right = !focus_right;
                dirty = true;
            }
            Ok(Event::Key(Key::Char('j') | Key::Down, _)) => {
                if focus_right {
                    if !tool_calls.is_empty() && selected_tool + 1 < tool_calls.len() {
                        selected_tool += 1;
                        let c = &tool_calls[selected_tool];
                        pinned_tool_sig = Some((c.tool.clone(), c.route.clone(), c.ms, c.summary.clone()));
                        dirty = true;
                    }
                } else if !traces.is_empty() && selected_run + 1 < traces.len() {
                    selected_run += 1;
                    dirty = true;
                }
            }
            Ok(Event::Key(Key::Char('k') | Key::Up, _)) => {
                if focus_right {
                    if selected_tool > 0 {
                        selected_tool -= 1;
                        pinned_tool_sig = if selected_tool > 0 {
                            let c = &tool_calls[selected_tool];
                            Some((c.tool.clone(), c.route.clone(), c.ms, c.summary.clone()))
                        } else {
                            None
                        };
                        dirty = true;
                    }
                } else if selected_run > 0 {
                    selected_run -= 1;
                    dirty = true;
                }
            }
            Ok(Event::Key(Key::Char('r' | 'R'), _)) => {
                if !loading_balances {
                    loading_balances = true;
                    spawn_balance_fetch(tx.clone());
                }
                dirty = true;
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

#[allow(clippy::too_many_arguments)]
fn render_dashboard(
    s: &mut Surface,
    balances: &ProviderBalances,
    loading_balances: bool,
    traces: &[SessionTrace],
    tool_calls: &[ToolCallLog],
    trace_path: &str,
    poll_mins: u64,
    selected_run: usize,
    selected_tool: usize,
    focus_right: bool,
) {
    let w = s.width();
    let h = s.height();
    if w < 60 || h < 14 {
        return;
    }

    let bg_main = Color::Rgb(13, 17, 23);
    let bg_bar = Color::Rgb(24, 29, 38);
    let bg_sel = Color::Rgb(34, 42, 54);
    let bg_key = Color::Rgb(45, 54, 68);
    let fg_amber = Color::Rgb(240, 154, 55);
    let fg_green = Color::Rgb(63, 185, 80);
    let fg_cyan = Color::Rgb(56, 189, 248);
    let fg_red = Color::Rgb(248, 81, 73);
    let fg_dim = Color::Rgb(125, 133, 144);
    let fg_border = Color::Rgb(56, 64, 78);
    let fg_text = Color::Rgb(230, 237, 243);

    let st_bg = Style { fg: fg_text, bg: bg_main, attrs: Attrs::NONE };
    let st_bar = Style { fg: fg_dim, bg: bg_bar, attrs: Attrs::NONE };
    let st_brand = Style { fg: fg_amber, bg: bg_bar, attrs: Attrs::BOLD };
    let st_auto = Style { fg: fg_green, bg: bg_bar, attrs: Attrs::BOLD };
    let st_dim = Style { fg: fg_dim, bg: bg_main, attrs: Attrs::NONE };
    let st_border = Style { fg: fg_border, bg: bg_main, attrs: Attrs::NONE };
    let st_sec = Style { fg: fg_amber, bg: bg_main, attrs: Attrs::BOLD };
    let st_hdr = Style { fg: fg_dim, bg: bg_main, attrs: Attrs::BOLD };
    let st_bold = Style { fg: fg_text, bg: bg_main, attrs: Attrs::BOLD };
    let st_green = Style { fg: fg_green, bg: bg_main, attrs: Attrs::BOLD };
    let st_amber = Style { fg: fg_amber, bg: bg_main, attrs: Attrs::NONE };
    let st_red = Style { fg: fg_red, bg: bg_main, attrs: Attrs::BOLD };
    let st_key = Style { fg: fg_text, bg: bg_key, attrs: Attrs::BOLD };
    let st_key_lbl = Style { fg: fg_dim, bg: bg_bar, attrs: Attrs::NONE };

    let blank = " ".repeat(w as usize);
    for y in 0..h {
        let st = if y == 0 || y + 1 == h { st_bar } else { st_bg };
        s.put_str(0, y, w, &blank, st);
    }

    // Row 0: Top bar
    s.put_str(1, 0, 18, "SMALL-CLI MONITOR", st_brand);
    s.put_str(20, 0, 5, "Dash", st_brand);
    let meta = format!("balances={poll_mins}m  runs={}  tools={}", traces.len(), tool_calls.len());
    s.put_str(26, 0, w.saturating_sub(35), &meta, st_bar);
    s.put_str(w.saturating_sub(7), 0, 7, "[AUTO]", st_auto);

    // Balances box
    let sub_rows = balances
        .subconscious
        .as_ref()
        .map(|sub| sub.models.len() as u16)
        .unwrap_or(0);
    let bal_h = (4 + sub_rows).min(h.saturating_sub(8));
    let bal_rect = Rect::new(0, 1, w, bal_h);
    s.draw_box(bal_rect, BorderSet::ROUNDED, st_border, Some(st_bg));
    let bal_title = if loading_balances {
        " PROVIDER BALANCES (refreshing...) "
    } else {
        " PROVIDER BALANCES "
    };
    s.put_str(2, 1, w.saturating_sub(4), bal_title, st_sec);

    let inner_w = w.saturating_sub(4);
    let mut y = 2u16;
    if y < bal_rect.bottom().saturating_sub(1) {
        match (&balances.deepseek, &balances.deepseek_error) {
            (Some(ds), _) => {
                s.put_str(2, y, 14, "DeepSeek", st_bold);
                let val = format!("${} {}", ds.total_balance, ds.currency);
                let col = if ds.is_available { st_green } else { st_red };
                s.put_str(16, y, 18, &val, col);
                let meta = format!("(topped_up={}, granted={})", ds.topped_up_balance, ds.granted_balance);
                s.put_str(35, y, w.saturating_sub(37), &meta, st_dim);
            }
            (None, Some(err)) => {
                s.put_str(2, y, 14, "DeepSeek", st_bold);
                s.put_str(16, y, inner_w.saturating_sub(14), &format!("unavailable ({err})"), st_amber);
            }
            (None, None) => {
                s.put_str(2, y, 14, "DeepSeek", st_bold);
                s.put_str(16, y, 18, "loading...", st_dim);
            }
        }
        y += 1;
    }

    if y < bal_rect.bottom().saturating_sub(1) {
        match (&balances.subconscious, &balances.subconscious_error) {
            (Some(sub), _) => {
                s.put_str(2, y, 14, "Subconscious", st_bold);
                let bal = sub
                    .balance_dollars
                    .map(|d| format!("${d:.2}"))
                    .unwrap_or_else(|| "n/a".to_string());
                s.put_str(16, y, 18, &bal, st_green);
                let meta = format!(
                    "(terms={}, overage=${:.2})",
                    sub.billing_terms,
                    sub.overage_dollars.unwrap_or(0.0)
                );
                s.put_str(35, y, w.saturating_sub(37), &meta, st_dim);
                y += 1;
                for m in &sub.models {
                    if y >= bal_rect.bottom().saturating_sub(1) {
                        break;
                    }
                    let short = m.slug.strip_prefix("subconscious/").unwrap_or(&m.slug);
                    let line = format!("  {:<38} today: {}", short, fmt_tokens(m.consumed_today));
                    s.put_str(2, y, inner_w, &line, st_dim);
                    y += 1;
                }
            }
            (None, Some(err)) => {
                s.put_str(2, y, 14, "Subconscious", st_bold);
                s.put_str(16, y, inner_w.saturating_sub(14), &format!("unavailable ({err})"), st_amber);
            }
            (None, None) => {
                s.put_str(2, y, 14, "Subconscious", st_bold);
                s.put_str(16, y, 18, "loading...", st_dim);
            }
        }
    }

    // 2-column split: Left = RECENT RUNS, Right = RECENT TOOL CALLS
    let split_y = bal_rect.bottom();
    let split_h = h.saturating_sub(split_y + 1);
    if split_h < 4 {
        return;
    }
    let left_w = (w * 48) / 100;
    let right_x = left_w + 1;
    let right_w = w.saturating_sub(right_x);
    let l_bdr = if !focus_right { st_sec } else { st_border };
    let r_bdr = if focus_right { st_sec } else { st_border };

    // Left box: RECENT RUNS
    s.draw_box(Rect::new(0, split_y, left_w, split_h), BorderSet::ROUNDED, l_bdr, Some(st_bg));
    let mut sum_in = 0u64;
    let mut sum_cache = 0u64;
    let mut sum_out = 0u64;
    let mut sum_cost = 0.0f64;
    let mut sum_ms = 0u64;
    for t in traces {
        sum_in += t.total_input_tokens;
        sum_cache += t.total_cache_read_tokens;
        sum_out += t.total_output_tokens;
        sum_cost += t.total_cost_usd;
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
        " RECENT RUNS ({})  cache={:.0}% cost=${:.3} avg={:.0}t/s ",
        traces.len(),
        cache_pct,
        sum_cost,
        avg_tps
    );
    s.put_str(2, split_y, left_w.saturating_sub(4), &runs_title, st_sec);
    s.put_str(
        2,
        split_y + 1,
        left_w.saturating_sub(3),
        "MODEL                STEPS TOOLS  CACHE    COST    TPS",
        st_hdr,
    );

    let mut ly = split_y + 2;
    let l_max_y = split_y + split_h.saturating_sub(1);
    let l_vis = l_max_y.saturating_sub(ly) as usize;
    let l_scroll = if selected_run >= l_vis && l_vis > 0 {
        selected_run + 1 - l_vis
    } else {
        0
    };
    if traces.is_empty() && ly < l_max_y {
        s.put_str(2, ly, left_w.saturating_sub(4), &format!("(no runs yet at {trace_path})"), st_dim);
    } else {
        for (ri, t) in traces.iter().enumerate().skip(l_scroll) {
            if ly >= l_max_y {
                break;
            }
            let is_sel = !focus_right && ri == selected_run;
            let rbg = if is_sel { bg_sel } else { bg_main };
            if is_sel {
                let fill = " ".repeat(left_w.saturating_sub(2) as usize);
                s.put_str(1, ly, left_w.saturating_sub(2), &fill, Style { fg: fg_text, bg: rbg, attrs: Attrs::NONE });
            }
            let cur = if is_sel { ">" } else { " " };
            let short_m = t.model.strip_prefix("subconscious/").unwrap_or(&t.model);
            let short_m: String = short_m.chars().take(20).collect();
            let pct = t.cache_hit_pct();
            let row = format!(
                "{:<20} {:>5} {:>5} {:>5.0}% {:>7} {:>6}",
                short_m,
                t.steps.len(),
                t.total_tool_calls,
                pct,
                format!("${:.3}", t.total_cost_usd),
                format!("{:.0}t/s", t.output_tps()),
            );
            s.put_str(1, ly, 1, cur, Style { fg: fg_amber, bg: rbg, attrs: Attrs::BOLD });
            s.put_str(2, ly, left_w.saturating_sub(3), &row, Style { fg: fg_text, bg: rbg, attrs: if is_sel { Attrs::BOLD } else { Attrs::NONE } });
            ly += 1;
        }
    }

    // Right box: RECENT TOOL CALLS
    s.draw_box(Rect::new(right_x, split_y, right_w, split_h), BorderSet::ROUNDED, r_bdr, Some(st_bg));
    let total_tc = tool_calls.len();
    let ac_cnt = tool_calls.iter().filter(|c| c.route == "ac" || c.route == "hijack-ac").count();
    let bash_cnt = tool_calls.iter().filter(|c| c.route == "bash").count();
    let blk_cnt = tool_calls.iter().filter(|c| c.route == "block").count();
    let ac_pct = if total_tc > 0 { (ac_cnt * 100) / total_tc } else { 0 };
    let bash_pct = if total_tc > 0 { (bash_cnt * 100) / total_tc } else { 0 };
    let tc_title = format!(
        " RECENT TOOL CALLS ({total_tc})  ac={ac_pct}% bash={bash_pct}% blk={blk_cnt} "
    );
    s.put_str(right_x + 2, split_y, right_w.saturating_sub(4), &tc_title, st_sec);
    s.put_str(
        right_x + 2,
        split_y + 1,
        right_w.saturating_sub(3),
        "    MS  ROUTE       DETAIL",
        st_hdr,
    );

    let mut ry = split_y + 2;
    let r_max_y = split_y + split_h.saturating_sub(1);
    let r_vis = r_max_y.saturating_sub(ry) as usize;
    let r_scroll = if selected_tool >= r_vis && r_vis > 0 {
        selected_tool + 1 - r_vis
    } else {
        0
    };
    if tool_calls.is_empty() && ry < r_max_y {
        s.put_str(right_x + 2, ry, right_w.saturating_sub(4), "(no tool calls logged yet)", st_dim);
    } else {
        for (ti, tc) in tool_calls.iter().enumerate().skip(r_scroll) {
            if ry >= r_max_y {
                break;
            }
            let is_sel = focus_right && ti == selected_tool;
            let rbg = if is_sel { bg_sel } else { bg_main };
            if is_sel {
                let fill = " ".repeat(right_w.saturating_sub(2) as usize);
                s.put_str(right_x + 1, ry, right_w.saturating_sub(2), &fill, Style { fg: fg_text, bg: rbg, attrs: Attrs::NONE });
            }
            let cur = if is_sel { ">" } else { " " };
            let route_fg = match tc.route.as_str() {
                "ac" | "hijack-ac" => fg_green,
                "read" | "hijack-read" | "patch" => fg_cyan,
                "bash" => fg_amber,
                "block" => fg_red,
                _ => fg_dim,
            };
            let ms_fg = if tc.ms < 50 { fg_green } else if tc.ms < 500 { fg_cyan } else { fg_amber };
            s.put_str(right_x + 1, ry, 1, cur, Style { fg: fg_amber, bg: rbg, attrs: Attrs::BOLD });
            s.put_str(right_x + 2, ry, 8, &format!("{:>5}ms", tc.ms), Style { fg: ms_fg, bg: rbg, attrs: Attrs::BOLD });
            s.put_str(right_x + 10, ry, 12, &format!("{:<11}", tc.route), Style { fg: route_fg, bg: rbg, attrs: Attrs::BOLD });
            s.put_str(right_x + 22, ry, right_w.saturating_sub(23), &tc.summary, Style { fg: fg_text, bg: rbg, attrs: if is_sel { Attrs::BOLD } else { Attrs::NONE } });
            ry += 1;
        }
    }

    // Bottom keycap bar
    let fy = h - 1;
    let mut x = 1u16;
    for (k, lbl) in [
        (" j/k/↑↓ ", " Select  "),
        (" Tab ", " Next  "),
        (" r ", " Refresh  "),
        (" q ", " Quit "),
    ] {
        let kw = k.chars().count() as u16;
        let lw = lbl.chars().count() as u16;
        if x + kw < w {
            s.put_str(x, fy, kw, k, st_key);
            x += kw;
        }
        if x + lw < w {
            s.put_str(x, fy, lw, lbl, st_key_lbl);
            x += lw;
        }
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
