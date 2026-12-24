//! Lean 4-tool surface (`read`, `bash`, `apply_patch`, `grep`) with compact
//! schemas (~450 tokens total) and hard output caps to prevent context blowups.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use serde_json::{json, Value};

use crate::hijack::{check_path_scope, decode_bash, is_broad_target, HijackDecision, ToolMode};
use crate::patch::{apply_patch, resolve_path};

pub const MAX_TOOL_OUTPUT_BYTES: usize = 8_000;
pub const MAX_STEP_TOOL_OUTPUT_BYTES: usize = 16_000;

/// Truncate `raw` to `max_bytes` and tee the full output to
/// `$HOME/.local/state/small-cli/tool-out/s{step}-c{call_idx}.txt`.
/// Returns `(kept, raw_len, teed_path)`.
pub fn cap_and_tee_output(
    raw: String,
    max_bytes: usize,
    step: usize,
    call_idx: usize,
) -> (String, usize, Option<String>) {
    let raw_len = raw.len();
    if raw_len <= max_bytes {
        return (raw, raw_len, None);
    }
    let mut head = max_bytes;
    while head > 0 && !raw.is_char_boundary(head) {
        head -= 1;
    }
    let dropped = raw_len - head;
    if let Some(home) = eko::env::var("HOME") {
        let dir = format!("{home}/.local/state/small-cli/tool-out");
        let path = format!("{dir}/s{step}-c{call_idx}.txt");
        if eko::file::create_dir_all(&dir).is_ok()
            && eko::file::write(&path, raw.as_bytes()).is_ok()
        {
            let kept = format!(
                "{}\n... [truncated {dropped} bytes; full output: {path}]",
                &raw[..head]
            );
            return (kept, raw_len, Some(path));
        }
    }
    let kept = format!("{}\n... [truncated {dropped} bytes]", &raw[..head]);
    (kept, raw_len, None)
}

pub fn openai_tool_schemas() -> Value {
    json!([
        {
            "type": "function",
            "function": {
                "name": "read",
                "description": "Read lines from a file (1-indexed inclusive range).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "start_line": { "type": "integer" },
                        "end_line": { "type": "integer" }
                    },
                    "required": ["path"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "bash",
                "description": "Run a shell command in the workspace. Batch related inspection commands into one call and filter build output to errors.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "command": { "type": "string" }
                    },
                    "required": ["command"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "apply_patch",
                "description": "Apply a *** Begin Patch / *** Update File / *** Add File / *** Delete File / *** End Patch diff.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "patch": { "type": "string" }
                    },
                    "required": ["patch"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "grep",
                "description": "Search for a regex pattern in a scoped path using rg.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "pattern": { "type": "string" },
                        "path": { "type": "string" }
                    },
                    "required": ["pattern", "path"]
                }
            }
        }
    ])
}

pub fn anthropic_tool_schemas() -> Value {
    json!([
        {
            "name": "read",
            "description": "Read lines from a file (1-indexed inclusive range).",
            "input_schema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "start_line": { "type": "integer" },
                    "end_line": { "type": "integer" }
                },
                "required": ["path"]
            }
        },
        {
            "name": "bash",
            "description": "Run a shell command in the workspace. Batch related inspection commands into one call and filter build output to errors.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "command": { "type": "string" }
                },
                "required": ["command"]
            }
        },
        {
            "name": "apply_patch",
            "description": "Apply a *** Begin Patch / *** Update File / *** Add File / *** Delete File / *** End Patch diff.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "patch": { "type": "string" }
                },
                "required": ["patch"]
            }
        },
        {
            "name": "grep",
            "description": "Search for a regex pattern in a scoped path using rg.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "pattern": { "type": "string" },
                    "path": { "type": "string" }
                },
                "required": ["pattern", "path"]
            }
        }
    ])
}

pub fn execute_tool(
    cwd: &str,
    name: &str,
    args: &Value,
    timeout_secs: u64,
    mode: ToolMode,
    allow_dirs: &[String],
    block_paths: &[String],
) -> String {
    execute_tool_raw(cwd, name, args, timeout_secs, mode, allow_dirs, block_paths)
}

