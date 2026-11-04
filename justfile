# Task runner. `just` lists the recipes; `just check` is what a commit has to pass.
# Homebrew's rustup is keg-only, so the toolchain shims are put on PATH here.

set shell := ["zsh", "-euo", "pipefail", "-c"]
export PATH := "/opt/homebrew/opt/rustup/bin:" + env("PATH")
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

# Release build (needs protoc: `brew install protobuf`).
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
# Release (Codeberg, curl installer, Homebrew tap). No CI: everything runs here. `just release`
# needs CODEBERG_TOKEN and the sibling checkouts ../homebrew-tap and ../pages.
# Postponed: no release before Q1 2027 (AGENTS.md, "Release").

owner      := "webgefrickel"
repo       := "schnattr"
bin        := "schnattr"
asset      := bin + "-macos.tar.gz"
api        := "https://codeberg.org/api/v1/repos/" + owner + "/" + repo
tap_dir    := "../homebrew-tap"
pages_dir  := "../pages"

# The crate version as a shell command, not a backtick: a recipe runs it with `$(...)` when it
# needs the version, so `just fmt` and `just --evaluate` never call cargo or jq.
version_of := "cargo metadata --no-deps --format-version 1 | jq -er '.packages[0].version'"

# The tarball is reproducible per commit: fixed modes, the commit time as mtime, a fixed order,
# numeric owner 0, no extended attributes and no gzip timestamp. So each recipe that depends on
# dist gets the checksum of the published asset.
# Universal macOS binary (Apple Silicon + Intel, `dist` profile: stripped, thin LTO), ad-hoc
# signed, packed with LICENSE and README.md and its checksum.
dist:
    cargo build --profile dist --target aarch64-apple-darwin
    cargo build --profile dist --target x86_64-apple-darwin
    mkdir -p dist
    lipo -create -output dist/{{bin}} \
      target/aarch64-apple-darwin/dist/{{bin}} \
      target/x86_64-apple-darwin/dist/{{bin}}
    codesign -s - -f dist/{{bin}}
    dist/{{bin}} --version | grep -qx "{{bin}} $({{version_of}})"
    cp LICENSE README.md dist/
    chmod 755 dist/{{bin}} && chmod 644 dist/LICENSE dist/README.md
    touch -t "$(git log -1 --format=%cd --date=format-local:%Y%m%d%H%M.%S)" dist/{{bin}} dist/LICENSE dist/README.md
    tar -c --format ustar --uid 0 --gid 0 --numeric-owner --no-xattrs --no-acls --no-mac-metadata \
      -z --options 'gzip:!timestamp' -f dist/{{asset}} -C dist {{bin}} LICENSE README.md
    shasum -a 256 dist/{{asset}} | cut -d' ' -f1 > dist/{{asset}}.sha256
    @echo "dist/{{asset}} ($(lipo -archs dist/{{bin}})) sha256 $(cat dist/{{asset}}.sha256)"

# Each step looks first, so a re-run after a failure continues. Refuses a dirty tree and a
# commit that is not on the remote. The token goes to curl in a 0600 config file, never in argv.
# The Codeberg release of the version, its asset from dist/, then the tag (last).
publish: dist
    #!/bin/sh
    set -eu
    : "${CODEBERG_TOKEN:?export CODEBERG_TOKEN first (Codeberg > Settings > Applications)}"
    [ -z "$(git status --porcelain)" ] || { echo "commit everything first"; exit 1; }
    version=$({{version_of}})
    tag="v$version"
    head=$(git rev-parse HEAD)
    if git rev-parse -q --verify "refs/tags/$tag" >/dev/null; then
      [ "$(git rev-parse "$tag^{commit}")" = "$head" ] || { echo "$tag exists on another commit"; exit 1; }
    fi
    # Codeberg makes the remote tag from target_commitish, so the commit must be there.
    git fetch -q origin
    [ -n "$(git branch -r --contains "$head" --list 'origin/*')" ] || { echo "push $head to origin first"; exit 1; }
    # The release of an earlier run made the remote tag, so it must name this commit.
    remote=$(git ls-remote --tags origin "refs/tags/$tag" "refs/tags/$tag^{}" | tail -n 1 | cut -f1)
    [ -z "$remote" ] || [ "$remote" = "$head" ] || { echo "$tag exists on origin at $remote, not at HEAD"; exit 1; }

    work=$(mktemp -d)
    trap 'rm -rf "$work"' EXIT
    trap 'exit 1' INT TERM
    (umask 077; printf 'header = "Authorization: token %s"\n' "$CODEBERG_TOKEN" > "$work/curl.conf")
    call() { curl -fsS --config "$work/curl.conf" "$@"; }

    status=$(curl -sS --config "$work/curl.conf" -o "$work/release.json" -w '%{http_code}' \
      "{{api}}/releases/tags/$tag")
    case $status in
      200)
        id=$(jq -er .id "$work/release.json")
        echo "release exists" ;;
      404)
        id=$(call -X POST "{{api}}/releases" -H "Content-Type: application/json" \
          -d "{\"tag_name\":\"$tag\",\"target_commitish\":\"$head\",\"name\":\"$tag\"}" | jq -er .id)
        echo "release created" ;;
      *)
        echo "release lookup of $tag answered HTTP $status"; cat "$work/release.json"; exit 1 ;;
    esac

    # dist/ is reproducible per commit, so a published asset never changes: a different one stops.
    assets=$(call "{{api}}/releases/$id/assets")
    url=$(printf '%s' "$assets" | jq -r 'first(.[] | select(.name == "{{asset}}")) | .browser_download_url')
    if [ -n "$url" ]; then
      call -L -o "$work/published.tar.gz" "$url"
      [ "$(shasum -a 256 "$work/published.tar.gz" | cut -d' ' -f1)" = "$(cat dist/{{asset}}.sha256)" ] || {
        echo "the published asset differs from this build, delete it on Codeberg by hand if that is intended"
        exit 1
      }
      echo "asset exists"
    else
      call -X POST "{{api}}/releases/$id/assets?name={{asset}}" -F "attachment=@dist/{{asset}}" >/dev/null
      echo "asset uploaded"
    fi

    git rev-parse -q --verify "refs/tags/$tag" >/dev/null || git tag "$tag"
    git push -q origin "$tag"
    echo "tag pushed"
    echo "Published $tag"

