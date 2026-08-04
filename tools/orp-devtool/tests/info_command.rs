//! End-to-end coverage of what `orp-devtool info` prints.
//!
//! The tool is a bin-only crate, so this drives the real binary and reads
//! its stdout. That is the point: the JSON is the tool's whole contract,
//! and the differential harness and a human debugging a document both
//! read it, so the key names are asserted as they land on the wire rather
//! than through the Rust types behind them.

use std::path::PathBuf;
use std::process::Command;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
}

fn info(name: &str) -> serde_json::Value {
    let output = Command::new(env!("CARGO_BIN_EXE_orp-devtool"))
        .arg("info")
        .arg(fixture(name))
        .output()
        .expect("the devtool binary should run");
    assert!(
        output.status.success(),
        "info {name} should succeed, got: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    serde_json::from_slice(&output.stdout).expect("info should print one JSON object")
}

#[test]
fn info_reports_the_signature_block_for_a_signed_document() {
    let output = info("signed-approval.pdf");

    assert_eq!(output["pageCount"], 1);
    let signatures = &output["signatures"];
    assert_eq!(signatures["signedCount"], 1);
    assert_eq!(signatures["unsignedFieldCount"], 0);
    assert_eq!(signatures["sigFlags"], 3);
    assert_eq!(signatures["hasPermsDocMdp"], false);
    assert_eq!(signatures["hasPermsUr3"], false);
    assert_eq!(signatures["hasDss"], false);
    assert_eq!(signatures["hasXfa"], false);

    let fields = signatures["fields"]
        .as_array()
        .unwrap_or_else(|| panic!("fields should be an array, got: {signatures}"));
    assert_eq!(fields.len(), 1, "got: {signatures}");
    let field = &fields[0];
    assert_eq!(field["name"], "Signature1");
    assert_eq!(field["signed"], true);
    // The serialized spelling of the enum, not the Rust variant: this is
    // the string the TS `SignatureKind` union has to match.
    assert_eq!(field["kind"], "approval");
    assert_eq!(field["subFilter"], "adbe.pkcs7.detached");
    assert_eq!(field["pageIndex"], 0);
    assert_eq!(field["bbox"]["x"], 100.0);
    assert_eq!(field["bbox"]["width"], 200.0);
}

#[test]
fn info_reports_a_usage_rights_signature_by_its_camel_case_kind() {
    let output = info("usage-rights-ur3.pdf");

    let signatures = &output["signatures"];
    assert_eq!(signatures["signedCount"], 1);
    assert_eq!(signatures["hasPermsUr3"], true);
    let fields = signatures["fields"]
        .as_array()
        .unwrap_or_else(|| panic!("fields should be an array, got: {signatures}"));
    assert_eq!(fields.len(), 1, "got: {signatures}");
    assert_eq!(fields[0]["kind"], "usageRights");
    assert!(
        fields[0]["name"].is_null(),
        "a /Perms signature has no field to be named by, got: {}",
        fields[0]
    );
}

#[test]
fn info_reports_an_empty_signature_block_for_an_unsigned_document() {
    let output = info("simple-text.pdf");

    let signatures = &output["signatures"];
    assert_eq!(signatures["signedCount"], 0);
    assert_eq!(signatures["unsignedFieldCount"], 0);
    assert_eq!(
        signatures["fields"].as_array().map(Vec::len),
        Some(0),
        "got: {signatures}"
    );
    assert!(signatures["sigFlags"].is_null());
}
