use small_cli::hijack::{decode_bash, HijackDecision, ToolMode};

fn main() {
    let blocks: Vec<String> = Vec::new();
    let mut passed = 0usize;
    let mut failed = 0usize;

    let mut check = |name: &str, cmd: &str, ok: fn(&HijackDecision) -> bool| {
        let got = decode_bash(cmd, ToolMode::Hijack, &blocks);
        if ok(&got) {
            passed += 1;
        } else {
            eprintln!("FAIL {name}: cmd={cmd:?} got={got:?}");
            failed += 1;
        }
    };

    check(
        "piped-grep-head-folds-limit",
        r#"grep -n "Operation::Compare" opt/machine/src/gpu/apple9_compute.rs | head -40"#,
        |d| matches!(d, HijackDecision::ToAgentcode { limit: 40, .. }),
    );
    check(
        "piped-grep-context-head",
        r#"grep -n "fn validated" -A 40 src/schedule_model.rs | head -60"#,
        |d| matches!(d, HijackDecision::ToAgentcode { limit: 60, .. }),
    );
    check(
        "rg-context-hijack",
        r#"rg -n -C 8 'distinct_roots_with|fn distinct_roots_with' opt/loopir/src/analysis/alias.rs"#,
        |d| matches!(d, HijackDecision::ToAgentcode { mode: "regex", .. }),
    );
    check(
        "sed-single-range-to-read",
        r#"sed -n '6540,6720p' opt/loopir/src/transforms/entry_guard.rs 2>/dev/null"#,
        |d| matches!(d, HijackDecision::ToRead { start: Some(6540), end: Some(6720), .. }),
    );
    check(
        "sed-multi-range-rs-blocked",
        r#"sed -n '11440,11520p;11630,11700p' opt/machine/src/gpu/apple9_compute.rs"#,
        |d| matches!(d, HijackDecision::Block(_)),
    );
    check(
        "git-log-stderr-redirect-passes",
        r#"git log --oneline -S scaled_q4_nibble -- opt/machine/src/gpu/apple9_compute.rs 2>/dev/null"#,
        |d| matches!(d, HijackDecision::Pass),
    );
    check(
        "stdout-redirect-to-rs-blocked",
        r#"echo "fn main() {}" > src/foo.rs"#,
        |d| matches!(d, HijackDecision::Block(_)),
    );
    check(
        "tee-to-rs-blocked",
        r#"echo "fn main() {}" | tee src/foo.rs"#,
        |d| matches!(d, HijackDecision::Block(_)),
    );
    check(
        "grep-multi-rs-blocked",
        r#"grep -n "foo" src/a.rs src/b.rs"#,
        |d| matches!(d, HijackDecision::Block(_)),
    );
    check(
        "rg-loopir-passes",
        r#"rg -n 'm204\b' trap-49-op1109.loopir"#,
        |d| matches!(d, HijackDecision::Pass),
    );
    check(
        "grep-quoted-spaces-hijack",
        r#"grep -n "pub fn\|pub struct LiveInterval" opt/machine/src/a.rs"#,
        |d| matches!(d, HijackDecision::ToAgentcode { mode: "regex", .. }),
    );
    check(
        "recursive-grep-gemini-blocked",
        r#"grep -rln "mv_q4g64_rows" /tmp/somewhere"#,
        |d| matches!(d, HijackDecision::Block(_)),
    );
    check(
        "secret-dotenv-blocked",
        r#"cat .env"#,
        |d| matches!(d, HijackDecision::Block(m) if m.contains("agent-secrets-cli")),
    );
    check(
        "secret-bare-env-blocked",
        r#"env"#,
        |d| matches!(d, HijackDecision::Block(m) if m.contains("agent-secrets-cli")),
    );
    check(
        "agent-secrets-cli-allowed",
        r#"agent-secrets-cli status"#,
        |d| matches!(d, HijackDecision::Pass),
    );

    let total = passed + failed;
    if failed == 0 {
        println!("PASS: {passed}/{total} hijack AST cases passed");
    } else {
        eprintln!("FAIL: {failed}/{total} failed");
        std::process::exit(1);
    }

    if let Ok(home) = std::env::var("HOME") {
        let log_path = format!("{home}/.local/state/small-cli/tools.jsonl");
        if let Ok(raw) = std::fs::read_to_string(&log_path) {
            let opts = ps_brush_parser::ParserOptions::default();
            let mut total_bash = 0usize;
            let mut parsed_ok = 0usize;
            let mut parse_err = 0usize;
            for line in raw.lines() {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
                    continue;
                };
                if v.get("tool").and_then(|x| x.as_str()) != Some("bash") {
                    continue;
                }
                let Some(cmd) = v.get("summary").and_then(|x| x.as_str()) else {
                    continue;
                };
                // Skip entries truncated at 120 chars in tools.jsonl
                if cmd.chars().count() >= 120 {
                    continue;
                }
                total_bash += 1;
                let mut p = ps_brush_parser::Parser::new(std::io::Cursor::new(cmd.as_bytes()), &opts);
                match p.parse_program() {
                    Ok(_) => parsed_ok += 1,
                    Err(e) => {
                        parse_err += 1;
                        eprintln!("PARSE ERR: {e} | cmd={cmd:?}");
                    }
                }
            }
            println!("LOG AUDIT (untruncated bash in tools.jsonl): {parsed_ok}/{total_bash} parsed ok, {parse_err} errors");
        }
    }
}
