//! What `orp-devtool apply` prints and writes, over the real binary.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
}

/// Runs `apply` with `plan` and `flags`, and returns its JSON, whether it
/// succeeded, and what it wrote.
fn apply(test: &str, input: &Path, plan: &Value, flags: &[&str]) -> (Value, Option<Vec<u8>>) {
    let directory = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(test);
    std::fs::create_dir_all(&directory).expect("creates");
    let (plan_path, out_path) = (directory.join("plan.json"), directory.join("out.pdf"));
    let _ = std::fs::remove_file(&out_path);
    std::fs::write(&plan_path, plan.to_string()).expect("writes");
    let output = Command::new(env!("CARGO_BIN_EXE_orp-devtool"))
        .args(["apply", "--plan"])
        .arg(&plan_path)
        .arg("--out")
        .arg(&out_path)
        .args(flags)
        .arg(input)
        .output()
        .expect("the devtool binary should run");
    let printed: Value = serde_json::from_slice(&output.stdout).expect("prints one JSON object");
    assert_eq!(output.status.success(), printed.get("error").is_none());
    (printed, std::fs::read(&out_path).ok())
}

/// Over the first of the two lines of `simple-text.pdf`, "Secret Alpha".
fn over_first_line() -> Value {
    json!({ "targets": [
        { "kind": "rect", "pageIndex": 0, "x": 72, "y": 700, "width": 137, "height": 12 },
    ] })
}

#[test]
fn apply_reports_what_each_target_removed() {
    let (report, saved) = apply(
        "report",
        &fixture("simple-text.pdf"),
        &over_first_line(),
        &[],
    );
    assert_eq!(
        report["targets"],
        json!([{
            "plan_index": 0,
            "glyphs_removed": 12,
            "removed_text": "Secret Alpha",
            "paths_removed": 0,
            "images_removed": 0,
            "annotations_removed": 0,
        }])
    );
    assert!(saved.is_some());
}

#[test]
fn a_flag_wins_over_the_plan() {
    let mut plan = over_first_line();
    plan["overlayText"] = json!("FROM PLAN");
    let input = fixture("simple-text.pdf");
    let (report, _) = apply("flag", &input, &plan, &["--overlay-text", "FROM FLAG"]);
    assert_eq!(report["overlay_labels_applied"], 1);

    let (error, saved) = apply("flag", &input, &plan, &["--min-glyph-overlap", "0.5"]);
    assert_eq!(error["error"]["details"]["kind"], "unsupportedOption");
    assert!(saved.is_none());

    let (error, _) = apply("flag", &input, &plan, &["--mode", "hide"]);
    assert_eq!(error["error"]["kind"], "usage");
}

/// `kind` is the token the harness groups by and stays `engine`; `details` is
/// the same object the browser package throws.
#[test]
fn a_refusal_of_the_engine_is_typed() {
    let input = fixture("signed-approval.pdf");
    let (error, saved) = apply("refusal", &input, &over_first_line(), &[]);
    let error = &error["error"];
    assert_eq!(error["kind"], "engine");
    assert_eq!(error["details"]["kind"], "unsupported");
    assert_eq!(error["details"]["remedy"], "allowInvalidatingSignatures");
    assert_eq!(error["details"]["message"], error["message"]);
    assert!(saved.is_none());

    let flags = ["--allow-invalidating-signatures"];
    let (report, saved) = apply("refusal", &input, &over_first_line(), &flags);
    assert_eq!(report["signatures_removed"][0]["field_name"], "Signature1");
    assert!(saved.is_some());
}
