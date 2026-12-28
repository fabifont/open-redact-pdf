//! Keeps the types of the TypeScript SDK and the engine's from drifting apart.
//!
//! `the_samples_of_the_sdk_are_current` writes one value of every type that
//! crosses the wasm boundary, with every field set, as TypeScript that has to
//! satisfy the SDK's own type. The literals below have no `..`, so a new field
//! or variant does not compile until it has a sample. A changed sample fails
//! the test until the file is written again, and the file does not pass `tsc`
//! while the SDK's type has a name too many, one too few or another type:
//!
//! ```sh
//! UPDATE_SDK_TYPES=1 cargo test -p open-redact-pdf --test sdk_types
//! pnpm --filter @fabifont/open-redact-pdf test
//! ```

mod common;

use common::{fixture, numbered_pdf, rect, stream_body};
use open_redact_pdf::{
    ApplyReport, DocumentSignatures, FillColor, GlyphInfo, OverlayLabelClip, PageSize, PageText,
    PdfDocument, PdfError, PdfErrorDetails, Point, Quad, Rect, RedactionMode, RedactionPlan,
    RedactionTarget, Remedy, RemovedSignature, ResourceLimits, SearchOptions, SignatureField,
    SignatureKind, TargetReport, TextItem, TextMatch, UnsupportedImageFallback,
};
use serde::Serialize;

/// Every variant, and a `match` that stops compiling when one is added.
macro_rules! variants {
    ($type:ident: $($variant:ident),+ $(,)?) => {{
        let _ = |value: $type| match value { $($type::$variant => ()),+ };
        [$($type::$variant),+]
    }};
}

const POINTS: [Point; 4] = [
    Point::new(1.5, 2.5),
    Point::new(3.5, 2.5),
    Point::new(3.5, 4.5),
    Point::new(1.5, 4.5),
];
const RECT: Rect = Rect {
    x: 1.5,
    y: 2.5,
    width: 2.0,
    height: 2.0,
};

fn text(value: &str) -> String {
    value.to_string()
}

fn target_samples() -> [RedactionTarget; 3] {
    let label = Some(text("[NAME]"));
    let _ = |target: RedactionTarget| match target {
        RedactionTarget::Rect { .. }
        | RedactionTarget::Quad { .. }
        | RedactionTarget::QuadGroup { .. } => (),
    };
    [
        RedactionTarget::Rect {
            page_index: 1,
            x: 1.5,
            y: 2.5,
            width: 2.0,
            height: 2.0,
            label: label.clone(),
        },
        RedactionTarget::Quad {
            page_index: 1,
            points: POINTS,
            label: label.clone(),
        },
        RedactionTarget::QuadGroup {
            page_index: 1,
            quads: vec![POINTS],
            label,
        },
    ]
}

fn plan_sample() -> RedactionPlan {
    RedactionPlan {
        targets: target_samples().to_vec(),
        mode: Some(RedactionMode::Redact),
        fill_color: Some(FillColor { r: 1, g: 2, b: 3 }),
        overlay_text: Some(text("[REDACTED]")),
        remove_intersecting_annotations: Some(true),
        strip_metadata: Some(true),
        strip_attachments: Some(true),
        sanitize_hidden_ocgs: Some(true),
        unsupported_image_fallback: Some(UnsupportedImageFallback::Remove),
        allow_invalidating_signatures: Some(true),
        min_glyph_overlap: Some(0.2),
        strip_navigation: Some(true),
    }
}

fn report_sample() -> ApplyReport {
    ApplyReport {
        pages_touched: 1,
        text_glyphs_removed: 2,
        path_paints_removed: 3,
        image_draws_removed: 4,
        image_draws_masked: 5,
        image_draws_removed_unsupported: 6,
        annotations_removed: 7,
        form_xobjects_rewritten: 8,
        overlay_labels_applied: 9,
        overlay_labels_clipped: vec![OverlayLabelClip {
            page_index: 1,
            target_index: 2,
        }],
        signatures_removed: vec![RemovedSignature {
            field_name: Some(text("Signature1")),
            kind: SignatureKind::Approval,
            sub_filter: Some(text("adbe.pkcs7.detached")),
            widgets_removed: 1,
        }],
        targets: vec![TargetReport {
            plan_index: 0,
            glyphs_removed: 1,
            removed_text: text("Nora"),
            paths_removed: 2,
            images_removed: 3,
            annotations_removed: 4,
        }],
        warnings: vec![text("a warning")],
    }
}

