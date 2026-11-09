# Task runner. `just` lists the recipes; `just check` is what a commit has to pass.
# Homebrew's rustup is keg-only, so the toolchain shims are put on PATH here.

set shell := ["zsh", "-euo", "pipefail", "-c"]
export PATH := "/opt/homebrew/opt/rustup/bin:" + env("PATH")

# turbojpeg-sys links Homebrew's libjpeg-turbo (static) instead of building it with cmake.
export TURBOJPEG_SOURCE      := env("TURBOJPEG_SOURCE", "explicit")
export TURBOJPEG_LIB_DIR     := env("TURBOJPEG_LIB_DIR", "/opt/homebrew/opt/jpeg-turbo/lib")
export TURBOJPEG_INCLUDE_DIR := env("TURBOJPEG_INCLUDE_DIR", "/opt/homebrew/opt/jpeg-turbo/include")

prefix := env("PREFIX", env("HOME") + "/.local")

# Everything a commit must pass: formatting, lints, tests, docs, dependency policy.
default: check

# Format in place.
fmt:
    cargo fmt

# Formatting as a check (no changes).
fmt-check:
    cargo fmt --check

# Clippy over all targets; every warning is an error here, the lint table lives in Cargo.toml.
lint:
    cargo clippy --release --all-targets -- -D warnings

# Apply the lint and formatting fixes clippy and rustfmt can do on their own.
fix:
    cargo clippy --release --all-targets --fix --allow-dirty --allow-staged
    cargo fmt

# Tests through nextest (one process per test, better output); falls back to `cargo test`.
test *ARGS:
    if command -v cargo-nextest >/dev/null; then cargo nextest run --release {{ARGS}}; else cargo test --release {{ARGS}}; fi

# Re-render the insta snapshots (src/tui/tests/snapshots) and accept them.
snapshots:
    INSTA_UPDATE=always cargo test --release

# Line coverage summary (needs cargo-llvm-cov: `brew install cargo-llvm-cov`). Through nextest, like
# `just test`: one process per test, so a test that installs the global log subscriber cannot
# hide the debug lines that another test captures.
coverage:
    if command -v cargo-nextest >/dev/null; then cargo llvm-cov nextest --release --summary-only; else cargo llvm-cov --release --summary-only; fi

# rustdoc over the whole crate, warnings fatal (broken links, bad code blocks).
doc:
    RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --document-private-items

# Licenses, advisories, duplicate versions and sources, see deny.toml.
deny:
    cargo deny check

# What `cargo update` would change.
outdated:
    cargo update --dry-run --verbose 2>&1 | grep -E '^\s*(Updating|Unchanged)' || true

# The full gate.
check: fmt-check lint test doc deny

# Optimized build (needs protoc: `brew install protobuf`).
build:
    cargo build --release

# Build and start the TUI (it starts or replaces the daemon as needed).
run: build
    ./target/release/schnattr

# Install into a prefix (default ~/.local): bin/schnattr. `-p` keeps the mtime, so the copy and
# target/release count as the same build, and neither replaces the daemon of the other.
install: build
    install -d "{{prefix}}/bin"
    install -p -m 755 target/release/schnattr "{{prefix}}/bin/schnattr"

# Remove what `just install` put into the prefix.
uninstall:
    rm -f "{{prefix}}/bin/schnattr"

# Stop the daemon by hand.
daemon-stop:
    ./target/release/schnattr daemon stop

# Health check of config, stores, permissions and the daemon.
doctor:
    ./target/release/schnattr doctor

# Follow the daemon log.
log:
    tail -f "$HOME/Library/Application Support/schnattr/daemon.log"

# Install the git pre-commit hook (fmt + clippy on every commit).
hooks:
    git config core.hooksPath .githooks
    @echo "pre-commit hook active; 'git config --unset core.hooksPath' turns it off"

# ---------------------------------------------------------------------------------------------
# The shared screen frame (docs/frame-refactor.md, "The sync"). src/tui/frame/ here is the master
# copy, and <target>/src/tui/frame/ in the other project is a copy. Change the frame only in the
# master copy, then run `just frame-sync`. Only the copy has SOURCE: one `<sha256>  <path>` line
# per file, sorted, so `shasum -a 256 -c SOURCE` in the copy reads it. The master copy must not
# have a SOURCE. Neither recipe changes the git state of either project.

# The sha256 lines of the .rs files below the current directory, in the format of SOURCE.
frame_sums := "find . -type f -name '*.rs' | sed 's|^\\./||' | LC_ALL=C sort | xargs shasum -a 256"

