# AGENTS.md for dsh-gpui-client-poc

## Global Settings

- Common rules are inherited from `~/.agents/AGENTS.md`.
- This file records project-specific deltas only; if a rule here conflicts
  with global rules, this file takes precedence.
- The project TODO source of truth is [todo.md](todo.md).

## Overview

`dsh-gpui-client-poc` is a GPUI-native chat client PoC for DeepSeek Harness
(DSH), connecting to `dsh --profile acp` over ACP (Agent Client Protocol) and
integrating `cordis-rs` runtime fibers.

## Entrypoints and Layout

- `Cargo.toml` / `rust-toolchain.toml`: Rust 2024 crate (`rust-version =
  "1.100.1"`), pinned `gpui = "=0.3.0"`, `gpui_platform = "=0.3.0"`,
  `libc = "=0.2.189"`, and `cordis-rs` Git tag.
- `src/main.rs`: Primary GPUI 2-pane client shell binary.
- `src/acp_launch.rs`: ACP process launch, stdio framing, and secret
  redaction helpers.
- `src/bin/`: Probe and demo binaries (`acp_*`, `cordis_*`).
- `scripts/smoke-gui.sh`: Wayland GUI smoke capture helper (`spectacle`).
- `.cargo/audit.toml`: `cargo-audit` allowlist for known GPUI transitive
  advisories.
- `fixtures/`, `investigation/`, `cross-review/`: Test fixtures and notes.

## Development and Verification

```bash
cargo fmt --check
cargo clippy --all-targets --locked -- \
  -D warnings -D clippy::undocumented_unsafe_blocks
cargo test --locked
cargo build --bins --locked
bash -n scripts/smoke-gui.sh
```

## Project Conventions and Constraints

- Keep `Cargo.lock` stable: do not run `cargo update` casually, because
  `libc` / `xattr` (`ENOATTR`) and `gpui` transitive constraints can break
  builds. Always verify with `cargo check --locked` and `cargo test --locked`.
- Do not disable `cargo audit`: manage accepted transitive advisories in
  `.cargo/audit.toml` with rationale and re-evaluate on dependency upgrades.
- Undocumented `unsafe` blocks are denied in CI clippy.
- For GUI verification on Kubuntu / Wayland, use `scripts/smoke-gui.sh` and
  inspect captured screenshots rather than `xwininfo` or `kdotool`.

## CI Delegation

`.github/workflows/ci.yml` delegates to the SHA-pinned
`Seduce0068/workflows` `rust-gates.yml` workflow with `rust_toolchain:
"1.100.1"`, `locked: true`, `timeout_minutes: 30`, `audit: true`, and
`bash -n scripts/smoke-gui.sh` in `extra_gates`.
