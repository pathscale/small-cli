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
    "target",
    "node_modules",
    ".git",
    "tmp",
];

const CODE_EXTS: &[&str] = &[".rs", ".ts", ".tsx", ".js", ".jsx"];
const CODE_SEGMENTS: &[&str] = &["src", "crates", "bins", "apps", "packages"];

/// Expand a leading `~` using `$HOME`; leaves other paths untouched.
fn expand_home(path: &str) -> String {
    let p = path.trim();
    let Some(home) = eko::env::var("HOME") else {
        return p.to_string();
    };
    let home_t = home.trim_end_matches('/');
    if p == "~" {
        return home_t.to_string();
    }
    if let Some(rest) = p.strip_prefix("~/") {
        return format!("{home_t}/{rest}");
    }
    p.to_string()
}

pub fn is_broad_target(path: &str, extra_blocks: &[String]) -> bool {
    let trimmed = path.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return true;
    }
    if trimmed == "$HOME" {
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
        if !home_t.is_empty() && trimmed == home_t {
            return true;
        }
    }
    for extra in extra_blocks {
        let raw = extra.trim().trim_end_matches('/');
        if raw.is_empty() {
            continue;
        }
        let expanded = expand_home(extra);
        let et = expanded.trim_end_matches('/');
        for cand in [raw, et] {
            if cand.is_empty() {
                continue;
            }
            if trimmed == cand
                || (trimmed.starts_with(cand)
                    && trimmed.as_bytes().get(cand.len()).copied() == Some(b'/'))
            {
                return true;
            }
        }
    }
    false
}

/// True when `path` points at source code (by extension or a code segment such
/// as `src`, `crates`, `bins`, `apps`, `packages`).
pub fn is_code_target(path: &str) -> bool {
    let trimmed = path.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return false;
    }
    for ext in CODE_EXTS {
        if trimmed.ends_with(ext) {
            return true;
        }
    }
    for seg in trimmed.split('/') {
        if CODE_SEGMENTS.iter().any(|c| *c == seg) {
            return true;
        }
    }
    false
}

/// True when `path` points at a secret/credential file or directory.
pub fn is_secret_path(path: &str) -> bool {
    let trimmed = path.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return false;
    }
    let base = trimmed.rsplit('/').next().unwrap_or(trimmed);
    if base == ".env" || base.starts_with(".env.") || base == ".netrc" {
        return true;
    }
    for seg in trimmed.split('/') {
        if matches!(seg, ".ssh" | ".aws" | ".gnupg") {
            return true;
        }
    }
    trimmed.ends_with("/.cargo/credentials")
        || trimmed.ends_with("/.cargo/credentials.toml")
        || trimmed == ".cargo/credentials"
        || trimmed == ".cargo/credentials.toml"
}

pub const SECRET_BLOCK_MSG: &str =
    "error: blocked direct secret/credential access (use `agent-secrets-cli` to manage or inject secrets without printing raw values)";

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