# Mirror the .rs files of the frame into the copy (a file that the master copy no longer has goes,
# SOURCE stays), write SOURCE, then `cargo fmt --check` in both projects and clippy in the target.
# A file that did not change keeps its mtime. When the .rs files of the copy differ from its
# SOURCE, the copy has edits of its own: the sync refuses and lists them, and FRAME_SYNC_FORCE=1
# drops them. FRAME_SYNC_SKIP_CARGO=1 skips the cargo steps, for a target that is not a crate.
frame-sync target="../youtr":
    #!/bin/sh
    set -eu
    target={{quote(target)}}
    master=src/tui/frame
    copy="$target/src/tui/frame"
    [ ! -e "$master/SOURCE" ] || { echo "frame-sync: $master/SOURCE must not exist in the master copy" >&2; exit 1; }
    [ -d "$target/src/tui" ] || { echo "frame-sync: $target/src/tui does not exist; give the root of the other project" >&2; exit 1; }
    if [ -f "$copy/SOURCE" ] && [ "${FRAME_SYNC_FORCE:-}" != 1 ]; then
        edited=$( (cd "$copy" && {{frame_sums}}) | sort - "$copy/SOURCE" | uniq -u | cut -c67- | LC_ALL=C sort -u)
        [ -z "$edited" ] || { printf '%s\n' "frame-sync: these files of the copy differ from its SOURCE; port the edits to the master copy, or run with FRAME_SYNC_FORCE=1 to drop them:" "$edited" | sed '2,$s/^/  /' >&2; exit 1; }
    fi
    mkdir -p "$copy"
    (cd "$master" && find . -type f -name '*.rs' | sed 's|^\./||' | LC_ALL=C sort) | while read -r file; do
        cmp -s "$master/$file" "$copy/$file" && continue
        mkdir -p "$(dirname "$copy/$file")"
        cp "$master/$file" "$copy/$file"
        echo "frame-sync: copied $file"
    done
    (cd "$copy" && find . -type f ! -path ./SOURCE | sed 's|^\./||' | LC_ALL=C sort) | while read -r file; do
        [ -f "$master/$file" ] && [ "${file%.rs}" != "$file" ] && continue
        rm "$copy/$file"
        echo "frame-sync: removed $file"
    done
    find "$copy" -mindepth 1 -type d -empty -delete
    (cd "$copy" && {{frame_sums}}) > "$copy/SOURCE.new"
    if cmp -s "$copy/SOURCE.new" "$copy/SOURCE"; then rm "$copy/SOURCE.new"; else mv "$copy/SOURCE.new" "$copy/SOURCE" && echo "frame-sync: wrote SOURCE"; fi
    if [ "${FRAME_SYNC_SKIP_CARGO:-}" = 1 ]; then echo "frame-sync: cargo steps skipped (FRAME_SYNC_SKIP_CARGO=1)"; exit 0; fi
    name=$(basename "$(cd "$target" && pwd)")
    failed=""
    cargo fmt --check || failed="$failed\n  schnattr: cargo fmt --check"
    (cd "$target" && cargo fmt --check) || failed="$failed\n  $name: cargo fmt --check"
    (cd "$target" && cargo clippy --all-targets -- -D warnings) || failed="$failed\n  $name: cargo clippy"
    [ -z "$failed" ] || { printf '%b\n' "frame-sync: the copy is in place, but these steps failed:$failed" >&2; exit 1; }
    echo "frame-sync: $copy matches the master copy"

# Compare the frame with the copy: the .rs files of the master copy are all the files of the copy
# (SOURCE aside), with the same bytes, and SOURCE matches the files of the copy. The file set is
# the one that `frame-sync` mirrors. Lists each difference and fails on one.
frame-check target="../youtr":
    #!/bin/sh
    set -eu
    target={{quote(target)}}
    master=src/tui/frame
    copy="$target/src/tui/frame"
    [ -d "$copy" ] || { echo "frame-check: $copy does not exist; run 'just frame-sync' first" >&2; exit 1; }
    scratch=$(mktemp -d)
    trap 'rm -rf "$scratch"' EXIT
    (cd "$master" && find . -type f -name '*.rs' | sed 's|^\./||' | LC_ALL=C sort) > "$scratch/master"
    (cd "$copy" && find . -type f ! -path ./SOURCE | sed 's|^\./||' | LC_ALL=C sort) > "$scratch/copy"
    {
        comm -23 "$scratch/master" "$scratch/copy" | sed 's|^|  only in the master copy: |'
        comm -13 "$scratch/master" "$scratch/copy" | sed 's|^|  only in the copy: |'
        comm -12 "$scratch/master" "$scratch/copy" | while read -r file; do
            cmp -s "$master/$file" "$copy/$file" || echo "  differs: $file"
        done
        [ ! -e "$master/SOURCE" ] || echo "  SOURCE exists in the master copy"
    } > "$scratch/differences"
    (cd "$copy" && {{frame_sums}}) > "$scratch/sums"
    cmp -s "$scratch/sums" "$copy/SOURCE" 2>/dev/null || echo "  SOURCE does not match the files of the copy" >> "$scratch/differences"
    if [ -s "$scratch/differences" ]; then
        echo "frame-check: $copy drifted from the master copy:" >&2
        cat "$scratch/differences" >&2
        echo "frame-check: change the master copy, then run 'just frame-sync'" >&2
        exit 1
    fi
    echo "frame-check: $copy matches the master copy"
