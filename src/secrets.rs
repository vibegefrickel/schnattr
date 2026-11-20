//! Secrets (API hashes, tokens) live in the macOS login Keychain, never in config files.
//!
//! Access goes through `/usr/bin/security`. The items that it creates trust that stable system
//! binary. So they stay readable after every rebuild of schnattr without a new permission
//! prompt. schnattr passes values on stdin (`security -i`), never on a command line.

use std::{
    io::Write as _,
    process::{Command, Stdio},
};

use anyhow::{Context as _, Result, bail};

use crate::{config, macos, model::Network};

const SECURITY: &str = "/usr/bin/security";
const SERVICE: &str = "schnattr";

/// The Keychain account name for a secret of a schnattr account, for example
/// `telegram.api_hash`.
pub(crate) fn key(account: &str, name: &str) -> String {
    format!("{account}.{name}")
}

/// The secret under `key`. If the Keychain has no such item, `None`.
pub(crate) fn get(key: &str) -> Result<Option<String>> {
    get_with(SECURITY, key)
}

/// [`get`] through `program`, so that a test runs a stand-in instead of the Keychain.
fn get_with(program: &str, key: &str) -> Result<Option<String>> {
    let out = Command::new(program)
        .args(["find-generic-password", "-s", SERVICE, "-a", key, "-w"])
        .stdin(Stdio::null())
        .output()
        .context("run security")?;
    lookup_result(out.status.code(), &out.stdout, &out.stderr)
}

/// The secret from the exit code and the output of `find-generic-password -w`. Without a
/// secret, `None`.
fn lookup_result(code: Option<i32>, stdout: &[u8], stderr: &[u8]) -> Result<Option<String>> {
    match code {
        Some(0) => Ok(Some(
            String::from_utf8_lossy(stdout)
                .trim_end_matches('\n')
                .to_owned(),
        )),
        Some(44) => Ok(None), // errSecItemNotFound
        _ => bail!(
            "keychain lookup failed: {}",
            String::from_utf8_lossy(stderr).trim()
        ),
    }
}

/// Store `value` under `key`. The new item replaces an older item.
pub(crate) fn set(key: &str, value: &str) -> Result<()> {
    run_interactive(SECURITY, &add_command(key, value)?)
}

/// The `security -i` line that stores `value` under `key`. The new item replaces an older
/// item.
fn add_command(key: &str, value: &str) -> Result<String> {
    if value.contains(['\n', '\r']) {
        bail!("secret must be a single line");
    }
    Ok(format!(
        "add-generic-password -U -s {} -a {} -l {} -w {}\n",
        macos::applescript_string(SERVICE),
        macos::applescript_string(key),
        macos::applescript_string(&format!("schnattr {key}")),
        macos::applescript_string(value)
    ))
}

/// Remove the item under `key`. Without an item, `false`. If the Keychain refused (locked,
/// denied), an error, so that the caller can say that the secret is still there.
pub(crate) fn delete(key: &str) -> Result<bool> {
    delete_with(SECURITY, key)
}

/// What a logout did to the Keychain items of an account.
#[derive(Debug, Default)]
pub(crate) struct Forgotten {
    /// The keys of the items that went.
    pub removed: Vec<String>,
    /// The keys of the items that the Keychain kept, each with the reason.
    pub stayed: Vec<(String, String)>,
}

impl Forgotten {
    /// One line that names each item that stayed, and why. Without such an item, `None`.
    pub(crate) fn stayed_line(&self) -> Option<String> {
        let (first, _) = self.stayed.first()?;
        let mut reasons: Vec<&str> = Vec::new();
        for (_, reason) in &self.stayed {
            if !reasons.contains(&reason.as_str()) {
                reasons.push(reason);
            }
        }
        let reasons = reasons.join(", ");
        Some(if self.stayed.len() == 1 {
            format!("Keychain item schnattr/{first} stays ({reasons})")
        } else {
            let keys: Vec<String> = self
                .stayed
                .iter()
                .map(|(key, _)| format!("schnattr/{key}"))
                .collect();
            format!("Keychain items {} stay ({reasons})", keys.join(", "))
        })
    }
}

