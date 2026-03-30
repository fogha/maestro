.PHONY: check test clippy fmt build clean all demo eval install smoke bench start stop restart

# Default: run all checks
all: fmt clippy test

# Format code
fmt:
	cargo fmt --all

# Check formatting without modifying
fmt-check:
	cargo fmt --all --check

# Run clippy with warnings as errors
clippy:
	cargo clippy --all-targets -- -D warnings

# Run all tests
test:
	cargo test

# Build all crates
build:
	cargo build --all

# Build release binaries
release:
	cargo build --release --all

# Install maestrod and maestroctl to ~/.cargo/bin
install:
	cargo install --path crates/maestrod
	cargo install --path crates/maestroctl
	@echo "✅ Installed maestrod and maestroctl"

# Clean build artifacts
clean:
	cargo clean

# Run before committing
pre-commit: fmt clippy test
	@echo "✅ All pre-commit checks passed"

# Check for unwraps in production code (excluding tests and benches)
# Requires ripgrep (rg) which can exclude in-file #[cfg(test)] blocks via glob patterns.
check-unwraps:
	@echo "Checking for .unwrap() in production code..."
	@if command -v rg >/dev/null 2>&1; then \
		! rg "\.unwrap\(\)" \
			--glob '*.rs' \
			--glob '!**/tests/**' \
			--glob '!**/benches/**' \
			--glob '!**/*test*.rs' \
			crates/maestrod/src crates/maestroctl/src crates/maestro-core/src \
			|| (echo "❌ Found .unwrap() in production code" && exit 1); \
	else \
		echo "⚠️  ripgrep (rg) not found — skipping unwrap check"; \
		echo "   Install: brew install ripgrep  (or)  cargo install ripgrep"; \
	fi
	@echo "✅ Unwrap check complete"

# Run the demo (builds, starts daemon, runs eval)
demo:
	bash scripts/demo.sh

# Run eval harness against a running instance
eval:
	bash eval/run.sh

# Smoke test: build release, start daemon, verify basic functionality, stop
smoke:
	bash scripts/smoke.sh

# Run Criterion benchmarks
bench:
	cargo bench -p maestro-core

# ── Daemon lifecycle ─────────────────────────────────────────────────────

CONFIG ?= configs/maestro.example.toml

# Start the daemon (fails cleanly if already running on the port)
start:
	maestrod --config $(CONFIG)

# Kill any running maestrod instance
stop:
	@pkill maestrod 2>/dev/null && echo "✅ maestrod stopped" || echo "ℹ️  maestrod was not running"

# Kill existing daemon then start fresh
restart: stop
	@sleep 0.3
	maestrod --config $(CONFIG)

# Full CI check
ci: fmt-check clippy test check-unwraps
	@echo "✅ All CI checks passed"
