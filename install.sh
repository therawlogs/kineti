#!/bin/sh
printf "%s\n" "Build Kineti 1.4.0 from source with 'cargo build --release --locked --manifest-path core-native/Cargo.toml', or install live 1.4.0 via 'cargo install kineti-cli --version =1.4.0 --locked', 'npm install -g kineti@1.4.0', './scripts/install.sh' (Linux/macOS), or './scripts/install.ps1' (Windows x64). Then preview: kineti setup --goal <explicit-goal>."
exit 2
