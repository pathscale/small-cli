# small-cli

An ultra-lean, low-token headless coding subagent CLI written in house-style Rust (`#![no_std]` + `alloc` core built on `ekostd`, `nagoya`, `nago-http`, `nago-rustls`, and `ps-rustcrypto`).

## Why `small-cli`?

Interactive TUI coding agents often carry a 10K to 15K token fixed overhead per turn (large system prompts, 20+ tool schemas, auto-loaded repo instruction files, and unpruned tool history), causing multi-step subagent tasks to balloon past 1M to 4M cumulative tokens.

`small-cli` is designed from the ground up for headless coding subagents:

- **~650 to 900 token Turn-1 base** (compact subagent prompt + 4 focused tools: `read`, `bash`, `apply_patch`, `grep`).
- **Automatic stale tool-output pruning** (`--prune-keep N`, default 6): recent tool results stay verbatim; older outputs > 600 bytes are replaced with compact stubs so context never snowballs quadratically.
- **Native DeepSeek thinking-mode support**: preserves `reasoning_content` across multi-turn tool calls on DeepSeek / Kimi endpoints, and supports `--reasoning-effort none` to disable thinking on mechanical refactors.
- **Built-in token & cost tracing**: prints a compact `[small-trace]` summary on stderr on every run, with optional `--trace-tokens` per-step stderr logging and `--trace-jsonl <path>`.
- **Zero heavyweight runtime dependencies**: no `tokio`, no `reqwest`, no `openssl`, no embedded web server.

## Installation

### From crates.io (recommended)

```sh
cargo install small-cli
```

This installs the `small-cli` binary to `~/.cargo/bin/small-cli`.

### From GitHub

```sh
cargo install --git https://github.com/pathscale/small-cli small-cli
```

### From source

```sh
git clone https://github.com/pathscale/small-cli
cd small-cli
cargo build --release
cp target/release/small-cli ~/.local/bin/small-cli
```

## Usage

Set an API key via environment variable (`DEEPSEEK_API_KEY`, `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `SUBCONSCIOUS_API_KEY`, or `SMALL_API_KEY`) or in `~/.config/small-cli/auth.json`:

```json
{
  "deepseek": { "api_key": "sk-..." }
}
```

Run a headless subagent task:

```sh
small-cli -m deepseek/deepseek-flash \
  --cwd /path/to/repo \
  --reasoning-effort none \
  --trace-tokens \
  "Migrate foo.rs into bar/foo.rs and verify compilation."
```

Watch live provider balances (DeepSeek + Subconscious, auto-refreshed every 10 minutes or on demand with `r`), token usage, KV cache hit rates, and recent runs (refreshed every 2s):

```sh
small-cli          # launches TUI automatically when run on a TTY
small-cli tui      # explicit TUI mode (--balance-secs 600 default)
small-cli balance  # one-shot balance printout
```

## Credits & License

- Inspired by the CLI workflow, provider conventions, and `apply_patch` ergonomics of [blankeos/crabcode](https://github.com/blankeos/crabcode) (MIT License) and the usage/quota telemetry of [subconscious-systems/subconscious](https://github.com/subconscious-systems/subconscious).
- Built using PathScale's `no_std` networking and runtime stack (`ekostd`, `nagoya`, `nago-http`, `nago-rustls`, `ps-rustcrypto`), following the house-style architecture of [pathscale/agy-swap-rs](https://github.com/pathscale/agy-swap-rs) and [pathscale/agencyproxy](https://github.com/pathscale/agencyproxy).
- Dual-licensed under MIT OR Apache-2.0 (`LICENSE-MIT`, `LICENSE-APACHE`).
