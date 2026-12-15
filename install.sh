#!/bin/sh
printf "%s\n" "Install Kineti 1.2.0 via 'cargo install kineti-cli --version =1.2.0 --locked', 'npm install -g kineti@1.2.0', './scripts/install.sh', or build from source with 'cargo build --release --locked --manifest-path core-native/Cargo.toml'. Then preview: kineti setup --goal <explicit-goal>."
exit 2
