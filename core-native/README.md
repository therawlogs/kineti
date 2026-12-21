# Kineti Native Gate (`core-native`)

This Cargo workspace contains the single source-available (MIT + NO CLAUDE / MITNC-1.0) Rust crate `kineti-cli` (`1.3.0` candidate; `1.2.0` live), which builds the standalone `kineti` executable.

- Build from source: `cargo build --release --locked --manifest-path core-native/Cargo.toml`
- Run tests: `cargo test --locked --manifest-path core-native/Cargo.toml`
- Documentation: see the root [README.md](../README.md), [CHANGELOG.md](../CHANGELOG.md), and the historical baseline contract in [docs/GATE-0.6.0-CONTRACT.md](../docs/GATE-0.6.0-CONTRACT.md).

Historical multi-crate engine material remains preserved in Git history and [docs/history/pre-0.6.0](../docs/history/pre-0.6.0/README.md).
