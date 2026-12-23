//! Tool-call hijack decoder, broad-search blocker, and workspace sandbox guard.
//!
//! Pure `#![no_std]` over `alloc` + `ekostd`.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolMode {
    Native,
    Hijack,
    Block,
    Passthrough,
}

impl ToolMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "native" => Some(Self::Native),
            "hijack" => Some(Self::Hijack),
            "block" => Some(Self::Block),
            "passthrough" | "off" | "disabled" => Some(Self::Passthrough),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HijackDecision {
    Pass,
    Block(String),
    ToRead {
        path: String,
        start: Option<u64>,
        end: Option<u64>,
    },
    ToAgentcode {
        path: String,
        query: String,
        mode: &'static str,
        limit: usize,
        locations_only: bool,
    },
}

const BROAD_TARGETS: &[&str] = &[
    "",
    ".",
    "./",
    "/",
    "~",
    "~/code",
    "target",
    "node_modules",
    ".git",
    "tmp",
];

pub fn is_broad_target(path: &str) -> bool {
    let trimmed = path.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return true;
    }
    for &b in BROAD_TARGETS {
        let bt = b.trim_end_matches('/');
        if trimmed == bt {
            return true;
        }
    }
    if let Some(home) = eko::env::var("HOME") {
        let home_t = home.trim_end_matches('/');
        if trimmed == home_t || trimmed == format!("{home_t}/code") {
            return true;
        }
    }
    false
}

/// Enforce workspace sandbox: resolved path must live under `cwd`, `/tmp`,
/// or an explicitly allowlisted directory in `allow_dirs`.
pub fn check_path_scope(
    cwd: &str,
    resolved: &str,
    allow_dirs: &[String],
) -> Result<(), &'static str> {
    let norm = normalize_lexical(resolved);
    let cwd_norm = normalize_lexical(cwd);
    if is_under(&norm, &cwd_norm) || is_under(&norm, "/tmp") || is_under(&norm, "/private/tmp") {
        return Ok(());
    }
    for dir in allow_dirs {
        let d = normalize_lexical(dir);
        if !d.is_empty() && is_under(&norm, &d) {
            return Ok(());
        }
    }
    Err("error: path escapes workspace sandbox (pass --allow-dir or scope inside workspace)")
}

fn is_under(path: &str, root: &str) -> bool {
    let r = root.trim_end_matches('/');
    if r.is_empty() {
        return path.starts_with('/');
    }
    path == r
        || (path.starts_with(r)
            && path.as_bytes().get(r.len()).copied() == Some(b'/'))
}

fn normalize_lexical(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let abs = path.starts_with('/');
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    let mut out = String::new();
    if abs {
        out.push('/');
    }
    for (i, seg) in parts.iter().enumerate() {
        if i > 0 {
            out.push('/');
        }
        out.push_str(seg);
    }
    out
}

