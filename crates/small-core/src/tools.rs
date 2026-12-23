//! Lean 4-tool surface (`read`, `bash`, `apply_patch`, `grep`) with compact
//! schemas (~450 tokens total) and hard output caps to prevent context blowups.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use serde_json::{json, Value};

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

pub fn execute_tool(cwd: &str, name: &str, args: &Value, timeout_secs: u64) -> String {
    let raw = match name {
        "read" => tool_read(cwd, args),
        "bash" => tool_bash(cwd, args, timeout_secs),
        "apply_patch" => tool_apply_patch(cwd, args),
        "grep" => tool_grep(cwd, args, timeout_secs),
        other => format!("error: unknown tool '{other}'"),
    };
    truncate_output(raw, MAX_TOOL_OUTPUT_BYTES)
}

fn tool_read(cwd: &str, args: &Value) -> String {
    let Some(rel) = args.get("path").and_then(Value::as_str) else {
        return "error: missing 'path'".to_string();
    };
    let path = resolve_path(cwd, rel);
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

fn tool_bash(cwd: &str, args: &Value, timeout_secs: u64) -> String {
    let Some(cmd) = args.get("command").and_then(Value::as_str) else {
        return "error: missing 'command'".to_string();
    };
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

fn tool_grep(cwd: &str, args: &Value, timeout_secs: u64) -> String {
    let Some(pattern) = args.get("pattern").and_then(Value::as_str) else {
        return "error: missing 'pattern'".to_string();
    };
    let Some(path) = args.get("path").and_then(Value::as_str) else {
        return "error: missing 'path'".to_string();
    };
    let target = resolve_path(cwd, path);
    let q_pat = shell_quote(pattern);
    let q_tgt = shell_quote(&target);
    let cmd = format!(
        "if command -v rg >/dev/null 2>&1; then rg -n --max-count 80 -- {q_pat} {q_tgt}; else grep -nE -- {q_pat} {q_tgt}; fi"
    );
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