fn error_samples() -> Vec<PdfErrorDetails> {
    let errors = [
        PdfError::Parse(text("reason")),
        PdfError::Corrupt(text("reason")),
        PdfError::Unsupported(text(
            "documents with /OCProperties /D /BaseState /OFF are not supported",
        )),
        PdfError::InvalidPageIndex(7),
        PdfError::MissingObject(text("4 0")),
        PdfError::UnsupportedOption(text("reason")),
        PdfError::InvalidPassword,
        PdfError::VerificationFailed {
            check: "residue",
            page_index: Some(1),
            reason: "reason",
            area: Some([200, 20, 220, 41]),
        },
        PdfError::LimitExceeded {
            limit: "glyphs",
            noun: "glyphs on a page",
            allowed: 1000,
        },
    ];
    let _ = |error: PdfError| match error {
        PdfError::Parse(_)
        | PdfError::Corrupt(_)
        | PdfError::Unsupported(_)
        | PdfError::InvalidPageIndex(_)
        | PdfError::MissingObject(_)
        | PdfError::UnsupportedOption(_)
        | PdfError::InvalidPassword
        | PdfError::LimitExceeded { .. }
        | PdfError::VerificationFailed { .. } => (),
    };
    let _ = |details: PdfErrorDetails| match details {
        PdfErrorDetails::Parse { .. }
        | PdfErrorDetails::Corrupt { .. }
        | PdfErrorDetails::Unsupported { .. }
        | PdfErrorDetails::InvalidPageIndex { .. }
        | PdfErrorDetails::MissingObject { .. }
        | PdfErrorDetails::UnsupportedOption { .. }
        | PdfErrorDetails::InvalidPassword { .. }
        | PdfErrorDetails::LimitExceeded { .. }
        | PdfErrorDetails::VerificationFailed { .. }
        | PdfErrorDetails::InvalidInput { .. } => (),
    };
    let mut samples: Vec<_> = errors.iter().map(PdfErrorDetails::from).collect();
    samples.push(PdfErrorDetails::InvalidInput {
        message: text("reason"),
    });
    samples
}

/// The checks `verify.rs` can name, which are private constants there.
fn verification_checks() -> Vec<String> {
    let source = include_str!("../../crates/pdf_redact/src/verify.rs");
    let checks: Vec<String> = source
        .lines()
        .filter_map(|line| line.strip_prefix("const "))
        .filter_map(|line| line.split_once(": &str = \""))
        .filter_map(|(_, value)| value.strip_suffix("\";"))
        .map(str::to_string)
        .collect();
    assert!(checks.len() >= 6, "{checks:?}");
    checks
}

fn limits_sample() -> ResourceLimits {
    ResourceLimits {
        memory: 1,
        file_bytes: 2,
        objects: 3,
        xref_rows: 4,
        decoded_bytes: 5,
        image_bytes: 6,
        operators: 7,
        path_segments: 8,
        glyphs: 9,
        form_draws: 10,
        font_entries: 11,
        steps: 12,
        page_steps: 13,
    }
}

fn json(value: &impl Serialize) -> String {
    serde_json::to_string_pretty(value).expect("serializes")
}

/// `{ "a": true, ... }` over the serialized names of an enum.
fn names(values: &[impl Serialize]) -> String {
    let names = values.iter().map(|value| {
        let value = serde_json::to_value(value).expect("serializes");
        (value.as_str().expect("a name").to_string(), true.into())
    });
    json(&names.collect::<serde_json::Map<_, _>>())
}

fn by_kind(values: &[impl Serialize]) -> String {
    let entries = values.iter().map(|value| {
        let value = serde_json::to_value(value).expect("serializes");
        (value["kind"].as_str().expect("a kind").to_string(), value)
    });
    json(&entries.collect::<serde_json::Map<_, _>>())
}

