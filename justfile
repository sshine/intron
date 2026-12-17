
_default:
    @just --list --unsorted

# Format all code (Rust + Nix + Markdown + shell)
[group('quality')]
fmt:
    treefmt

# Check formatting
[group('quality')]
fmt-check:
    treefmt --fail-on-change --no-cache

# Run clippy
[group('quality')]
lint:
    cargo clippy --workspace --all-targets --all-features -- -D warnings

# Run the test suite
[group('quality')]
test:
    cargo test --workspace --all-features

# Run every CI check locally
[group('quality')]
ci: fmt-check lint test build
    @echo "All CI checks passed!"

# Build the workspace
[group('build')]
build:
    cargo build --workspace

# Clean build artifacts
[group('build')]
clean:
    cargo clean

# Run the TUI with the mock provider
[group('run')]
mock *args:
    ./target/debug/intron --provider mock {{args}}

# Run the TUI with the default provider
[group('run')]
run *args:
    ./target/debug/intron {{args}}

# One prompt against the mock provider
[group('run')]
say prompt:
    cargo run -q -p intron -- --provider mock -p "{{ prompt }}"

# Record a VHS tape and extract its last frame to PNG
[group('capture')]
shot tape="screenshots/chat.tape" out="/tmp/intron-capture":
    ./scripts/shot.sh {{ tape }} {{ out }}

# Capture the text screen from tmux
[group('capture')]
capture:
    ./scripts/tmux-capture.sh

# Smoke-test the real provider. Needs `intron auth login` first.
[group('verify')]
live-check:
    #!/usr/bin/env bash
    set -euo pipefail
    ./target/debug/intron models | head -3
    ./target/debug/intron auth list
    ./target/debug/intron -p "Reply with exactly: pong" --model opencode-go/glm-5.3
    ./target/debug/intron -p "Use the bash tool to run: echo intron-live-ok. Then say what it printed." \
        --model opencode-go/glm-5.3
