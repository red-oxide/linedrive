# SPDX-FileCopyrightText: 2026 Chris Palmer <chris@red-oxide.org>
# SPDX-License-Identifier: GPL-3.0-only

set dotenv-load := false

tack := "nix run github:manic-systems/tack/v2.0.0 --"

# Tools come from the dev shell: directly inside it, through `nix develop` otherwise.
dev := if env("IN_NIX_SHELL", "") == "" { "nix develop --command " } else { "" }

# List available recipes
default:
    @just --list

# Build everything with Cargo
build:
    {{ dev }}cargo build --workspace

# Run the tests
test:
    {{ dev }}cargo test --workspace

# Lint with Clippy, warnings as errors (as CI does)
lint:
    {{ dev }}cargo clippy --workspace --all-targets -- -D warnings

# Check advisories, licenses, duplicate crates and sources
deny:
    {{ dev }}cargo deny check

# Run the daemon with a local config (see contrib/linedrive.toml)
daemon config="linedrive.toml":
    {{ dev }}cargo run -p linedrived -- --config {{ config }}

# Run the client, e.g. `just client --socket ./linedrive.sock status`
client *args:
    {{ dev }}cargo run -q -p linedrive -- {{ args }}

# Rebuild data/discs.tsv from TheDiscDb
update-discs:
    {{ dev }}contrib/update-discs.sh

# Run the flake checks: package, Clippy, the NixOS VM test, reuse lint
check:
    nix flake check

# Format Rust, Nix and the other configured files
fmt:
    nix fmt

# Update every tack pin (.tack/pins.toml)
update:
    {{ tack }} update

# Everything CI checks
verify: lint test deny check
