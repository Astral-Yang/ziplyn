# Contributing to Ziplyn

Thanks for contributing to Ziplyn! Ziplyn is a native Rust desktop archive manager built on [**Ziplark**](https://github.com/zhitongblog/ziplark)'s shared archive engine (`ziplark-core`) and [**CPUI**](https://github.com/DEEIX-AI/cpui).

## Architecture

One archive core, three focused frontends:

- `crates/ziplark-core` — Archive format codecs, safety guards (`DestGuard`, `ExtractLimits`, reparse point & device-name checks), and OS context menu registration (`shell`). **Zero GUI dependencies allowed.**
- `crates/ziplyn-desktop` — Pure-Rust CPUI native desktop application (`ziplyn`). All `ziplark-core` work runs off the UI thread via `TaskRunner` (`mpsc` + `cpui::Waker`).
- `crates/ziplark-cli` — Scriptable CLI tool (`ziplark`).
- `crates/ziplark-mcp` — Model Context Protocol server (`ziplark-mcp`).

## Build & Test

```bash
cargo fmt -p ziplyn-desktop -- --check
cargo clippy -p ziplyn-desktop --all-targets --no-deps -- -D warnings
cargo test -p ziplark-core -p ziplark-cli -p ziplark-mcp -p ziplyn-desktop
cargo run -p ziplyn-desktop
```

See [`AGENTS.md`](AGENTS.md) for architecture invariants, WSL2 development notes, and licensing boundaries.

## Adding a Format

1. Add a `Format` variant + `label`/`extension`/`can_create` in `crates/ziplark-core/src/model.rs`.
2. Add magic-byte detection in `crates/ziplark-core/src/detect.rs`.
3. Implement extraction/listing through `DestGuard` and `ExtractBudget` in `crates/ziplark-core/src/formats/`.
4. Add round-trip and safety tests in `crates/ziplark-core/tests/`.
5. Reflect the extension in `crates/ziplyn-desktop/src/ui/mod.rs` and packaging manifests under `packaging/`.

## License

By contributing, you agree your contributions are licensed under the MIT License ([`LICENSE`](LICENSE)).
