//! schnattr: a local terminal chat client. See README.md and AGENTS.md.

mod adapter;
mod adapters;
mod cli;
mod config;
mod daemon;
mod hash;
mod ipc;
mod log_file;
mod macos;
mod model;
mod paths;
// The picture module is a copy of phewr, and schnattr uses only a part of it. The module expects
// `dead_code` on the parts of its interface that an app can leave unused. schnattr uses all of
// some of these parts (`place_under`, `hide`, `resized`), so those expectations stay unfulfilled.
#[expect(
    dead_code,
    unused_imports,
    reason = "schnattr uses a part of the picture module"
)]
#[expect(
    clippy::allow_attributes,
    reason = "an expect cannot hold the unfulfilled expectations inside the picture module"
)]
#[allow(
    unfulfilled_lint_expectations,
    reason = "the module expects dead code in the parts that schnattr uses in full"
)]
mod pictures;
mod prompt;
mod secrets;
mod store;
mod tui;

#[expect(unsafe_code, reason = "umask has no safe std wrapper")]
fn main() -> anyhow::Result<()> {
    // Everything this process writes (stores, sessions, logs, media) is private to the user.
    // SAFETY: umask only sets the process file-mode mask. `main` calls it before any thread
    // exists.
    unsafe { libc::umask(0o077) };
    // Pin the build id before anything can replace the executable (see `ipc::build_id`).
    ipc::build_id();
    adapters::common::install_tls_provider();
    cli::run()
}