fn samples_file() -> String {
    let quad = Quad { points: POINTS };
    let of_kind = |union: &str| {
        format!("{{ [K in {union}[\"kind\"]]: Required<Extract<{union}, {{ kind: K }}>> }}")
    };
    let record = |name: &str| format!("Record<{name}, true>");
    let samples = [
        (
            "plan",
            json(&plan_sample()),
            "Required<RedactionPlan>".into(),
        ),
        (
            "targets",
            by_kind(&target_samples()),
            of_kind("RedactionTarget"),
        ),
        (
            "searchOptions",
            json(&SearchOptions {
                word_boundary: true,
            }),
            "Required<SearchOptions>".into(),
        ),
        (
            "limits",
            json(&limits_sample()),
            "Required<ResourceLimits>".into(),
        ),
        (
            "report",
            json(&report_sample()),
            "Required<RawApplyReport>".into(),
        ),
        (
            "errors",
            by_kind(&error_samples()),
            of_kind("PdfErrorDetails"),
        ),
        (
            "pageSize",
            json(&PageSize {
                width: 1.5,
                height: 2.5,
            }),
            "Required<PageSize>".into(),
        ),
        (
            "pageText",
            json(&PageText {
                page_index: 1,
                text: text("Nora"),
                items: Vec::new(),
            }),
            "Required<RawPageText>".into(),
        ),
        (
            "textItem",
            json(&TextItem {
                text: text("Nora"),
                bbox: RECT,
                quad: Some(quad),
                byte_start: 0,
                byte_end: 4,
            }),
            "Required<RawTextItem>".into(),
        ),
        (
            "glyph",
            json(&GlyphInfo {
                text: text("N"),
                bbox: RECT,
                quad,
                visible: true,
                width_units: 722.0,
            }),
            "Required<RawGlyph>".into(),
        ),
        (
            "textMatch",
            json(&TextMatch {
                text: text("Nora"),
                page_index: 1,
                quads: vec![quad],
            }),
            "Required<RawTextMatch>".into(),
        ),
        (
            "signatures",
            json(&DocumentSignatures {
                signed_count: 1,
                unsigned_field_count: 0,
                fields: Vec::new(),
                sig_flags: Some(3),
                has_perms_doc_mdp: false,
                has_perms_ur3: false,
                has_dss: false,
                has_xfa: false,
            }),
            "Required<DocumentSignatures>".into(),
        ),
        (
            "signatureField",
            json(&SignatureField {
                name: Some(text("Signature1")),
                signed: true,
                kind: SignatureKind::Approval,
                sub_filter: Some(text("adbe.pkcs7.detached")),
                doc_mdp_permissions: Some(2),
                page_index: Some(0),
                bbox: Some(RECT),
            }),
            "Required<SignatureField>".into(),
        ),
        (
            "modes",
            names(&variants!(RedactionMode: Strip, Redact, Erase)),
            record("RedactionMode"),
        ),
        (
            "imageFallbacks",
            names(&variants!(UnsupportedImageFallback: Error, Remove)),
            record("NonNullable<RedactionPlan[\"unsupportedImageFallback\"]>"),
        ),
        (
            "signatureKinds",
            names(
                &variants!(SignatureKind: Approval, Certification, DocTimeStamp, UsageRights,
                Placeholder, Unsigned),
            ),
            record("SignatureKind"),
        ),
        (
            "remedies",
            names(
                &variants!(Remedy: AllowInvalidatingSignatures, SanitizeHiddenOcgs,
                UnsupportedImageFallback),
            ),
            record("Remedy"),
        ),
        (
            "verificationChecks",
            names(&verification_checks()),
            record("VerificationCheck"),
        ),
    ];
    let mut out = String::from(
        "// Written by tests/integration/sdk_types.rs from the engine's own types. Do not edit.\n\
         // UPDATE_SDK_TYPES=1 cargo test -p open-redact-pdf --test sdk_types\n\
         import type {\n  DocumentSignatures,\n  PageSize,\n  PdfErrorDetails,\n  RedactionMode,\n  \
         RedactionPlan,\n  RedactionTarget,\n  Remedy,\n  ResourceLimits,\n  SearchOptions,\n  SignatureField,\n  \
         SignatureKind,\n  VerificationCheck,\n} from \"../src/types\";\n\
         import type {\n  RawApplyReport,\n  RawGlyph,\n  RawPageText,\n  RawTextItem,\n  \
         RawTextMatch,\n} from \"../src/wire\";\n",
    );
    for (name, value, type_name) in samples {
        out.push_str(&format!(
            "\nexport const {name} = {value} satisfies {type_name};\n"
        ));
    }
    out
}