pub fn decode_bash(cmd: &str, mode: ToolMode, extra_blocks: &[String]) -> HijackDecision {
    if mode == ToolMode::Passthrough {
        return HijackDecision::Pass;
    }
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return HijackDecision::Pass;
    }
    if let Some(decision) = decode_with_brush_ast(trimmed, mode, extra_blocks) {
        return decision;
    }
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    let Some(&prog) = tokens.first() else {
        return HijackDecision::Pass;
    };
    let prog_base = prog.rsplit('/').next().unwrap_or(prog);
    if prog_base == "agent-secrets-cli" {
        return HijackDecision::Pass;
    }
    if matches!(prog_base, "env" | "printenv") && tokens.len() <= 2 {
        return HijackDecision::Block(SECRET_BLOCK_MSG.to_string());
    }
    if tokens.iter().skip(1).any(|t| is_secret_path(strip_quotes(t))) {
        return HijackDecision::Block(SECRET_BLOCK_MSG.to_string());
    }

    // Native agentcode calls pass untouched unless targeting a blocked broad path (e.g. `--path .`).
    if prog == "agentcode" || prog.ends_with("/agentcode") {
        for (i, t) in tokens.iter().enumerate().skip(1) {
            let target = if *t == "--path" {
                tokens.get(i + 1).map(|v| strip_quotes(v))
            } else if let Some(v) = t.strip_prefix("--path=") {
                Some(strip_quotes(v))
            } else {
                None
            };
            if let Some(tgt) = target {
                if is_broad_target(tgt, extra_blocks) {
                    return HijackDecision::Block(format!(
                        "error: blocked broad agentcode search on '{tgt}' (scope to a src/ subdir or file)"
                    ));
                }
            }
        }
        return HijackDecision::Pass;
    }

    // Block mode: reject shell file commands outright and teach the native tools.
    // grep/rg are only blocked when targeting code or broad paths; narrow non-code
    // targets (.md, .json, .toml, docs/, ...) pass through cleanly.
    if mode == ToolMode::Block {
        let base = prog.rsplit('/').next().unwrap_or(prog);
        if matches!(base, "grep" | "rg") {
            let target = tokens.last().map(|t| strip_quotes(t)).unwrap_or("");
            if is_broad_target(target, extra_blocks) || is_code_target(target) {
                return HijackDecision::Block(format!(
                    "error: blocked `{base}` in block mode (use `agentcode text-search` for searches, `read` for files, `apply_patch` for edits)"
                ));
            }
        } else if matches!(base, "sed" | "cat" | "head" | "find" | "awk" | "gawk" | "mawk") {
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
                .map(|t| is_broad_target(strip_quotes(t), extra_blocks))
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
            if !t.starts_with('-') && is_broad_target(t, extra_blocks) {
                return HijackDecision::Block(
                    "error: blocked broad `find` (scope to one src/ subdir)".to_string(),
                );
            }
        }
    }

    if prog == "rg" {
        if let Some(last) = tokens.last() {
            let t = strip_quotes(last);
            if !t.starts_with('-') && is_broad_target(t, extra_blocks) {
                return HijackDecision::Block(
                    "error: blocked broad `rg` (scope to one src/ subdir or file)".to_string(),
                );
            }
        }
    }

    if matches!(prog, "awk" | "gawk" | "mawk") {
        if let Some(last) = tokens.last() {
            let t = strip_quotes(last);
            if !t.starts_with('-') && (is_code_target(t) || is_broad_target(t, extra_blocks)) {
                return HijackDecision::Block(format!(
                    "error: blocked `{prog}` on '{t}' (use `read` for line ranges or `agentcode text-search` for searches)"
                ));
            }
        }
    }

    // Block scripting-language one-liners (`perl`, `python*`, `ruby`, `node`) and
    // shell redirections (`>`, `>>`, `tee`) targeting Rust (`.rs`) files.
    if matches!(prog, "perl" | "python" | "python3" | "ruby" | "node")
        && (trimmed.contains(".rs") || tokens.iter().skip(1).any(|t| is_code_target(strip_quotes(t))))
    {
        return HijackDecision::Block(format!(
            "error: blocked `{prog}` on source code (use `agentcode text-search` to search, `read` to inspect, `apply_patch` to edit)"
        ));
    }
    if matches!(prog, "egrep" | "fgrep" | "ag" | "ack") {
        return HijackDecision::Block(format!(
            "error: blocked `{prog}` (use `grep` tool or `agentcode text-search` scoped to a src/ subdir or file)"
        ));
    }
    if prog == "git" && tokens.get(1).copied() == Some("grep") {
        return HijackDecision::Block(
            "error: blocked `git grep` (use `grep` tool or `agentcode text-search` scoped to a src/ subdir or file)".to_string(),
        );
    }
    let writes_rs = if prog == "tee" {
        tokens.iter().skip(1).any(|t| strip_quotes(t).ends_with(".rs"))
    } else {
        tokens.iter().enumerate().any(|(i, t)| {
            let s = strip_quotes(t);
            let direct_redir = (s.starts_with('>') || s.starts_with("1>"))
                && s.trim_start_matches(['1', '>']).ends_with(".rs");
            let prev_redir = i > 0
                && matches!(tokens[i - 1], ">" | ">>" | "1>" | "1>>")
                && s.ends_with(".rs");
            direct_redir || prev_redir
        })
    };
    if writes_rs {
        return HijackDecision::Block(
            "error: blocked shell write to `.rs` file (use `apply_patch` for Rust edits)".to_string(),
        );
    }

    // Strip harmless stderr redirects (e.g. `2>&1`, `2>/dev/null`) before hijack decoding.
    let clean = trimmed
        .trim_end_matches("2>&1")
        .trim_end()
        .trim_end_matches("2>/dev/null")
        .trim_end();
    if mode != ToolMode::Hijack || has_shell_operator(clean) {
        if prog == "grep" {
            let is_rec = tokens.iter().skip(1).any(|t| {
                *t == "-r"
                    || *t == "-R"
                    || *t == "--recursive"
                    || (t.starts_with('-')
                        && !t.starts_with("--")
                        && (t.contains('r') || t.contains('R')))
            });
            if is_rec {
                return HijackDecision::Block(
                    "error: blocked recursive grep (use `grep` tool or `agentcode text-search` scoped to one src/ subdir or file)".to_string(),
                );
            }
        }
        if prog == "rg"
            && tokens.iter().skip(1).any(|t| {
                let s = strip_quotes(t);
                !s.starts_with('-') && (is_code_target(s) || is_broad_target(s, extra_blocks))
            })
        {
            return HijackDecision::Block(
                "error: blocked `rg` on code (use `grep` tool or `agentcode text-search` scoped to one src/ subdir or file)".to_string(),
            );
        }
        return HijackDecision::Pass;
    }
    let owned_tokens = split_shell_words(clean);
    let tokens: Vec<&str> = owned_tokens.iter().map(String::as_str).collect();

    // Hijack: pipeless `cat <file>` -> in-process `read`
    if prog == "cat" && tokens.len() == 2 && !tokens[1].starts_with('-') {
        return HijackDecision::ToRead {
            path: strip_quotes(tokens[1]).to_string(),
            start: Some(1),
            end: Some(250),
        };
    }

    // Hijack: `head -n N <file>` or `head -N <file>` -> in-process `read`
    if prog == "head" && tokens.len() == 3 && tokens[1].starts_with('-') {
        if let Ok(n) = tokens[1][1..].parse::<u64>() {
            return HijackDecision::ToRead {
                path: strip_quotes(tokens[2]).to_string(),
                start: Some(1),
                end: Some(n.max(1)),
            };
        }
    }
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
        let mut extended = false;
        let mut positional: Vec<&str> = Vec::new();
        let mut i = 1;
        while i < tokens.len() {
            let t = tokens[i];
            match t {
                "-w" | "--word-regexp" => search_mode = "exact",
                "-F" | "--fixed-strings" => search_mode = "phrase",
                "-l" | "--files-with-matches" => locations_only = true,
                "-E" | "--extended-regexp" => extended = true,
                "-m" | "--max-count" => {
                    if let Some(val) = tokens.get(i + 1).and_then(|v| v.parse::<usize>().ok()) {
                        limit = val.clamp(1, 200);
                        i += 1;
                    }
                }
                "-C" | "-A" | "-B" | "--context" | "--after-context" | "--before-context" => {
                    if tokens.get(i + 1).is_some_and(|v| v.parse::<usize>().is_ok()) {
                        i += 1;
                    }
                }
                "-n" | "-i" | "-H" | "-r" | "-R" | "-rn" | "-nr" | "-rni" | "-rnE"
                | "--recursive" | "--" => {}
                other if other.starts_with('-') => {
                    if other.contains('E') && !other.starts_with("--") {
                        extended = true;
                    } else if prog == "rg"
                        && tokens.iter().skip(1).any(|tok| {
                            let s = strip_quotes(tok);
                            !s.starts_with('-')
                                && (is_code_target(s) || is_broad_target(s, extra_blocks))
                        })
                    {
                        return HijackDecision::Block(
                            "error: blocked `rg` on code (use `grep` tool or `agentcode text-search` scoped to one src/ subdir or file)".to_string(),
                        );
                    } else {
                        // Unsupported flag: fall back to normal execution.
                        return HijackDecision::Pass;
                    }
                }
                pos => positional.push(strip_quotes(pos)),
            }
            i += 1;
        }
        if positional.len() == 2 {
            let raw_query = positional[0];
            let target = positional[1];
            if is_broad_target(target, extra_blocks) {
                return HijackDecision::Block(format!(
                    "error: blocked broad search on '{target}' (scope to one src/ subdir or file)"
                ));
            }
            let is_literal = search_mode == "phrase"
                || (!raw_query.is_empty()
                    && raw_query
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | ' ')));
            // Literal/token queries use contains/exact; everything else is
            // routed to agentcode text-search in regex mode.
            let query = if is_literal {
                raw_query.to_string()
            } else {
                search_mode = "regex";
                // GNU BRE alternation (`\|`) becomes ERE `|` for regexr.
                if prog == "grep" && !extended {
                    raw_query.replace("\\|", "|")
                } else {
                    raw_query.to_string()
                }
            };
            // Narrow non-code targets (.md, .json, .toml, docs/, ...) pass through,
            // EXCEPT recursive `grep -r` must never fall through to raw bash.
            if !is_code_target(target) {
                let is_rec = tokens.iter().skip(1).any(|t| {
                    *t == "-r"
                        || *t == "-R"
                        || *t == "--recursive"
                        || (t.starts_with('-')
                            && !t.starts_with("--")
                            && (t.contains('r') || t.contains('R')))
                });
                if is_rec {
                    return HijackDecision::Block(format!(
                        "error: blocked recursive grep on '{target}' (scope to one src/ subdir or file, or use `agentcode text-search`)"
                    ));
                }
                return HijackDecision::Pass;
            }
            return HijackDecision::ToAgentcode {
                path: target.to_string(),
                query,
                mode: search_mode,
                limit,
                locations_only,
            };
        }
        // Any recursive `grep -r` that couldn't be hijacked (e.g. multiple paths,
        // `--include=...` globs, or outside-workspace dirs) must be blocked.
        let is_rec = tokens.iter().skip(1).any(|t| {
            *t == "-r"
                || *t == "-R"
                || *t == "--recursive"
                || (t.starts_with('-')
                    && !t.starts_with("--")
                    && (t.contains('r') || t.contains('R')))
        });
        if prog == "grep" && is_rec {
            return HijackDecision::Block(
                "error: blocked recursive grep (use `grep` tool or `agentcode text-search` scoped to one src/ subdir or file)".to_string(),
            );
        }
        if prog == "rg"
            && positional
                .iter()
                .skip(1)
                .any(|p| is_code_target(p) || is_broad_target(p, extra_blocks))
        {
            return HijackDecision::Block(
                "error: blocked `rg` on code (use `grep` tool or `agentcode text-search` scoped to one src/ subdir or file)".to_string(),
            );
        }
    }

    HijackDecision::Pass
}