# Commits only the formula and refuses a tap with other changes. A re-run with the same
# formula only pushes.
# The Homebrew formula in the tap repo, filled from packaging/schnattr.rb.in.
tap: dist
    #!/bin/sh
    set -eu
    [ -d "{{tap_dir}}/.git" ] || { echo "clone homebrew-tap next to this repo first"; exit 1; }
    version=$({{version_of}})
    sha=$(cat dist/{{asset}}.sha256)
    other=$(git -C {{tap_dir}} status --porcelain -- . ':(exclude)Formula/{{bin}}.rb')
    [ -z "$other" ] || { echo "{{tap_dir}} has other changes:"; echo "$other"; exit 1; }
    [ -z "$(git -C {{tap_dir}} rev-list '@{u}..HEAD')" ] || { echo "{{tap_dir}} has unpushed commits, push or remove them first"; exit 1; }
    mkdir -p {{tap_dir}}/Formula
    sed -e "s/@VERSION@/$version/g" -e "s/@SHA256@/$sha/g" \
      packaging/{{bin}}.rb.in > {{tap_dir}}/Formula/{{bin}}.rb
    cd {{tap_dir}}
    git add Formula/{{bin}}.rb
    git diff --cached --quiet || git commit -q -m "{{bin}} $version"
    git push -q
    echo "tap pushed ({{bin}} $version)"

# Commits only install.sh and refuses a pages checkout with other changes.
# install.sh in the pages repo (served on schnattr.webgefrickel.de), from packaging/install.sh.in.
pages: dist
    #!/bin/sh
    set -eu
    [ -d "{{pages_dir}}/.git" ] || { echo "clone pages next to this repo first"; exit 1; }
    version=$({{version_of}})
    sha=$(cat dist/{{asset}}.sha256)
    other=$(git -C {{pages_dir}} status --porcelain -- . ':(exclude)install.sh')
    [ -z "$other" ] || { echo "{{pages_dir}} has other changes:"; echo "$other"; exit 1; }
    [ -z "$(git -C {{pages_dir}} rev-list '@{u}..HEAD')" ] || { echo "{{pages_dir}} has unpushed commits, push or remove them first"; exit 1; }
    sed -e "s/@VERSION@/$version/g" -e "s/@SHA256@/$sha/g" \
      packaging/install.sh.in > {{pages_dir}}/install.sh
    cd {{pages_dir}}
    git add install.sh
    git diff --cached --quiet || git commit -q -m "{{bin}} $version"
    git push -q
    echo "pages pushed ({{bin}} $version)"

# Fill both templates into dist/ without touching any other repo (to inspect before a release).
render: dist
    #!/bin/sh
    set -eu
    version=$({{version_of}})
    sha=$(cat dist/{{asset}}.sha256)
    for t in {{bin}}.rb install.sh; do
      sed -e "s/@VERSION@/$version/g" -e "s/@SHA256@/$sha/g" packaging/$t.in > dist/$t
    done
    sh -n dist/install.sh && ruby -c dist/{{bin}}.rb >/dev/null && echo "dist/{{bin}}.rb, dist/install.sh ok"

# Full release: the gate, then Codeberg release, tap and installer.
release: check publish tap pages