#[test]
fn the_samples_of_the_sdk_are_current() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../packages/ts-sdk/test/engine-samples.ts"
    );
    let expected = samples_file();
    if std::env::var_os("UPDATE_SDK_TYPES").is_some() {
        std::fs::write(path, &expected).expect("writes");
    }
    let committed = std::fs::read_to_string(path).unwrap_or_default();
    assert!(
        committed.replace("\r\n", "\n") == expected,
        "a type that crosses the wasm boundary changed: run this test with \
         UPDATE_SDK_TYPES=1, then the tests of packages/ts-sdk"
    );
}

/// Every option can be left out, in the engine as in the SDK's type, for which
/// `test/types.ts` says the same.
#[test]
fn only_the_targets_of_a_plan_are_required() {
    let plan: RedactionPlan = serde_json::from_str(r#"{ "targets": [] }"#).expect("reads");
    assert_eq!(plan, RedactionPlan::default());
}

fn refusal(original: &[u8], plan: RedactionPlan) -> PdfErrorDetails {
    let mut document = PdfDocument::open(original).expect("opens");
    let error = document.apply_redactions(plan).expect_err("is refused");
    PdfErrorDetails::from(&error)
}

/// A page with a square image nobody here can decode, at 100, 100.
fn page_with_undecodable(filter: &str) -> Vec<u8> {
    numbered_pdf(&[
        (1, text("<< /Type /Catalog /Pages 2 0 R >>")),
        (2, text("<< /Type /Pages /Kids [3 0 R] /Count 1 >>")),
        (
            3,
            text(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Contents 4 0 R \
                 /Resources << /XObject << /Im 5 0 R >> >> >>",
            ),
        ),
        (4, stream_body("", "q 100 0 0 100 100 100 cm /Im Do Q")),
        (
            5,
            stream_body(
                &format!(
                    "/Type /XObject /Subtype /Image /Width 8 /Height 8 /BitsPerComponent 8 \
                     /ColorSpace /DeviceGray /Filter /{filter}"
                ),
                "no picture",
            ),
        ),
    ])
}

/// A page with a rule at 100, 100 and one layer, which is on.
fn page_with_layer(resources: &str, layer: &str) -> Vec<u8> {
    numbered_pdf(&[
        (
            1,
            text(
                "<< /Type /Catalog /Pages 2 0 R /OCProperties \
                 << /OCGs [5 0 R] /D << /ON [5 0 R] >> >> >>",
            ),
        ),
        (2, text("<< /Type /Pages /Kids [3 0 R] /Count 1 >>")),
        (
            3,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Contents 4 0 R \
                 /Resources << {resources} >> >>"
            ),
        ),
        (4, stream_body("", "100 100 99 9 re f")),
        (5, text(layer)),
    ])
}