/// Delete every Keychain item of `account` (none on most networks), for `schnattr logout` and
/// `:logout`.
pub(crate) fn forget(account: &str, network: Network) -> Forgotten {
    forget_with(account, network, delete)
}

/// [`forget`] through `delete`, so that a test can stand in for a locked Keychain.
pub(crate) fn forget_with(
    account: &str,
    network: Network,
    delete: impl Fn(&str) -> Result<bool>,
) -> Forgotten {
    // A locked Keychain refuses each item, so the loop tries every item and names each one.
    let mut forgotten = Forgotten::default();
    for name in config::secret_names(network) {
        let key = key(account, name);
        match delete(&key) {
            Ok(true) => forgotten.removed.push(key),
            Ok(false) => {}
            Err(e) => forgotten.stayed.push((key, format!("{e:#}"))),
        }
    }
    forgotten
}

/// [`delete`] through `program`, so that a test runs a stand-in instead of the Keychain.
fn delete_with(program: &str, key: &str) -> Result<bool> {
    let out = Command::new(program)
        .args(["delete-generic-password", "-s", SERVICE, "-a", key])
        .stdin(Stdio::null())
        .output()
        .context("run security")?;
    delete_result(out.status.code(), &out.stderr)
}

/// The outcome of `delete-generic-password` from its exit code: only a missing item is `false`.
fn delete_result(code: Option<i32>, stderr: &[u8]) -> Result<bool> {
    match code {
        Some(0) => Ok(true),
        Some(44) => Ok(false), // errSecItemNotFound
        _ => bail!(
            "keychain delete failed (exit code {}): {}",
            code.map_or_else(|| "none".to_owned(), |c| c.to_string()),
            String::from_utf8_lossy(stderr).trim()
        ),
    }
}

/// Run one `security -i` line through `program`. The value goes on stdin, not on a command
/// line.
fn run_interactive(program: &str, command: &str) -> Result<()> {
    let mut child = Command::new(program)
        .arg("-i")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("run security")?;
    child
        .stdin
        .take()
        .context("security stdin")?
        .write_all(command.as_bytes())?;
    let out = child.wait_with_output()?;
    write_result(out.status.success(), &String::from_utf8_lossy(&out.stderr))
}

