.DEFAULT_GOAL := help
.PHONY: help check test test-rust test-ui test-ui-watch lint lint-rust lint-ui fmt fmt-check build build-rust build-ui build-node build-app build-app-debug

# ── Everything a change should pass ─────────────────────────────────────────
check: fmt-check lint test ## Formatting, lints and tests, Rust and UI

# ── Tests ───────────────────────────────────────────────────────────────────
test: test-rust test-ui ## Run all tests (Rust + UI)
test-rust: ## Rust tests; also compiles the desktop crate
	cargo test --workspace
test-ui: ## UI tests (vitest)
	cd ui && npx vitest run
test-ui-watch: ## UI tests in watch mode
	cd ui && npx vitest

# ── Lint and format ─────────────────────────────────────────────────────────
lint: lint-rust lint-ui ## Clippy and TypeScript check
lint-rust: ## Clippy on both crates; warnings fail the build
	cargo clippy --workspace --all-targets -- -D warnings
lint-ui: ## TypeScript type check
	cd ui && npx tsc --noEmit
fmt: ## Format all Rust code
	cargo fmt --all
fmt-check: ## Fail if any Rust code is not formatted
	cargo fmt --all --check

# ── Build ───────────────────────────────────────────────────────────────────
build: build-rust build-ui ## Build everything
build-rust: ## Build the CLI and the desktop crate
	cargo build --workspace
build-ui: ## Build the frontend
	cd ui && npm run build
build-node: ## videocalls-node: bootstrap, DHT server and relay (see deploy/README.md)
	cargo build --release --bin videocalls-node
build-app: ## Desktop application installer
	cd ui && npm run tauri:build
build-app-debug: ## Standalone debug build of the desktop app (target/debug/videocalls-app), no dev server needed
	cd ui && npm run tauri -- build --debug --no-bundle

# ── Help ────────────────────────────────────────────────────────────────────
help: ## Show this help
	@grep -E '^[a-zA-Z_-]+:.*?## .*$$' $(MAKEFILE_LIST) | sort | awk 'BEGIN {FS = ":.*?## "}; {printf "\033[36m%-16s\033[0m %s\n", $$1, $$2}'