#[test]
fn the_option_a_refusal_names_lifts_it() {
    let over = |x, y, width, height| RedactionPlan {
        targets: vec![rect(0, x, y, width, height)],
        ..RedactionPlan::default()
    };
    let cases = [
        (
            fixture("signed-approval.pdf"),
            over(72.0, 595.0, 100.0, 30.0),
            Remedy::AllowInvalidatingSignatures,
        ),
        (
            fixture("ocg-hidden-layer.pdf"),
            over(72.0, 595.0, 100.0, 30.0),
            Remedy::SanitizeHiddenOcgs,
        ),
        (
            fixture("ocg-base-state-off.pdf"),
            over(72.0, 595.0, 100.0, 30.0),
            Remedy::SanitizeHiddenOcgs,
        ),
        // No layer is off here: one is hidden by its usage, content of the
        // other by a membership dictionary.
        (
            page_with_layer(
                "",
                "<< /Type /OCG /Name (L) /Usage << /View << /ViewState /OFF >> >> >>",
            ),
            over(120.0, 120.0, 30.0, 30.0),
            Remedy::SanitizeHiddenOcgs,
        ),
        (
            page_with_layer(
                "/Properties << /M << /Type /OCMD /P /AllOff /OCGs 5 0 R >> >>",
                "<< /Type /OCG /Name (L) >>",
            ),
            over(120.0, 120.0, 30.0, 30.0),
            Remedy::SanitizeHiddenOcgs,
        ),
        (
            page_with_undecodable("JPXDecode"),
            over(120.0, 120.0, 30.0, 30.0),
            Remedy::UnsupportedImageFallback,
        ),
        // Only the attempt to decode it shows that this one is damaged.
        (
            page_with_undecodable("DCTDecode"),
            over(120.0, 120.0, 30.0, 30.0),
            Remedy::UnsupportedImageFallback,
        ),
    ];
    for (original, plan, expected) in cases {
        let PdfErrorDetails::Unsupported {
            message,
            feature,
            remedy,
        } = refusal(&original, plan.clone())
        else {
            panic!("expected an unsupported feature for {expected:?}");
        };
        assert_eq!(remedy, Some(expected), "{message}");
        assert_eq!(message, format!("unsupported feature: {feature}"));
        let mut lifted = plan;
        match expected {
            Remedy::AllowInvalidatingSignatures => {
                lifted.allow_invalidating_signatures = Some(true);
            }
            Remedy::SanitizeHiddenOcgs => lifted.sanitize_hidden_ocgs = Some(true),
            Remedy::UnsupportedImageFallback => {
                lifted.unsupported_image_fallback = Some(UnsupportedImageFallback::Remove);
            }
        }
        PdfDocument::open(&original)
            .expect("opens")
            .apply_redactions(lifted)
            .unwrap_or_else(|error| panic!("{expected:?} does not lift it: {error}"));
    }
}

/// An inline image under a target is refused under every option.
#[test]
fn a_refusal_nothing_lifts_names_no_option() {
    let original = fixture("inline-image.pdf");
    let size = PdfDocument::open(&original)
        .expect("opens")
        .page_size(0)
        .expect("has a page");
    let plan = RedactionPlan {
        targets: vec![rect(0, 0.0, 0.0, size.width, size.height)],
        ..RedactionPlan::default()
    };
    let details = refusal(&original, plan);
    assert!(
        matches!(
            &details,
            PdfErrorDetails::Unsupported {
                remedy: None,
                feature,
                ..
            } if feature.contains("inline image")
        ),
        "{details:?}"
    );
}

/// `allowInvalidatingSignatures` accepts a signed document, but not one with
/// an XFA form, so its refusal must not name the option.
#[test]
fn a_signed_xfa_form_is_refused_without_a_vain_remedy() {
    let form = |xfa: &str| {
        numbered_pdf(&[
            (
                1,
                format!(
                    "<< /Type /Catalog /Pages 2 0 R \
                     /AcroForm << /Fields [5 0 R] /SigFlags 3 {xfa} >> >>"
                ),
            ),
            (2, text("<< /Type /Pages /Kids [3 0 R] /Count 1 >>")),
            (
                3,
                text(
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Contents 4 0 R \
                     /Resources << >> /Annots [5 0 R] >>",
                ),
            ),
            (4, stream_body("", "0 0 9 9 re f")),
            (
                5,
                text(
                    "<< /Type /Annot /Subtype /Widget /FT /Sig /T (S) /Rect [0 0 0 0] \
                     /P 3 0 R /V 6 0 R >>",
                ),
            ),
            (
                6,
                text(
                    "<< /Type /Sig /Filter /Adobe.PPKLite /SubFilter /adbe.pkcs7.detached \
                     /ByteRange [0 10 20 10] /Contents <3082AABB> >>",
                ),
            ),
            (7, stream_body("", "<xdp/>")),
        ])
    };
    let plan = |allow| RedactionPlan {
        targets: vec![rect(0, 0.0, 0.0, 9.0, 9.0)],
        allow_invalidating_signatures: allow,
        ..RedactionPlan::default()
    };
    let remedy_and_feature = |details| match details {
        PdfErrorDetails::Unsupported {
            remedy, feature, ..
        } => (remedy, feature),
        other => panic!("{other:?}"),
    };

    let (remedy, _) = remedy_and_feature(refusal(&form(""), plan(None)));
    assert_eq!(remedy, Some(Remedy::AllowInvalidatingSignatures));
    for allow in [None, Some(true)] {
        let (remedy, feature) = remedy_and_feature(refusal(&form("/XFA 7 0 R"), plan(allow)));
        assert_eq!(remedy, None, "{feature}");
        assert!(feature.contains("/XFA"), "{feature}");
        assert!(!feature.contains("set allow"), "{feature}");
    }
}