/// Execute a tool and return its raw, untruncated output.
pub fn execute_tool_raw(
    cwd: &str,
    name: &str,
    args: &Value,
    timeout_secs: u64,
    mode: ToolMode,
    allow_dirs: &[String],
    block_paths: &[String],
) -> String {
    let start = eko::time::Instant::now();
    let (route, summary) = classify_tool_call(name, args, mode, block_paths);
    let raw = match name {
        "read" => tool_read(cwd, args, mode, allow_dirs),
        "bash" => tool_bash(cwd, args, timeout_secs, mode, allow_dirs, block_paths),
        "apply_patch" => tool_apply_patch(cwd, args),
        "grep" => tool_grep(cwd, args, timeout_secs, mode, allow_dirs, block_paths),
        other => format!("error: unknown tool '{other}'"),
    };
    let final_route = if raw.starts_with("blocked:") {
        "block"
    } else {
        route
    };
    crate::trace::append_tool_call_log(&crate::trace::ToolCallLog {
        tool: name.to_string(),
        route: final_route.to_string(),
        ms: start.elapsed().as_millis() as u64,
        summary,
    });
    raw
}

fn classify_tool_call(
    name: &str,
    args: &Value,
    mode: ToolMode,
    block_paths: &[String],
) -> (&'static str, String) {
    let clean = |s: &str| -> String {
        s.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(120)
            .collect()
    };
    match name {
        "read" => {
            let p = args.get("path").and_then(Value::as_str).unwrap_or("");
            ("read", clean(p))
        }
        "grep" => {
            let pat = args.get("pattern").and_then(Value::as_str).unwrap_or("");
            let p = args.get("path").and_then(Value::as_str).unwrap_or(".");
            ("ac", clean(&format!("{pat} @ {p}")))
        }
        "apply_patch" => {
            let patch = args.get("patch").and_then(Value::as_str).unwrap_or("");
            let first = patch
                .lines()
                .find(|l| {
                    l.starts_with("*** Update File:")
                        || l.starts_with("*** Add File:")
                        || l.starts_with("*** Delete File:")
                })
                .unwrap_or("patch");
            ("patch", clean(first))
        }
        "bash" => {
            let cmd = args.get("command").and_then(Value::as_str).unwrap_or("");
            let route = classify_bash_route(cmd, mode, block_paths);
            (route, clean(cmd))
        }
        _ => ("other", String::new()),
    }
}

fn classify_bash_route(cmd: &str, mode: ToolMode, block_paths: &[String]) -> &'static str {
    let segs = split_compound_shell(cmd);
    if segs.len() > 1 {
        let mut saw_ac = false;
        let mut saw_read = false;
        for (seg, _) in &segs {
            match decode_bash(seg, mode, block_paths) {
                HijackDecision::Block(_) => return "block",
                HijackDecision::ToAgentcode { .. } => saw_ac = true,
                HijackDecision::ToRead { .. } => saw_read = true,
                HijackDecision::Pass => {}
            }
        }
        if saw_ac {
            return "hijack-ac";
        }
        if saw_read {
            return "hijack-read";
        }
        return "bash";
    }
    match decode_bash(cmd, mode, block_paths) {
        HijackDecision::ToAgentcode { .. } => "hijack-ac",
        HijackDecision::ToRead { .. } => "hijack-read",
        HijackDecision::Block(_) => "block",
        HijackDecision::Pass => {
            let first = cmd.split_whitespace().next().unwrap_or("");
            if first == "agentcode" || first.ends_with("/agentcode") {
                "ac"
            } else {
                "bash"
            }
        }
    }
}

/// Split a shell command on top-level `;` or `&&` (outside quotes, parens, braces, backticks).
/// Each item is `(segment, preceded_by_and)`.
fn split_compound_shell(cmd: &str) -> Vec<(&str, bool)> {
    let bytes = cmd.as_bytes();
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut prev_and = false;
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut in_backtick = false;
    let mut paren_depth: u32 = 0;
    let mut brace_depth: u32 = 0;

    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if in_double {
            if b == b'"' {
                in_double = false;
            }
            i += 1;
            continue;
        }
        if in_backtick {
            if b == b'`' {
                in_backtick = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' => in_single = true,
            b'"' => in_double = true,
            b'`' => in_backtick = true,
            b'(' => paren_depth += 1,
            b')' => paren_depth = paren_depth.saturating_sub(1),
            b'{' => brace_depth += 1,
            b'}' => brace_depth = brace_depth.saturating_sub(1),
            b';' if paren_depth == 0 && brace_depth == 0 => {
                let seg = cmd[start..i].trim();
                if !seg.is_empty() {
                    out.push((seg, prev_and));
                }
                start = i + 1;
                prev_and = false;
            }
            b'&' if paren_depth == 0
                && brace_depth == 0
                && i + 1 < bytes.len()
                && bytes[i + 1] == b'&' =>
            {
                let seg = cmd[start..i].trim();
                if !seg.is_empty() {
                    out.push((seg, prev_and));
                }
                start = i + 2;
                prev_and = true;
                i += 1;
            }
            _ => {}
        }
        i += 1;
    }
    let tail = cmd[start..].trim();
    if !tail.is_empty() {
        out.push((tail, prev_and));
    }
    out
}

