//! `--limits` and `--usage`, as they are typed and as they are printed.

use std::path::PathBuf;
use std::process::{Command, Output};

fn extract(flags: &[&str]) -> Output {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/form-xobject-nested.pdf");
    Command::new(env!("CARGO_BIN_EXE_orp-devtool"))
        .args(["extract", "--page", "0"])
        .args(flags)
        .arg(fixture)
        .output()
        .expect("the devtool binary should run")
}

fn error_of(output: &Output) -> serde_json::Value {
    assert!(!output.status.success());
    let printed: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("one JSON object");
    printed["error"].clone()
}

#[test]
fn a_limit_given_as_a_flag_refuses_the_document_and_is_named() {
    let error = error_of(&extract(&["--limits", r#"{"formDraws": 1}"#]));
    assert_eq!(error["kind"], "engine");
    let message = error["message"].as_str().expect("a message");
    assert!(message.ends_with("(formDraws)"), "{message}");
}

#[test]
fn a_limit_that_does_not_exist_is_a_usage_error() {
    let error = error_of(&extract(&["--limits", r#"{"formDraw": 1}"#]));
    assert_eq!(error["kind"], "usage");
}

#[test]
fn usage_goes_to_stderr_and_reads_as_limits() {
    let output = extract(&["--usage"]);
    assert!(output.status.success());
    let used = String::from_utf8(output.stderr).expect("text");
    let parsed: serde_json::Value = serde_json::from_str(&used).expect("one JSON object");
    assert!(parsed["formDraws"].as_u64() > Some(1), "{used}");
    // What was used is enough to do the same again.
    assert!(extract(&["--limits", used.trim()]).status.success());
}