fn strip_quotes(s: &str) -> &str {
    let b = s.as_bytes();
    if b.len() >= 2 && ((b[0] == b'\'' && b[b.len() - 1] == b'\'') || (b[0] == b'"' && b[b.len() - 1] == b'"')) {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn has_shell_operator(cmd: &str) -> bool {
    cmd.contains('|')
        || cmd.contains(';')
        || cmd.contains('&')
        || cmd.contains('>')
        || cmd.contains('<')
        || cmd.contains('`')
        || cmd.contains("$(")
}

pub fn decode_bash(cmd: &str, mode: ToolMode) -> HijackDecision {
    if mode == ToolMode::Passthrough {
        return HijackDecision::Pass;
    }
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return HijackDecision::Pass;
    }
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    let Some(&prog) = tokens.first() else {
        return HijackDecision::Pass;
    };

    // Native agentcode calls always pass untouched.
    if prog == "agentcode" || prog.ends_with("/agentcode") {
        return HijackDecision::Pass;
    }

    // Block mode: reject shell file/search commands outright and teach the native tools
    // (allowing narrow grep/rg across doc files like .md/.txt/.rst/.org/docs/).
    if mode == ToolMode::Block {
        let base = prog.rsplit('/').next().unwrap_or(prog);
        let is_doc_search = matches!(base, "grep" | "rg")
            && tokens.last().is_some_and(|t| {
                let s = strip_quotes(t);
                !is_broad_target(s)
                    && (s.ends_with(".md")
                        || s.ends_with(".txt")
                        || s.ends_with(".rst")
                        || s.ends_with(".org")
                        || s == "docs"
                        || s.starts_with("docs/")
                        || s.contains("/docs/"))
            });
        if !is_doc_search && matches!(base, "grep" | "rg" | "sed" | "cat" | "head" | "find") {
            return HijackDecision::Block(format!(
                "error: blocked `{base}` in block mode (use `agentcode text-search` for searches, `read` for files, `apply_patch` for edits)"
            ));
        }
    }

    // Hard blocks active in both Native and Hijack modes.
    if prog == "rm" {
        let has_recursive = tokens.iter().skip(1).any(|t| {
            *t == "-r"
                || *t == "-R"
                || *t == "-rf"
                || *t == "-fr"
                || *t == "--recursive"
                || (t.starts_with('-') && !t.starts_with("--") && t.contains('r'))
        });
        let has_glob_or_root = tokens.iter().skip(1).any(|t| {
            let s = strip_quotes(t);
            s.contains('*') || s == "/" || s == "~" || s == "." || s == ".."
        });
        if has_recursive && has_glob_or_root {
            return HijackDecision::Block(
                "error: blocked dangerous recursive/glob rm command".to_string(),
            );
        }
    }

    // In Native mode, block all recursive grep; in Hijack mode, only block recursive grep
    // on broad targets (narrow scoped `grep -rn pat src/` gets hijacked to agentcode below).
    if prog == "grep" {
        let is_rec = tokens.iter().skip(1).any(|t| {
            *t == "-r"
                || *t == "-R"
                || *t == "--recursive"
                || (t.starts_with('-') && !t.starts_with("--") && (t.contains('r') || t.contains('R')))
        });
        if is_rec {
            let last_is_broad = tokens
                .last()
                .map(|t| is_broad_target(strip_quotes(t)))
                .unwrap_or(true);
            if mode == ToolMode::Native || last_is_broad {
                return HijackDecision::Block(
                    "error: blocked recursive grep (use `grep` tool scoped to one src/ subdir or `agentcode text-search`)".to_string(),
                );
            }
        }
    }

    if prog == "sed" {
        if tokens.iter().skip(1).any(|t| {
            *t == "-i" || t.starts_with("-i") || *t == "--in-place" || t.starts_with("--in-place=")
        }) {
            return HijackDecision::Block(
                "error: blocked `sed -i` (use `apply_patch` for file edits)".to_string(),
            );
        }
    }

    if prog == "find" {
        if let Some(target) = tokens.get(1) {
            let t = strip_quotes(target);
            if !t.starts_with('-') && is_broad_target(t) {
                return HijackDecision::Block(
                    "error: blocked broad `find` (scope to one src/ subdir)".to_string(),
                );
            }
        }
    }

    if prog == "rg" {
        if let Some(last) = tokens.last() {
            let t = strip_quotes(last);
            if !t.starts_with('-') && is_broad_target(t) {
                return HijackDecision::Block(
                    "error: blocked broad `rg` (scope to one src/ subdir or file)".to_string(),
                );
            }
        }
    }

    // Strip harmless stderr redirects (e.g. `2>&1`, `2>/dev/null`) before hijack decoding.
    let clean = trimmed
        .trim_end_matches("2>&1")
        .trim_end()
        .trim_end_matches("2>/dev/null")
        .trim_end();
    if mode != ToolMode::Hijack || has_shell_operator(clean) {
        return HijackDecision::Pass;
    }
    let tokens: Vec<&str> = clean.split_whitespace().collect();

    // Hijack: pipeless `cat <file>` -> in-process `read`
    if prog == "cat" && tokens.len() == 2 && !tokens[1].starts_with('-') {
        return HijackDecision::ToRead {
            path: strip_quotes(tokens[1]).to_string(),
            start: Some(1),
            end: Some(250),
        };
    }

    // Hijack: `head -n N <file>` -> in-process `read`
    if prog == "head" && tokens.len() == 4 && tokens[1] == "-n" {
        if let Ok(n) = tokens[2].parse::<u64>() {
            return HijackDecision::ToRead {
                path: strip_quotes(tokens[3]).to_string(),
                start: Some(1),
                end: Some(n.max(1)),
            };
        }
    }

    // Hijack: `sed -n 'A,Bp' <file>` -> in-process `read`
    if prog == "sed" && tokens.len() == 4 && tokens[1] == "-n" {
        let spec = strip_quotes(tokens[2]);
        if let Some(range) = spec.strip_suffix('p') {
            if let Some((a, b)) = range.split_once(',') {
                if let (Ok(start), Ok(end)) = (a.parse::<u64>(), b.parse::<u64>()) {
                    return HijackDecision::ToRead {
                        path: strip_quotes(tokens[3]).to_string(),
                        start: Some(start.max(1)),
                        end: Some(end.max(start.max(1))),
                    };
                }
            }
        }
    }

    // Hijack: simple `grep` / `rg` -> `agentcode text-search`
    if prog == "grep" || prog == "rg" {
        let mut search_mode: &'static str = "contains";
        let mut locations_only = false;
        let mut limit: usize = 80;
        let mut positional: Vec<&str> = Vec::new();
        let mut i = 1;
        while i < tokens.len() {
            let t = tokens[i];
            match t {
                "-w" | "--word-regexp" => search_mode = "exact",
                "-F" | "--fixed-strings" => search_mode = "phrase",
                "-l" | "--files-with-matches" => locations_only = true,
                "-m" | "--max-count" => {
                    if let Some(val) = tokens.get(i + 1).and_then(|v| v.parse::<usize>().ok()) {
                        limit = val.clamp(1, 200);
                        i += 1;
                    }
                }
                "-n" | "-i" | "-H" | "-E" | "-r" | "-R" | "-rn" | "-nr" | "-rni" | "-rnE"
                | "--recursive" | "--" => {}
                other if other.starts_with('-') => {
                    // Unsupported flag: fall back to normal execution.
                    return HijackDecision::Pass;
                }
                pos => positional.push(strip_quotes(pos)),
            }
            i += 1;
        }
        if positional.len() == 2 {
            let query = positional[0];
            let target = positional[1];
            if is_broad_target(target) {
                return HijackDecision::Block(format!(
                    "error: blocked broad search on '{target}' (scope to one src/ subdir or file)"
                ));
            }
            return HijackDecision::ToAgentcode {
                path: target.to_string(),
                query: query.to_string(),
                mode: search_mode,
                limit,
                locations_only,
            };
        }
    }

    HijackDecision::Pass
}