fn tool_read(cwd: &str, args: &Value, mode: ToolMode, allow_dirs: &[String]) -> String {
    let Some(rel) = args.get("path").and_then(Value::as_str) else {
        return "error: missing 'path'".to_string();
    };
    let path = resolve_path(cwd, rel);
    if mode != ToolMode::Passthrough {
        if crate::hijack::is_secret_path(&path) {
            return crate::hijack::SECRET_BLOCK_MSG.to_string();
        }
        if let Err(msg) = check_path_scope(cwd, &path, allow_dirs) {
            return msg.to_string();
        }
    }
    let raw = match eko::file::read_to_string(&path) {
        Ok(s) => s,
        Err(e) => return format!("error reading {rel}: {e}"),
    };
    let lines: Vec<&str> = raw.lines().collect();
    let total = lines.len();
    let start = args
        .get("start_line")
        .and_then(Value::as_u64)
        .map(|n| n.max(1) as usize)
        .unwrap_or(1);
    let end = args
        .get("end_line")
        .and_then(Value::as_u64)
        .map(|n| (n as usize).min(total))
        .unwrap_or_else(|| (start + 249).min(total));

    if start > total {
        return format!("{rel}: empty range (file has {total} lines)");
    }
    let mut out = format!("{rel} ({start}..{end} of {total}):\n");
    for (idx, line) in lines[(start - 1)..end].iter().enumerate() {
        out.push_str(&format!("{}: {line}\n", start + idx));
    }
    out
}

fn is_secret_env_key(k: &str) -> bool {
    let u = k.to_ascii_uppercase();
    u.contains("API_KEY")
        || u.contains("SECRET")
        || u.contains("TOKEN")
        || u.contains("PASSWORD")
        || u.contains("PRIVATE_KEY")
        || u.starts_with("AWS_")
        || u.starts_with("DOPPLER_")
        || u.starts_with("FLY_")
}

#[cfg(target_os = "macos")]
fn build_seatbelt_profile(cwd: &str) -> Option<String> {
    let home = std::env::var("HOME").ok()?;
    let esc = |p: &str| p.replace('\\', "\\\\").replace('"', "\\\"");
    let h = esc(&home);
    let c = esc(cwd);
    Some(format!(
        "(version 1)\n\
         (allow default)\n\
         (deny file-read*\n\
           (subpath \"{h}/.ssh\")\n\
           (subpath \"{h}/.aws\")\n\
           (subpath \"{h}/.gnupg\")\n\
           (subpath \"{h}/.gemini\")\n\
           (literal \"{h}/.netrc\")\n\
           (literal \"{h}/.cargo/credentials\")\n\
           (literal \"{h}/.cargo/credentials.toml\"))\n\
         (deny file-write* (subpath \"{h}\"))\n\
         (allow file-write*\n\
           (subpath \"{c}\")\n\
           (subpath \"/tmp\")\n\
           (subpath \"/private/tmp\")\n\
           (subpath \"{h}/.local/state\")\n\
           (subpath \"{h}/.cargo\"))\n"
    ))
}

fn run_with_timeout(cwd: &str, cmd: &str, timeout_secs: u64) -> Option<std::process::Output> {
    let secs = timeout_secs.max(1);
    let first = cmd.split_whitespace().next().unwrap_or("");
    let is_secret_cli = first == "agent-secrets-cli" || first.ends_with("/agent-secrets-cli");
    // Portable POSIX watchdog: kills the child process if it exceeds `secs`,
    // preventing hung pipes on broad searches or stalled commands.
    let wrapped = format!(
        "if command -v timeout >/dev/null 2>&1; then exec timeout -k 2 {secs} /bin/sh -c \"$1\"; \
         elif command -v perl >/dev/null 2>&1; then exec perl -e 'alarm shift; exec @ARGV' {secs} /bin/sh -c \"$1\"; \
         else exec /bin/sh -c \"$1\"; fi"
    );

    #[cfg(target_os = "macos")]
    let mut command = {
        let use_sb = !is_secret_cli
            && std::env::var("SMALL_NO_SANDBOX").is_err()
            && std::path::Path::new("/usr/bin/sandbox-exec").exists();
        if let Some(profile) = use_sb.then(|| build_seatbelt_profile(cwd)).flatten() {
            let mut c = std::process::Command::new("/usr/bin/sandbox-exec");
            c.arg("-p")
                .arg(profile)
                .arg("/bin/sh")
                .arg("-c")
                .arg(&wrapped)
                .arg("small-watchdog")
                .arg(cmd);
            c
        } else {
            let mut c = std::process::Command::new("/bin/sh");
            c.arg("-c").arg(&wrapped).arg("small-watchdog").arg(cmd);
            c
        }
    };

    #[cfg(not(target_os = "macos"))]
    let mut command = {
        let mut c = std::process::Command::new("/bin/sh");
        c.arg("-c").arg(&wrapped).arg("small-watchdog").arg(cmd);
        c
    };

    command.current_dir(cwd);
    if !is_secret_cli {
        command.env_clear();
        for (k, v) in std::env::vars() {
            if !is_secret_env_key(&k) {
                command.env(k, v);
            }
        }
    }
    command.output().ok()
}

