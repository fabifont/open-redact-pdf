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

/// A misspelled `stripAttachments` would otherwise leave the files in without
/// a word.
#[test]
fn a_name_the_plan_does_not_have_is_refused() {
    let input = fixture("simple-text.pdf");
    let target = |key: &str| {
        let mut plan = over_first_line();
        plan["targets"][0][key] = json!(1);
        plan
    };
    let with = |key: &str, value: Value| {
        let mut plan = over_first_line();
        plan[key] = value;
        plan
    };
    for (plan, name) in [
        (with("stripAttachment", json!(true)), "stripAttachment"),
        (with("strip_metadata", json!(true)), "strip_metadata"),
        (
            with("fillColor", json!({ "r": 0, "g": 0, "b": 0, "a": 0 })),
            "fillColor.a",
        ),
        (target("lable"), "targets.0.lable"),
    ] {
        let (error, saved) = apply("names", &input, &plan, &[]);
        assert_eq!(error["error"]["kind"], "plan_json", "{error}");
        let message = error["error"]["message"].as_str().expect("a message");
        assert!(message.contains(&format!("`{name}`")), "{message}");
        assert!(saved.is_none());
    }
    // `null` says the same as leaving a known name out.
    let mut plan = with("overlayText", Value::Null);
    plan["targets"][0]["label"] = Value::Null;
    let (_, saved) = apply("names", &input, &plan, &[]);
    assert!(saved.is_some());
}