/// The document is fine, so none of these may be reported as `parse`.
#[test]
fn a_target_that_cannot_be_used_is_an_unsupported_option() {
    let quad = |x| RedactionTarget::Quad {
        page_index: 0,
        points: [Point::new(x, 2.5), POINTS[1], POINTS[2], POINTS[3]],
        label: None,
    };
    let targets = [
        rect(0, f64::NAN, 0.0, 9.0, 9.0),
        rect(0, 0.0, 0.0, f64::INFINITY, 9.0),
        rect(0, 20.0, 20.0, 0.0, 0.0),
        rect(0, 20.0, 20.0, 9.0, 0.0),
        rect(0, -1e300, 0.0, 2e300, 9.0),
        rect(0, 0.0, 1.1e12, 9.0, 9.0),
        quad(f64::NAN),
        quad(f64::NEG_INFINITY),
        quad(-1e30),
        RedactionTarget::QuadGroup {
            page_index: 0,
            quads: Vec::new(),
            label: None,
        },
    ];
    for target in targets {
        let plan = RedactionPlan {
            targets: vec![target.clone()],
            ..RedactionPlan::default()
        };
        let details = refusal(&fixture("simple-text.pdf"), plan);
        assert!(
            matches!(&details, PdfErrorDetails::UnsupportedOption { .. }),
            "{target:?}: {details:?}"
        );
    }
    // Far outside the page, and still a target like any other.
    PdfDocument::open(&fixture("simple-text.pdf"))
        .expect("opens")
        .apply_redactions(RedactionPlan {
            targets: vec![rect(0, -1e12, -1e12, 2e12, 2e12)],
            ..RedactionPlan::default()
        })
        .expect("applies");
}

/// A comment may have a rectangle without an extent. A target there has to be
/// one the engine takes.
#[test]
fn the_area_of_a_failed_check_is_never_empty() {
    for (area, expected) in [
        ([200, 20, 200, 20], [199.5, 19.5, 1.0, 1.0]),
        ([200, 20, 200, 40], [199.5, 20.0, 1.0, 20.0]),
        ([200, 20, 201, 21], [200.0, 20.0, 1.0, 1.0]),
    ] {
        let details = PdfErrorDetails::from(&PdfError::VerificationFailed {
            check: "residue",
            page_index: Some(0),
            reason: "reason",
            area: Some(area),
        });
        let [x, y, width, height] = expected;
        let expected = Rect {
            x,
            y,
            width,
            height,
        };
        assert!(
            matches!(&details, PdfErrorDetails::VerificationFailed { area: Some(area), .. }
                if *area == expected),
            "{details:?}"
        );
    }
}

#[test]
fn the_area_of_a_failed_check_is_a_rectangle_in_page_space() {
    let details = PdfErrorDetails::from(&PdfError::VerificationFailed {
        check: "residue",
        page_index: Some(3),
        reason: "reason",
        area: Some([-5, 20, 220, 41]),
    });
    let PdfErrorDetails::VerificationFailed {
        page_index, area, ..
    } = details
    else {
        panic!("{details:?}");
    };
    assert_eq!(page_index, Some(3));
    assert_eq!(
        area,
        Some(Rect {
            x: -5.0,
            y: 20.0,
            width: 225.0,
            height: 21.0
        })
    );
}
