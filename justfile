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

# Run the TUI with the deterministic provider
run *args:
    ./target/debug/intron --provider mock {{args}}

# One prompt against the mock provider
say prompt:
    cargo run -q -p intron -- --provider mock -p "{{ prompt }}"

# Capture a screenshot with VHS; the tape lives in screenshots/
shot tape="screenshots/chat.tape":
    vhs {{ tape }}

# Capture the text screen from tmux
capture:
    ./scripts/tmux-capture.sh

# Run every CI check locally
ci: fmt-check lint test build
    @echo "All CI checks passed!"

# Clean build artifacts
clean:
    cargo clean
