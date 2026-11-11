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
// The picture module is a copy of phewr, and schnattr uses only a part of it: the `kitty-*`
// features in `Cargo.toml` turn on the engine parts that schnattr calls.
#[expect(
    dead_code,
    unused_imports,
    reason = "schnattr uses a part of the picture module"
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
