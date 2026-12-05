# Default recipe: list available commands
default:
    @just --list

# Format all code (Rust + Nix + Markdown + shell)
fmt:
    treefmt

# Check formatting
fmt-check:
    treefmt --fail-on-change --no-cache

# Run clippy
lint:
    cargo clippy --workspace --all-targets --all-features -- -D warnings

# Run the test suite
test:
    cargo test --workspace --all-features

# Build the workspace
build:
    cargo build --workspace

# Run the TUI with the mock provider
mock *args:
    ./target/debug/intron --provider mock {{args}}

# Run the TUI with the default provider
run *args:
    ./target/debug/intron {{args}}

# One prompt against the mock provider
say prompt:
    cargo run -q -p intron -- --provider mock -p "{{ prompt }}"

# Record a VHS tape and extract its last frame to PNG
shot tape="screenshots/chat.tape" out="/tmp/intron-capture":
    ./scripts/shot.sh {{ tape }} {{ out }}

# Capture the text screen from tmux
capture:
    ./scripts/tmux-capture.sh

# Run every CI check locally
ci: fmt-check lint test build
    @echo "All CI checks passed!"

# Clean build artifacts
clean:
    cargo clean

# Smoke-test the real provider. Needs `intron auth login` first.
live-check:
    #!/usr/bin/env bash
    set -euo pipefail
    ./target/debug/intron models | head -3
    ./target/debug/intron auth list
    ./target/debug/intron -p "Reply with exactly: pong" --model opencode-go/glm-5.3
    ./target/debug/intron -p "Use the bash tool to run: echo intron-live-ok. Then say what it printed." \
        --model opencode-go/glm-5.3