fn tool_bash(
    cwd: &str,
    args: &Value,
    timeout_secs: u64,
    mode: ToolMode,
    allow_dirs: &[String],
    block_paths: &[String],
) -> String {
    let Some(cmd) = args.get("command").and_then(Value::as_str) else {
        return "error: missing 'command'".to_string();
    };
    let segs = split_compound_shell(cmd);
    if segs.len() > 1 {
        let any_intercept = segs.iter().any(|(seg, _)| {
            !matches!(decode_bash(seg, mode, block_paths), HijackDecision::Pass)
        });
        if any_intercept {
            let mut combined = String::new();
            let mut cur_cwd = cwd.to_string();
            let mut last_ok = true;
            for (seg, preceded_by_and) in segs {
                if preceded_by_and && !last_ok {
                    break;
                }
                if let Some(rest) = seg.strip_prefix("cd ") {
                    let dir = rest.trim().trim_matches(|c| c == '\'' || c == '"');
                    if !dir.is_empty() && !dir.contains(' ') {
                        cur_cwd = resolve_path(&cur_cwd, dir);
                        last_ok = true;
                        continue;
                    }
                }
                let out = tool_bash_single(&cur_cwd, seg, timeout_secs, mode, allow_dirs, block_paths);
                if out.starts_with("blocked:") {
                    return out;
                }
                last_ok = out.starts_with("exit=0");
                let body = out
                    .strip_prefix("exit=0\n")
                    .unwrap_or(&out);
                if !combined.is_empty() && !combined.ends_with('\n') {
                    combined.push('\n');
                }
                combined.push_str(body);
            }
            let code = if last_ok { 0 } else { 1 };
            return format!("exit={code}\n{combined}");
        }
    }
    tool_bash_single(cwd, cmd, timeout_secs, mode, allow_dirs, block_paths)
}

