# Task runner. `just` lists the recipes. `just check` is what a commit must pass.
# Homebrew's rustup is keg-only, so each recipe puts the toolchain shims on PATH.

set shell := ["zsh", "-euo", "pipefail", "-c"]
export PATH := "/opt/homebrew/opt/rustup/bin:" + env("PATH")

prefix := env("PREFIX", env("HOME") + "/.local")
# The build profile of the test runs: schnattr tests the release build, as it runs.
test_profile := "--release"

# Everything a commit must pass: formatting, lints, tests, docs, dependency policy.
default: check

# Format in place.
fmt:
    cargo fmt

# Formatting as a check (no changes).
fmt-check:
    cargo fmt --check

# The lint table lives in Cargo.toml. `CARGO_BUILD_WARNINGS=deny` changes no compiler flag, so
# rust-analyzer and the gate share their artifacts.
# Clippy over all targets, every warning an error through `CARGO_BUILD_WARNINGS=deny`.
lint:
    CARGO_BUILD_WARNINGS=deny cargo clippy --release --all-targets

# Apply the lint and formatting fixes clippy and rustfmt can do on their own.
fix:
    cargo clippy --release --all-targets --fix --allow-dirty --allow-staged
    cargo fmt

# Tests through nextest (one process per test, better output). Without nextest, `cargo test` runs.
test *ARGS:
    if command -v cargo-nextest >/dev/null; then CARGO_BUILD_WARNINGS=deny cargo nextest run --release {{ ARGS }}; else CARGO_BUILD_WARNINGS=deny cargo test --release {{ ARGS }}; fi

# Re-render the insta snapshots (src/tui/tests/snapshots) and accept them.
snapshots:
    INSTA_UPDATE=always CARGO_BUILD_WARNINGS=deny cargo test --release

# Line coverage summary (needs cargo-llvm-cov: `brew install cargo-llvm-cov`). Through nextest, like
# `just test`: one process per test, so a test that installs the global log subscriber cannot
# hide the debug lines that another test captures.
coverage:
    if command -v cargo-nextest >/dev/null; then CARGO_BUILD_WARNINGS=deny cargo llvm-cov nextest --release --summary-only; else CARGO_BUILD_WARNINGS=deny cargo llvm-cov --release --summary-only; fi

# rustdoc over the whole crate, warnings fatal (broken links, bad code blocks).
doc:
    RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --document-private-items

# Licenses, advisories, duplicate versions and sources, see deny.toml.
deny:
    cargo deny check

# What `cargo update` will change.
outdated:
    cargo update --dry-run --verbose 2>&1 | grep -E '^\s*(Updating|Unchanged)' || true

# The full gate.
check: fmt-check lint audit doc deny

# The checks outside cargo, one text in every repository: the TOML format, the justfile format,
# the spelling, the unused dev-dependencies, the shell scripts when the repository has some, and
# every test with the orphan snapshots when the repository uses insta. The tools come from the
# Brewfile of the dotfiles: taplo, typos-cli, cargo-shear, shellcheck, shfmt, cargo-insta. Part of
# `check`, in place of `test` when the repository uses insta, so the suite runs once.
audit:
    taplo fmt --check
    just --fmt --check --unstable
    typos
    cargo shear
    scripts=$(git ls-files '*.sh' | while read -r f; do if [ -f "$f" ]; then print -r -- "$f"; fi; done); if [ -n "$scripts" ]; then shellcheck -S warning ${=scripts}; shfmt -d -i 2 ${=scripts}; fi
    if grep -q '^insta' Cargo.toml; then CARGO_BUILD_WARNINGS=deny cargo insta test {{ test_profile }} --test-runner nextest --all-targets --unreferenced=reject; fi

# Optimized build (needs protoc: `brew install protobuf`).
build:
    cargo build --release

# Build and start the TUI (it starts or replaces the daemon as needed).
run: build
    ./target/release/schnattr

# Install into a prefix (default ~/.local): bin/schnattr. `-p` keeps the mtime, so the copy and
# target/release count as the same build, and neither replaces the daemon of the other.
install: build
    install -d "{{ prefix }}/bin"
    install -p -m 755 target/release/schnattr "{{ prefix }}/bin/schnattr"

# Remove what `just install` put into the prefix.
uninstall:
    rm -f "{{ prefix }}/bin/schnattr"

# Stop the daemon by hand.
daemon-stop:
    ./target/release/schnattr daemon stop

# Health check of config, stores, permissions and the daemon.
doctor:
    ./target/release/schnattr doctor

# Follow the daemon log.
log:
    tail -f "$HOME/Library/Application Support/schnattr/daemon.log"
