//! Integration tests for the `tale` binary, driving it end to end through
//! `CARGO_BIN_EXE_tale` rather than pulling in a test-runner crate — the
//! same no-extra-dependencies style `tests/tale.rs` uses for temp files.
//!
//! Requires the `cli` feature. See the `[[test]]` entry in `Cargo.toml`,
//! which builds the binary this file runs.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// A per-test file under the temp dir, clear of any earlier run.
fn temp_path(name: &str) -> PathBuf {
    let path =
        std::env::temp_dir().join(format!("tale_clitest_{name}_{}.tale", std::process::id()));
    cleanup(&path);
    path
}

/// Removes a tale file and the lock file beside it, if present.
fn cleanup(path: &Path) {
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(format!("{}.lock", path.display()));
}

/// Writes `text` to a per-test file under the temp dir and returns its path.
fn temp_text(name: &str, text: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("tale_clitest_{name}_{}.txt", std::process::id()));
    std::fs::write(&path, text).unwrap();
    path
}

/// Runs the `tale` binary with `args` and returns its captured output.
fn run<I, S>(args: I) -> Output
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    Command::new(env!("CARGO_BIN_EXE_tale"))
        .args(args)
        .output()
        .expect("failed to run the tale binary")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).unwrap()
}

/// Runs `init` and returns the printed root id.
fn init(file: &Path, text: &Path) -> String {
    let output = run(["init", file.to_str().unwrap(), text.to_str().unwrap()]);
    assert!(output.status.success(), "{}", stderr(&output));
    stdout(&output).trim().to_string()
}

#[test]
fn test_version() {
    let output = run(["--version"]);
    assert!(output.status.success());
    assert!(stdout(&output).starts_with("tale "));
}

#[test]
fn test_init_checkout_roundtrip() {
    let file = temp_path("init_checkout");
    let text = temp_text("init_checkout", "hello\nworld\n");

    let root = init(&file, &text);
    assert_eq!(root.len(), 64);

    let output = run(["checkout", file.to_str().unwrap(), root.as_str()]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "hello\nworld\n");
}