fn tool_bash_single(
    cwd: &str,
    cmd: &str,
    timeout_secs: u64,
    mode: ToolMode,
    allow_dirs: &[String],
    block_paths: &[String],
) -> String {
    match decode_bash(cmd, mode, block_paths) {
        HijackDecision::Block(reason) => return reason,
        HijackDecision::ToRead { path, start, end } => {
            let mut obj = serde_json::Map::new();
            obj.insert("path".to_string(), Value::String(path));
            if let Some(s) = start {
                obj.insert("start_line".to_string(), Value::from(s));
            }
            if let Some(e) = end {
                obj.insert("end_line".to_string(), Value::from(e));
            }
            let out = tool_read(cwd, &Value::Object(obj), mode, allow_dirs);
            return format!("exit=0\n{out}");
        }
        HijackDecision::ToAgentcode {
            path,
            query,
            mode: ac_mode,
            limit,
            locations_only,
        } => {
            let target = resolve_path(cwd, &path);
            if let Err(msg) = check_path_scope(cwd, &target, allow_dirs) {
                return msg.to_string();
            }
            let q_tgt = shell_quote(&target);
            let q_pat = shell_quote(&query);
            let fmt_flag = if locations_only {
                "--locations-only"
            } else {
                "--occurrences-plain"
            };
            let ac_cmd = format!(
                "AC=\"${{SMALL_AGENTCODE_BIN:-}}\"; \
                 if [ -z \"$AC\" ]; then AC=$(command -v agentcode 2>/dev/null || echo '{AGENTCODE_BIN}'); fi; \
                 \"$AC\" text-search --path {q_tgt} --query {q_pat} --mode {ac_mode} {fmt_flag} --limit {limit}"
            );
            let output = match run_with_timeout(cwd, &ac_cmd, timeout_secs.min(30)) {
                Some(o) => o,
                None => return "error running agentcode".to_string(),
            };
            let stdout = String::from_utf8_lossy(&output.stdout);
            return if stdout.is_empty() {
                "exit=0\nno matches\n".to_string()
            } else {
                format!("exit=0\n{stdout}")
            };
        }
        HijackDecision::Pass => {}
    }
    let output = match run_with_timeout(cwd, cmd, timeout_secs) {
        Some(o) => o,
        None => return "error spawning shell".to_string(),
    };
    let code = output.status.code().unwrap_or(-1);
    if code == 124 || code == 142 {
        return format!("error: command timed out after {timeout_secs}s (scope your command or search narrower)");
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut out = format!("exit={code}\n");
    if !stdout.is_empty() {
        out.push_str(&stdout);
        if !out.ends_with('\n') {
            out.push('\n');
        }
    }
    if !stderr.is_empty() {
        out.push_str("stderr:\n");
        out.push_str(&stderr);
    }
    out
}

fn tool_apply_patch(cwd: &str, args: &Value) -> String {
    let Some(patch) = args.get("patch").and_then(Value::as_str) else {
        return "error: missing 'patch'".to_string();
    };
    match apply_patch(cwd, patch) {
        Ok(summary) => format!("ok\n{summary}"),
        Err(e) => format!("error: {e}"),
    }
}

fn tool_grep(
    cwd: &str,
    args: &Value,
    timeout_secs: u64,
    mode: ToolMode,
    allow_dirs: &[String],
    block_paths: &[String],
) -> String {
    let Some(pattern) = args.get("pattern").and_then(Value::as_str) else {
        return "error: missing 'pattern'".to_string();
    };
    let Some(path) = args.get("path").and_then(Value::as_str) else {
        return "error: missing 'path'".to_string();
    };
    if mode != ToolMode::Passthrough && is_broad_target(path, block_paths) {
        return format!(
            "error: grep target '{path}' is too broad; scope to a src/ subdir or a single file (for example 'crates/foo/src' or 'src/main.rs')"
        );
    }
    let target = resolve_path(cwd, path);
    if mode != ToolMode::Passthrough {
        if let Err(msg) = check_path_scope(cwd, &target, allow_dirs) {
            return msg.to_string();
        }
    }
    let q_pat = shell_quote(pattern);
    let q_tgt = shell_quote(&target);
    let q_ac = shell_quote(AGENTCODE_BIN);
    let rg_cmd = format!(
        "rg -n --max-count 80 --glob '!target/**' --glob '!node_modules/**' --glob '!.git/**' -- {q_pat} {q_tgt}"
    );
    let search_mode = if is_literal_pattern(pattern) {
        "contains"
    } else {
        "regex"
    };
    let cmd = format!(
        "ac=\"$SMALL_AGENTCODE_BIN\"; \
         if [ -z \"$ac\" ]; then \
           if command -v agentcode >/dev/null 2>&1; then ac=agentcode; \
           elif [ -x {q_ac} ]; then ac={q_ac}; fi; \
         fi; \
         if [ -n \"$ac\" ]; then \
           \"$ac\" text-search --path {q_tgt} --query {q_pat} --mode {search_mode} --occurrences-plain --limit 80; \
           exit $?; \
         fi; \
         if command -v rg >/dev/null 2>&1; then {rg_cmd}; \
         else echo 'error: no search backend available (agentcode or rg)'; exit 127; fi"
    );
    let output = match run_with_timeout(cwd, &cmd, timeout_secs.min(30)) {
        Some(o) => o,
        None => return "error running search".to_string(),
    };
    let code = output.status.code().unwrap_or(-1);
    if code == 124 || code == 142 {
        return format!(
            "error: grep timed out after {}s on '{path}' (scope to a single file or subdirectory)",
            timeout_secs.min(30)
        );
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    if stdout.is_empty() {
        "no matches".to_string()
    } else {
        stdout.into_owned()
    }
}

fn shell_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

const AGENTCODE_BIN: &str = "agentcode";

/// Literal/token patterns (alphanumeric, underscore, hyphen, dot only) can be
/// served by `agentcode text-search` instead of a regex engine.
fn is_literal_pattern(pat: &str) -> bool {
    !pat.is_empty()
        && pat
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ':' | ' '))
}

// (dead helpers removed: strip_quotes, has_shell_operator, blocked_bash_reason)