/// Quote-aware shell word splitter (keeps quoted multi-word patterns intact).
fn split_shell_words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if in_single {
            if c == '\'' {
                in_single = false;
            } else {
                cur.push(c);
            }
            continue;
        }
        if in_double {
            if c == '"' {
                in_double = false;
            } else if c == '\\' {
                if let Some(&next) = chars.peek() {
                    if matches!(next, '"' | '\\' | '$' | '`') {
                        cur.push(chars.next().unwrap());
                    } else {
                        cur.push(c);
                    }
                } else {
                    cur.push(c);
                }
            } else {
                cur.push(c);
            }
            continue;
        }
        match c {
            '\'' => in_single = true,
            '"' => in_double = true,
            '\\' => {
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            }
            w if w.is_whitespace() => {
                if !cur.is_empty() {
                    out.push(core::mem::take(&mut cur));
                }
            }
            other => cur.push(other),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// AST-backed POSIX/Bash decoder powered by `ps-brush-parser`.
/// Handles typed `IoRedirect`s (so `2>/dev/null` is never confused with `> foo.rs`),
/// pipelines ending in `| head -N` / `| head -n N` (folding `N` into `agentcode --limit`),
/// quoted `sed -n 'a,bp;c,dp'` ranges, and guarantees no `grep`/`rg`/`sed` on `.rs`/`src/`
/// slips past to raw `bash`.
fn decode_with_brush_ast(
    cmd: &str,
    mode: ToolMode,
    extra_blocks: &[String],
) -> Option<HijackDecision> {
    use ps_brush_parser::ast::{
        Command, CommandPrefixOrSuffixItem, IoFileRedirectKind, IoFileRedirectTarget, IoRedirect,
        SimpleCommand,
    };
    use ps_brush_parser::{Parser, ParserOptions};

    let options = ParserOptions::default();
    let mut parser = Parser::new(std::io::Cursor::new(cmd.as_bytes()), &options);
    let program = parser.parse_program().ok()?;
    if program.complete_commands.len() != 1 {
        return None;
    }
    let list = &program.complete_commands[0];
    if list.0.len() != 1 {
        return None;
    }
    let and_or = &list.0[0].0;
    if !and_or.additional.is_empty() {
        return None;
    }
    let pipeline = &and_or.first;
    if pipeline.seq.is_empty() || pipeline.seq.len() > 2 {
        return None;
    }

    let extract_simple = |c: &Command| -> Option<(Vec<String>, Vec<IoRedirect>)> {
        let Command::Simple(SimpleCommand {
            prefix,
            word_or_name,
            suffix,
        }) = c
        else {
            return None;
        };
        let mut words = Vec::new();
        let mut redirects = Vec::new();
        if let Some(p) = prefix {
            for item in &p.0 {
                match item {
                    CommandPrefixOrSuffixItem::IoRedirect(r) => redirects.push(r.clone()),
                    CommandPrefixOrSuffixItem::Word(w) => words.push(unquote_ast_word(&w.value)),
                    CommandPrefixOrSuffixItem::AssignmentWord(_, _)
                    | CommandPrefixOrSuffixItem::ProcessSubstitution(_, _) => {}
                }
            }
        }
        if let Some(w) = word_or_name {
            words.push(unquote_ast_word(&w.value));
        }
        if let Some(s) = suffix {
            for item in &s.0 {
                match item {
                    CommandPrefixOrSuffixItem::IoRedirect(r) => redirects.push(r.clone()),
                    CommandPrefixOrSuffixItem::Word(w) => words.push(unquote_ast_word(&w.value)),
                    CommandPrefixOrSuffixItem::AssignmentWord(_, _)
                    | CommandPrefixOrSuffixItem::ProcessSubstitution(_, _) => {}
                }
            }
        }
        Some((words, redirects))
    };

    let (words, redirects) = extract_simple(&pipeline.seq[0])?;
    if words.is_empty() {
        return None;
    }

    // Check typed redirections on all pipeline stages: block stdout writes to `.rs`.
    let check_rs_write = |reds: &[IoRedirect]| -> bool {
        reds.iter().any(|r| match r {
            IoRedirect::File(fd, kind, IoFileRedirectTarget::Filename(w)) => {
                let is_write = matches!(
                    kind,
                    IoFileRedirectKind::Write
                        | IoFileRedirectKind::Append
                        | IoFileRedirectKind::Clobber
                        | IoFileRedirectKind::ReadAndWrite
                );
                let is_stderr = fd.is_some_and(|f| f == 2);
                is_write && !is_stderr && unquote_ast_word(&w.value).ends_with(".rs")
            }
            IoRedirect::OutputAndError(w, _) => unquote_ast_word(&w.value).ends_with(".rs"),
            _ => false,
        })
    };
    if check_rs_write(&redirects) {
        return Some(HijackDecision::Block(
            "error: blocked shell write to `.rs` file (use `apply_patch` for Rust edits)".to_string(),
        ));
    }

    // If there's a 2nd pipeline stage, check if it's `| head -N` or `| head -n N` (or `tee *.rs`).
    let mut pipe_limit: Option<usize> = None;
    if pipeline.seq.len() == 2 {
        let (w2, r2) = extract_simple(&pipeline.seq[1])?;
        if check_rs_write(&r2) {
            return Some(HijackDecision::Block(
                "error: blocked shell write to `.rs` file (use `apply_patch` for Rust edits)".to_string(),
            ));
        }
        let p2 = w2.first().map(String::as_str).unwrap_or("");
        if p2 == "tee" && w2.iter().skip(1).any(|a| a.ends_with(".rs")) {
            return Some(HijackDecision::Block(
                "error: blocked shell write to `.rs` file (use `apply_patch` for Rust edits)".to_string(),
            ));
        }
        if p2 == "head" {
            if w2.len() == 2 && w2[1].starts_with('-') {
                if let Ok(n) = w2[1][1..].parse::<usize>() {
                    pipe_limit = Some(n.clamp(1, 200));
                }
            } else if w2.len() == 3 && w2[1] == "-n" {
                if let Ok(n) = w2[2].parse::<usize>() {
                    pipe_limit = Some(n.clamp(1, 200));
                }
            }
        }
        if pipe_limit.is_none() {
            // Non-head pipeline: still block grep/rg on code targets.
            let prog = words[0].rsplit('/').next().unwrap_or(&words[0]);
            if matches!(prog, "grep" | "rg")
                && words
                    .iter()
                    .skip(1)
                    .any(|a| !a.starts_with('-') && (is_code_target(a) || is_broad_target(a, extra_blocks)))
            {
                return Some(HijackDecision::Block(format!(
                    "error: blocked `{prog}` on code (use `grep` tool or `agentcode text-search` scoped to one src/ subdir or file)"
                )));
            }
            return Some(HijackDecision::Pass);
        }
    }

    let prog = words[0].rsplit('/').next().unwrap_or(&words[0]);

    // `sed` on `.rs` / code files: single-range `sed -n 'a,bp' file` -> ToRead;
    // multi-range `sed -n 'a,bp;c,dp' file.rs` or `sed -i` -> Block.
    if prog == "sed" {
        if words.iter().skip(1).any(|t| {
            t == "-i" || t.starts_with("-i") || t == "--in-place" || t.starts_with("--in-place=")
        }) {
            return Some(HijackDecision::Block(
                "error: blocked `sed -i` (use `apply_patch` for file edits)".to_string(),
            ));
        }
        if mode == ToolMode::Hijack && words.len() == 4 && words[1] == "-n" {
            if let Some(range) = words[2].strip_suffix('p') {
                if let Some((a, b)) = range.split_once(',') {
                    if let (Ok(start), Ok(end)) = (a.parse::<u64>(), b.parse::<u64>()) {
                        return Some(HijackDecision::ToRead {
                            path: words[3].clone(),
                            start: Some(start.max(1)),
                            end: Some(end.max(start.max(1))),
                        });
                    }
                }
            }
        }
        if words
            .iter()
            .skip(1)
            .any(|a| !a.starts_with('-') && is_code_target(a))
        {
            return Some(HijackDecision::Block(
                "error: blocked `sed` on source code (use `read` for line ranges or `apply_patch` for edits)".to_string(),
            ));
        }
        return None;
    }

    // `grep` / `rg` (including `| head -N`): hijack to `agentcode`, or block if unhijackable on code/broad.
    if matches!(prog, "grep" | "rg") && mode == ToolMode::Hijack {
        let mut search_mode: &'static str = "contains";
        let mut locations_only = false;
        let mut limit: usize = pipe_limit.unwrap_or(80);
        let mut extended = false;
        let mut unsupported = false;
        let mut positional: Vec<&str> = Vec::new();
        let mut i = 1;
        while i < words.len() {
            let t = words[i].as_str();
            match t {
                "-w" | "--word-regexp" => search_mode = "exact",
                "-F" | "--fixed-strings" => search_mode = "phrase",
                "-l" | "--files-with-matches" => locations_only = true,
                "-E" | "--extended-regexp" => extended = true,
                "-m" | "--max-count" => {
                    if let Some(val) = words.get(i + 1).and_then(|v| v.parse::<usize>().ok()) {
                        limit = val.clamp(1, 200);
                        i += 1;
                    }
                }
                "-C" | "-A" | "-B" | "--context" | "--after-context" | "--before-context" => {
                    if words.get(i + 1).is_some_and(|v| v.parse::<usize>().is_ok()) {
                        i += 1;
                    }
                }
                "-n" | "-i" | "-H" | "-r" | "-R" | "-rn" | "-nr" | "-rni" | "-rnE"
                | "--recursive" | "--" => {}
                other if other.starts_with('-') => {
                    if other.contains('E') && !other.starts_with("--") {
                        extended = true;
                    } else {
                        unsupported = true;
                    }
                }
                pos => positional.push(pos),
            }
            i += 1;
        }
        if !unsupported && positional.len() == 2 {
            let raw_query = positional[0];
            let target = positional[1];
            if is_broad_target(target, extra_blocks) {
                return Some(HijackDecision::Block(format!(
                    "error: blocked broad search on '{target}' (scope to one src/ subdir or file)"
                )));
            }
            if is_code_target(target) {
                let is_literal = search_mode == "phrase"
                    || (!raw_query.is_empty()
                        && raw_query
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | ' ')));
                let query = if is_literal {
                    raw_query.to_string()
                } else {
                    search_mode = "regex";
                    if prog == "grep" && !extended {
                        raw_query.replace("\\|", "|")
                    } else {
                        raw_query.to_string()
                    }
                };
                return Some(HijackDecision::ToAgentcode {
                    path: target.to_string(),
                    query,
                    mode: search_mode,
                    limit,
                    locations_only,
                });
            }
        }
        // Any grep/rg targeting code or broad paths that couldn't be hijacked must be blocked.
        let targets_code_or_broad = positional
            .iter()
            .skip(1)
            .any(|p| is_code_target(p) || is_broad_target(p, extra_blocks));
        let is_rec = prog == "rg"
            || words.iter().skip(1).any(|t| {
                t == "-r"
                    || t == "-R"
                    || t == "--recursive"
                    || (t.starts_with('-') && !t.starts_with("--") && (t.contains('r') || t.contains('R')))
            });
        if targets_code_or_broad || (prog == "grep" && is_rec) {
            return Some(HijackDecision::Block(format!(
                "error: blocked `{prog}` on code/broad path (use `grep` tool or `agentcode text-search` scoped to one src/ subdir or file)"
            )));
        }
        return Some(HijackDecision::Pass);
    }

    None
}

fn unquote_ast_word(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if in_single {
            if c == '\'' {
                in_single = false;
            } else {
                out.push(c);
            }
            continue;
        }
        if in_double {
            if c == '"' {
                in_double = false;
            } else if c == '\\' {
                if let Some(&next) = chars.peek() {
                    if matches!(next, '"' | '\\' | '$' | '`') {
                        out.push(chars.next().unwrap());
                    } else {
                        out.push(c);
                    }
                } else {
                    out.push(c);
                }
            } else {
                out.push(c);
            }
            continue;
        }
        match c {
            '\'' => in_single = true,
            '"' => in_double = true,
            '\\' => {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            }
            other => out.push(other),
        }
    }
    out
}
