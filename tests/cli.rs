use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_withenv")
}

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "withenv_test_{}_{}",
            std::process::id(),
            id
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn write_file(&self, name: &str, contents: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, contents).unwrap();
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn parse_env_output(stdout: &[u8]) -> HashMap<String, String> {
    String::from_utf8_lossy(stdout)
        .lines()
        .filter_map(|line| {
            let (k, v) = line.split_once('=')?;
            Some((k.to_string(), v.to_string()))
        })
        .collect()
}

#[test]
fn test_default_overrides_existing_env() {
    let tmp = TempDir::new();
    let env_file = tmp.write_file(
        ".env",
        b"SHARED=from_file\nONLY_FILE=\"hello world\"\n# COMMENTED=ignored\n",
    );

    let output = Command::new(bin_path())
        .arg(&env_file)
        .arg("env")
        .env("SHARED", "from_parent")
        .env("ONLY_PARENT", "kept")
        .output()
        .unwrap();

    assert!(output.status.success());
    let vars = parse_env_output(&output.stdout);
    assert_eq!(vars.get("SHARED").map(String::as_str), Some("from_file"));
    assert_eq!(vars.get("ONLY_FILE").map(String::as_str), Some("hello world"));
    assert_eq!(vars.get("ONLY_PARENT").map(String::as_str), Some("kept"));
    assert!(!vars.contains_key("# COMMENTED"));
    assert!(!vars.contains_key("COMMENTED"));
}

#[test]
fn test_no_override_preserves_existing_env() {
    let tmp = TempDir::new();
    let env_file = tmp.write_file(".env", b"SHARED=from_file\nNEW_VAR=from_file\n");

    let output = Command::new(bin_path())
        .arg("-n")
        .arg(&env_file)
        .arg("env")
        .env("SHARED", "from_parent")
        .output()
        .unwrap();

    assert!(output.status.success());
    let vars = parse_env_output(&output.stdout);
    assert_eq!(vars.get("SHARED").map(String::as_str), Some("from_parent"));
    assert_eq!(vars.get("NEW_VAR").map(String::as_str), Some("from_file"));
}

#[test]
fn test_ignore_env_keeps_core_variables_only() {
    let tmp = TempDir::new();
    let env_file = tmp.write_file(".env", b"APP_ENV=production\n");

    let output = Command::new(bin_path())
        .arg("-i")
        .arg(&env_file)
        .arg("env")
        .env("CUSTOM_LEAK", "should_be_removed")
        .env("HOME", "/tmp/fake_home")
        .env("USER", "testuser")
        .output()
        .unwrap();

    assert!(output.status.success());
    let vars = parse_env_output(&output.stdout);
    assert_eq!(vars.get("APP_ENV").map(String::as_str), Some("production"));
    assert_eq!(vars.get("HOME").map(String::as_str), Some("/tmp/fake_home"));
    assert_eq!(vars.get("USER").map(String::as_str), Some("testuser"));
    assert!(vars.contains_key("PATH"));
    assert!(!vars.contains_key("CUSTOM_LEAK"));
}

#[test]
fn test_ignore_all_env_clears_everything() {
    let tmp = TempDir::new();
    let env_file = tmp.write_file(".env", b"ONLY_THIS=42\n");

    let output = Command::new(bin_path())
        .arg("-I")
        .arg(&env_file)
        .arg("env")
        .env("CUSTOM_LEAK", "should_be_removed")
        .env("HOME", "/tmp/fake_home")
        .env("USER", "testuser")
        .output()
        .unwrap();

    assert!(output.status.success());
    let vars = parse_env_output(&output.stdout);
    assert_eq!(vars.len(), 1, "expected only 1 var, got: {vars:?}");
    assert_eq!(vars.get("ONLY_THIS").map(String::as_str), Some("42"));
}

#[test]
fn test_chaining_multiple_withenv_invocations() {
    let tmp = TempDir::new();
    let base_env = tmp.write_file(".env.base", b"A=from_base\nB=from_base\n");
    let local_env = tmp.write_file(".env.local", b"B=from_local\nC=from_local\n");

    // withenv -i .env.base withenv .env.local env
    let output = Command::new(bin_path())
        .arg("-i")
        .arg(&base_env)
        .arg(bin_path())
        .arg(&local_env)
        .arg("env")
        .env("LEAKED_VAR", "nope")
        .output()
        .unwrap();

    assert!(output.status.success());
    let vars = parse_env_output(&output.stdout);
    assert_eq!(vars.get("A").map(String::as_str), Some("from_base"));
    assert_eq!(vars.get("B").map(String::as_str), Some("from_local"));
    assert_eq!(vars.get("C").map(String::as_str), Some("from_local"));
    assert!(!vars.contains_key("LEAKED_VAR"));
}

#[test]
fn test_binary_file_safeguard() {
    // Simulate a user forgetting <ENV_FILE> and passing a binary as the first argument
    let output = Command::new(bin_path())
        .arg(bin_path())
        .arg("--some-arg")
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("appears to be a binary file"),
        "unexpected stderr: {stderr}"
    );
}

#[test]
fn test_directory_as_env_file_safeguard() {
    let tmp = TempDir::new();
    let output = Command::new(bin_path())
        .arg(&tmp.0)
        .arg("env")
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("is a directory"),
        "unexpected stderr: {stderr}"
    );
}

#[test]
fn test_malformed_env_file_aborts_before_running_command() {
    let tmp = TempDir::new();
    let bad_env = tmp.write_file(".env", b"VALID=1\nBROKEN LINE WITHOUT EQUALS\n");
    let marker = tmp.0.join("should_not_exist");

    let output = Command::new(bin_path())
        .arg(&bad_env)
        .arg("touch")
        .arg(&marker)
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    assert!(!marker.exists(), "command should not have been executed");
}

#[test]
fn test_exec_error_exit_codes() {
    let tmp = TempDir::new();
    let env_file = tmp.write_file(".env", b"A=1\n");

    // Non-existent command -> 127
    let not_found = Command::new(bin_path())
        .arg(&env_file)
        .arg("/nonexistent_command_withenv_test")
        .output()
        .unwrap();
    assert_eq!(not_found.status.code(), Some(127));

    // Non-executable target (e.g., a directory) -> 126
    let not_exec = Command::new(bin_path())
        .arg(&env_file)
        .arg(&tmp.0)
        .output()
        .unwrap();
    assert_eq!(not_exec.status.code(), Some(126));

    // Usage error -> 2
    let usage_err = Command::new(bin_path()).output().unwrap();
    assert_eq!(usage_err.status.code(), Some(2));
}
