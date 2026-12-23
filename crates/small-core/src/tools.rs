//! Lean 4-tool surface (`read`, `bash`, `apply_patch`, `grep`) with compact
//! schemas (~450 tokens total) and hard output caps to prevent context blowups.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use serde_json::{json, Value};

use crate::hijack::{check_path_scope, decode_bash, HijackDecision, ToolMode};
use crate::patch::{apply_patch, resolve_path};

const MAX_TOOL_OUTPUT_BYTES: usize = 12_000;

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
) -> String {
    let raw = match name {
        "read" => tool_read(cwd, args, mode, allow_dirs),
        "bash" => tool_bash(cwd, args, timeout_secs, mode, allow_dirs),
        "apply_patch" => tool_apply_patch(cwd, args),
        "grep" => tool_grep(cwd, args, timeout_secs, mode, allow_dirs),
        other => format!("error: unknown tool '{other}'"),
    };
    truncate_output(raw, MAX_TOOL_OUTPUT_BYTES)
}

fn tool_read(cwd: &str, args: &Value, mode: ToolMode, allow_dirs: &[String]) -> String {
    let Some(rel) = args.get("path").and_then(Value::as_str) else {
        return "error: missing 'path'".to_string();
    };
    let path = resolve_path(cwd, rel);
    if mode != ToolMode::Passthrough {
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

fn run_with_timeout(cwd: &str, cmd: &str, timeout_secs: u64) -> Option<eko::command::Output> {
    let secs = timeout_secs.max(1);
    // Portable POSIX watchdog: kills the child process if it exceeds `secs`,
    // preventing hung pipes on broad searches or stalled commands.
    let wrapped = format!(
        "if command -v timeout >/dev/null 2>&1; then exec timeout -k 2 {secs} /bin/sh -c \"$1\"; \
         elif command -v perl >/dev/null 2>&1; then exec perl -e 'alarm shift; exec @ARGV' {secs} /bin/sh -c \"$1\"; \
         else exec /bin/sh -c \"$1\"; fi"
    );
    eko::command::Command::new("/bin/sh")
        .arg("-c")
        .arg(&wrapped)
        .arg("small-watchdog")
        .arg(cmd)
        .current_dir(cwd)
        .output()
}

fn tool_bash(
    cwd: &str,
    args: &Value,
    timeout_secs: u64,
    mode: ToolMode,
    allow_dirs: &[String],
) -> String {
    let Some(cmd) = args.get("command").and_then(Value::as_str) else {
        return "error: missing 'command'".to_string();
    };
    match decode_bash(cmd, mode) {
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
    let code = output.code;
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
) -> String {
    let Some(pattern) = args.get("pattern").and_then(Value::as_str) else {
        return "error: missing 'pattern'".to_string();
    };
    let Some(path) = args.get("path").and_then(Value::as_str) else {
        return "error: missing 'path'".to_string();
    };
    if mode != ToolMode::Passthrough && is_broad_target(path) {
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
    let cmd = if is_literal_pattern(pattern) {
        format!(
            "ac=\"$SMALL_AGENTCODE_BIN\"; \
             if [ -z \"$ac\" ]; then \
               if command -v agentcode >/dev/null 2>&1; then ac=agentcode; \
               elif [ -x {q_ac} ]; then ac={q_ac}; fi; \
             fi; \
             if [ -n \"$ac\" ]; then \
               \"$ac\" text-search --path {q_tgt} --query {q_pat} --mode contains --occurrences-plain --limit 80 && exit 0; \
             fi; \
             if command -v rg >/dev/null 2>&1; then {rg_cmd}; \
             else echo 'error: no search backend available (agentcode or rg)'; exit 127; fi"
        )
    } else {
        format!(
            "if command -v rg >/dev/null 2>&1; then {rg_cmd}; \
             else echo 'error: agentcode literal search only; regex search needs rg'; exit 127; fi"
        )
    };
    let output = match run_with_timeout(cwd, &cmd, timeout_secs.min(30)) {
        Some(o) => o,
        None => return "error running search".to_string(),
    };
    if output.code == 124 || output.code == 142 {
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

const BROAD_TARGETS: [&str; 10] = [
    "", ".", "./", "/", "~", "~/code", "target", "node_modules", ".git", "tmp",
];

fn is_broad_target(path: &str) -> bool {
    let raw = path.trim();
    let trimmed = raw.trim_end_matches('/');
    let norm = if trimmed.is_empty() { "/" } else { trimmed };
    BROAD_TARGETS.iter().any(|b| {
        let bt = b.trim_end_matches('/');
        let bn = if bt.is_empty() { "/" } else { bt };
        *b == raw || bn == norm
    })
}

/// Literal/token patterns (alphanumeric, underscore, hyphen, dot only) can be
/// served by `agentcode text-search` instead of a regex engine.
fn is_literal_pattern(pat: &str) -> bool {
    !pat.is_empty()
        && pat
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

fn strip_quotes(s: &str) -> &str {
    let b = s.as_bytes();
    if b.len() >= 2
        && ((b[0] == b'"' && b[b.len() - 1] == b'"') || (b[0] == b'\'' && b[b.len() - 1] == b'\''))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn has_shell_operator(cmd: &str) -> bool {
    cmd.contains('|')
        || cmd.contains('>')
        || cmd.contains('<')
        || cmd.contains(';')
        || cmd.contains('&')
        || cmd.contains('`')
        || cmd.contains("$(")
        || cmd.contains('\n')
}

/// Reject shell forms that bypass the scoped tools (recursive grep, in-place
/// sed, and broad find/rg sweeps over the whole tree).
fn blocked_bash_reason(cmd: &str) -> Option<String> {
    let tokens: Vec<&str> = cmd.split_whitespace().collect();
    let mut uses_find = false;
    let mut uses_rg = false;
    for (i, tok) in tokens.iter().enumerate() {
        let word = strip_quotes(tok);
        if word == "find" || word.ends_with("/find") {
            uses_find = true;
        }
        if word == "rg" || word.ends_with("/rg") {
            uses_rg = true;
        }
        if word == "grep" || word.ends_with("/grep") {
            for flag in tokens.iter().skip(i + 1) {
                let f = strip_quotes(flag);
                if !f.starts_with('-') {
                    break;
                }
                if f == "--recursive" || (!f.starts_with("--") && (f.contains('r') || f.contains('R')))
                {
                    return Some(
                        "recursive grep (grep -r/-R/--recursive) is blocked; use the grep tool with a scoped src/ subdir or a single file"
                            .to_string(),
                    );
                }
            }
        }
        if word == "sed" || word.ends_with("/sed") {
            for flag in tokens.iter().skip(i + 1) {
                let f = strip_quotes(flag);
                if !f.starts_with('-') {
                    break;
                }
                if f == "--in-place" || (!f.starts_with("--") && f.contains('i')) {
                    return Some(
                        "in-place sed (sed -i) is blocked; use the apply_patch tool".to_string(),
                    );
                }
            }
        }
    }
    if uses_find || uses_rg {
        let kind = if uses_find { "find" } else { "rg" };
        for tok in tokens.iter() {
            let t = strip_quotes(tok);
            let n = t.trim_end_matches('/');
            let broad = matches!(t, "." | "./" | "/" | "~" | "~/code" | "target" | "node_modules")
                || matches!(n, "." | ".." | "~" | "~/code" | "target" | "node_modules");
            if broad {
                return Some(format!(
                    "broad {kind} target '{t}' is blocked; scope to a src/ subdir or a single file (for example 'crates/foo/src')"
                ));
            }
        }
    }
    None
}

fn truncate_output(s: String, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s;
    }
    let head = max_bytes * 2 / 3;
    let tail = max_bytes - head;
    let mut h = head;
    while h > 0 && !s.is_char_boundary(h) {
        h -= 1;
    }
    let mut t = s.len().saturating_sub(tail);
    while t < s.len() && !s.is_char_boundary(t) {
        t += 1;
    }
    format!(
        "{}\n... [truncated {} bytes] ...\n{}",
        &s[..h],
        s.len().saturating_sub(h + (s.len() - t)),
        &s[t..]
    )
}

#[allow(dead_code)]
fn _unused_vec() -> Vec<u8> {
    vec![]
}
