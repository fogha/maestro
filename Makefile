.PHONY: check test clippy fmt build clean all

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

# Clean build artifacts
clean:
	cargo clean

# Run before committing
pre-commit: fmt clippy test
	@echo "✅ All pre-commit checks passed"

# Check for unwraps in production code (excluding tests)
check-unwraps:
	@echo "Checking for .unwrap() in production code..."
	@if command -v rg >/dev/null 2>&1; then \
		! rg "\.unwrap\(\)" \
			--glob '*.rs' \
			--glob '!**/tests/**' \
			--glob '!**/*test*.rs' \
			crates/maestrod/src crates/maestroctl/src crates/maestro-core/src \
			|| (echo "❌ Found .unwrap() in production code" && exit 1); \
	else \
		echo "⚠️  ripgrep not found, skipping unwrap check (install with: cargo install ripgrep)"; \
	fi
	@echo "✅ Unwrap check complete"

# Full CI check
ci: fmt-check clippy test check-unwraps
	@echo "✅ All CI checks passed"