/// `security -i` exits 0 also for a command that failed. Its diagnostics start with the tool
/// name or carry an errSec code. A match on a bare "error" rejects keys that contain it.
fn write_result(success: bool, stderr: &str) -> Result<()> {
    let failed = stderr
        .lines()
        .any(|l| l.starts_with("security:") || l.contains("errSec"));
    if !success || failed {
        bail!("keychain write failed: {}", stderr.trim());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_multi_line_rejection() {
        assert_eq!(key("telegram", "api_hash"), "telegram.api_hash");
        assert!(
            set("x", "two\nlines").is_err(),
            "multi-line values are rejected before touching the keychain"
        );
    }

    #[test]
    fn lookups_distinguish_found_missing_and_failed() {
        assert_eq!(
            lookup_result(Some(0), b"s3cret\n", b"").unwrap().as_deref(),
            Some("s3cret")
        );
        assert_eq!(lookup_result(Some(44), b"", b"not found").unwrap(), None);
        let err = lookup_result(Some(51), b"", b" denied \n").unwrap_err();
        assert_eq!(err.to_string(), "keychain lookup failed: denied");
        assert!(lookup_result(None, b"", b"").is_err(), "killed by a signal");
    }

    #[test]
    fn deletes_fail_on_everything_but_a_missing_item() {
        assert!(delete_result(Some(0), b"").unwrap());
        assert!(!delete_result(Some(44), b"could not be found").unwrap());
        let err = delete_result(Some(36), b" locked \n").unwrap_err();
        assert_eq!(
            err.to_string(),
            "keychain delete failed (exit code 36): locked"
        );
        let err = delete_result(None, b"").unwrap_err();
        assert!(err.to_string().contains("exit code none"), "{err}");
    }

    #[test]
    fn the_add_command_quotes_every_argument() {
        assert_eq!(
            add_command("telegram.api_hash", r#"ab"c"#).unwrap(),
            "add-generic-password -U -s \"schnattr\" -a \"telegram.api_hash\" \
             -l \"schnattr telegram.api_hash\" -w \"ab\\\"c\"\n"
        );
        add_command("x", "carriage\rreturn").unwrap_err();
    }

    #[test]
    fn writes_fail_on_exit_code_or_diagnostics() {
        write_result(true, "").unwrap();
        assert!(
            write_result(true, "keychain: error-free key name").is_ok(),
            "a bare 'error' is not a failure"
        );
        let err = write_result(true, "security: SecKeychainItemCreate: denied\n").unwrap_err();
        assert_eq!(
            err.to_string(),
            "keychain write failed: security: SecKeychainItemCreate: denied"
        );
        assert!(write_result(true, "errSecAuthFailed").is_err());
        assert!(write_result(false, "").is_err());
    }

    /// A `security` stand-in in `dir` that keeps its arguments and its stdin next to itself
    /// (`security.args`, `security.stdin`) and then runs `body`.
    fn stand_in(dir: &std::path::Path, body: &str) -> String {
        use std::os::unix::fs::PermissionsExt as _;
        let path = dir.join("security");
        let script =
            format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$0.args\"\ncat > \"$0.stdin\"\n{body}\n");
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        path.to_str().unwrap().to_owned()
    }

    /// What the stand-in of `program` got as `part` (`args` or `stdin`).
    fn received(program: &str, part: &str) -> String {
        std::fs::read_to_string(format!("{program}.{part}")).unwrap()
    }

    #[test]
    fn a_lookup_asks_for_the_password_of_the_service_and_the_key() {
        let dir = tempfile::tempdir().unwrap();
        let found = stand_in(dir.path(), "echo s3cret");
        assert_eq!(
            get_with(&found, "telegram.api_hash").unwrap().as_deref(),
            Some("s3cret")
        );
        assert_eq!(
            received(&found, "args"),
            "find-generic-password\n-s\nschnattr\n-a\ntelegram.api_hash\n-w\n"
        );
        let missing = stand_in(dir.path(), "exit 44");
        assert_eq!(get_with(&missing, "telegram.api_hash").unwrap(), None);
    }

    #[test]
    fn a_delete_names_the_service_and_the_key() {
        let dir = tempfile::tempdir().unwrap();
        let deleted = stand_in(dir.path(), "exit 0");
        assert!(delete_with(&deleted, "slack.acme.user_token").unwrap());
        assert_eq!(
            received(&deleted, "args"),
            "delete-generic-password\n-s\nschnattr\n-a\nslack.acme.user_token\n"
        );
        let missing = stand_in(dir.path(), "exit 44");
        assert!(!delete_with(&missing, "slack.acme.user_token").unwrap());
    }

    #[test]
    fn a_write_goes_on_stdin_and_fails_on_a_diagnostic() {
        let dir = tempfile::tempdir().unwrap();
        let command = add_command("telegram.api_hash", "hash").unwrap();
        let written = stand_in(dir.path(), "true");
        run_interactive(&written, &command).unwrap();
        assert_eq!(received(&written, "args"), "-i\n");
        assert_eq!(received(&written, "stdin"), command);
        let refused = stand_in(dir.path(), "echo 'security: denied' >&2");
        let err = run_interactive(&refused, &command).unwrap_err();
        assert_eq!(err.to_string(), "keychain write failed: security: denied");
    }

    #[test]
    fn a_missing_program_is_an_error_of_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("missing").to_str().unwrap().to_owned();
        for err in [
            get_with(&program, "x").unwrap_err(),
            delete_with(&program, "x").unwrap_err(),
            run_interactive(&program, "x\n").unwrap_err(),
        ] {
            assert_eq!(err.to_string(), "run security");
        }
    }
}