#[test]
fn test_init_refuses_to_overwrite_without_force() {
    let file = temp_path("init_force");
    let text = temp_text("init_force", "hello\n");
    init(&file, &text);

    let output = run(["init", file.to_str().unwrap(), text.to_str().unwrap()]);
    assert!(!output.status.success());
    assert!(stderr(&output).contains("already exists"));

    let output = run([
        "init",
        file.to_str().unwrap(),
        text.to_str().unwrap(),
        "--force",
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
}

#[test]
fn test_commit_appends_a_diffed_transaction() {
    let file = temp_path("commit");
    let seed = temp_text("commit_seed", "hello\n");
    let root = init(&file, &seed);

    let next = temp_text("commit_next", "hello\nworld\n");
    let output = run([
        "commit",
        file.to_str().unwrap(),
        "--parent",
        root.as_str(),
        next.to_str().unwrap(),
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
    let id = stdout(&output).trim().to_string();
    assert_ne!(id, root);

    let output = run(["checkout", file.to_str().unwrap(), id.as_str()]);
    assert_eq!(stdout(&output), "hello\nworld\n");
}

#[test]
fn test_cli_resolves_unique_id_prefixes() {
    let file = temp_path("prefix");
    let seed = temp_text("prefix_seed", "hello\n");
    let root = init(&file, &seed);

    let next = temp_text("prefix_next", "hello\nworld\n");
    let output = run([
        "commit",
        file.to_str().unwrap(),
        "--parent",
        &root[..12],
        next.to_str().unwrap(),
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
    let id = stdout(&output).trim().to_string();

    let output = run(["checkout", file.to_str().unwrap(), &id[..12]]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "hello\nworld\n");
}

/// Regression test: `--add`/`--del`/`--upd` used to always be applied in
/// add-then-del-then-upd order, regardless of how they were typed. Each
/// command's position is resolved against whatever the previous commands in
/// the same transaction left behind. Typed order must be preserved.
#[test]
fn test_add_preserves_the_order_flags_were_typed_in() {
    let file = temp_path("add_order");
    let text = temp_text("add_order", "a\nb\nc\n");
    let root = init(&file, &text);

    // Typed order: delete "b" (a, b, c -> a, c), then insert "x" at 0,
    // giving "x, a, c". Applying adds first (the old, buggy order) would
    // instead insert "x" into a, b, c first and then delete index 1 ("a"),
    // giving "x, b, c".
    let output = run([
        "add",
        file.to_str().unwrap(),
        "--parent",
        root.as_str(),
        "--del",
        "1:1",
        "--add",
        "0:x",
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
    let id = stdout(&output).trim().to_string();

    let output = run(["checkout", file.to_str().unwrap(), id.as_str()]);
    assert_eq!(stdout(&output), "x\na\nc\n");
}

#[test]
fn test_blame_reports_creator_and_rejects_out_of_bounds_lines() {
    let file = temp_path("blame");
    let text = temp_text("blame", "hello\n");
    let root = init(&file, &text);

    let output = run(["blame", file.to_str().unwrap(), root.as_str(), "0"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stdout(&output).contains(&format!("created by: {root}")));

    let output = run(["blame", file.to_str().unwrap(), root.as_str(), "99"]);
    assert!(!output.status.success());
    assert!(stderr(&output).contains("out of bounds"));
}

#[test]
fn test_commands_log_heads_and_verify() {
    let file = temp_path("commands_log_heads_verify");
    let text = temp_text("commands_log_heads_verify", "hello\n");
    let root = init(&file, &text);

    let output = run(["commands", file.to_str().unwrap(), root.as_str()]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(!stdout(&output).trim().is_empty());

    let output = run(["log", file.to_str().unwrap()]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stdout(&output).contains(&format!("{root} (root)")));

    let output = run(["heads", file.to_str().unwrap()]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output).trim(), root);

    let output = run(["verify", file.to_str().unwrap()]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stdout(&output).starts_with("ok:"));
}

#[test]
fn test_message_is_recorded_and_shown_by_log_and_commands() {
    let file = temp_path("message");
    let seed = temp_text("message_seed", "hello\n");
    let root = init(&file, &seed);

    let next = temp_text("message_next", "hello\nworld\n");
    let output = run([
        "commit",
        file.to_str().unwrap(),
        "--parent",
        root.as_str(),
        "-m",
        "add world",
        next.to_str().unwrap(),
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
    let id = stdout(&output).trim().to_string();

    let output = run(["commands", file.to_str().unwrap(), id.as_str()]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stdout(&output).starts_with("message: add world\n"));

    let output = run(["log", file.to_str().unwrap()]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stdout(&output).contains(&format!("{id} (parent {root}): add world")));
    // The root's message was left at its default, empty, and an empty
    // message prints no trailing colon.
    assert!(stdout(&output).contains(&format!("{root} (root)\n")));
}

#[test]
fn test_prune_removes_a_transaction() {
    let file = temp_path("prune");
    let seed = temp_text("prune_seed", "hello\n");
    let root = init(&file, &seed);
    let next = temp_text("prune_next", "hello\nworld\n");
    let leaf = stdout(&run([
        "commit",
        file.to_str().unwrap(),
        "--parent",
        root.as_str(),
        next.to_str().unwrap(),
    ]))
    .trim()
    .to_string();

    let output = run(["prune", file.to_str().unwrap(), leaf.as_str()]);
    assert!(output.status.success(), "{}", stderr(&output));

    let output = run(["log", file.to_str().unwrap()]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(!stdout(&output).contains(&leaf));
}

#[test]
fn test_checkout_of_a_missing_file_fails_cleanly() {
    let file =
        std::env::temp_dir().join(format!("tale_clitest_missing_{}.tale", std::process::id()));
    let _ = std::fs::remove_file(&file);
    let bogus_id = "de".repeat(32);

    let output = run(["checkout", file.to_str().unwrap(), bogus_id.as_str()]);
    assert!(!output.status.success());
    assert_eq!(output.status.code(), Some(1));
    assert!(stdout(&output).is_empty());
    assert!(stderr(&output).starts_with("error: "));
}
