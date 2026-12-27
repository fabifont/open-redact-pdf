//! Redaction coverage: the engine refusing its own broken output, and a
//! refused apply changing nothing.

mod common;

use common::{numbered_pdf, rect, stream_body};
use open_redact_pdf::{PdfDocument, RedactionPlan, RedactionTarget};

/// Two pages that say "Nora Quill" at (20, 100). `second` is drawn after it
/// on the second one.
fn two_pages(second: &str) -> Vec<u8> {
    let text = "BT /F1 12 Tf 20 100 Td (Nora Quill) Tj ET";
    let page = |contents: u32| {
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents {contents} 0 R \
             /Resources << /Font << /F1 7 0 R >> >> >>"
        )
    };
    let font = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>";
    numbered_pdf(&[
        (
            1,
            "<< /Type /Catalog /Pages 2 0 R /Lang (en) >>".to_string(),
        ),
        (
            2,
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_string(),
        ),
        (3, page(5)),
        (4, page(6)),
        (5, stream_body("", text)),
        (6, stream_body("", &format!("{text} {second}"))),
        (7, font.to_string()),
    ])
}

/// The plan strips and rewrites whatever it can besides the text.
fn thorough(targets: Vec<RedactionTarget>) -> RedactionPlan {
    RedactionPlan {
        targets,
        overlay_text: Some("gone".to_string()),
        strip_metadata: Some(true),
        strip_attachments: Some(true),
        strip_navigation: Some(true),
        allow_invalidating_signatures: Some(true),
        ..Default::default()
    }
}

#[test]
fn a_refused_apply_leaves_the_document_as_it_was() {
    // The first page is rewritten long before the operator on the second
    // one is met.
    let bytes = two_pages("/Sh1 sh");
    let mut document = PdfDocument::open(&bytes).expect("opens");
    let before = document.save().expect("saves");
    let glyphs = document.page_glyphs(0).expect("extracts").len();
    let both = [0, 1].map(|page| rect(page, 18.0, 98.0, 60.0, 12.0));
    let error = document
        .apply_redactions(thorough(both.to_vec()))
        .expect_err("`sh` is not supported");
    assert!(error.to_string().contains("operator sh"), "{error}");
    assert_eq!(document.save().expect("saves"), before);
    assert_eq!(document.page_glyphs(0).expect("extracts").len(), glyphs);

    // And it takes another plan.
    let [first, _] = both;
    let report = document
        .apply_redactions(thorough(vec![first]))
        .expect("the first page alone applies");
    assert_eq!(report.text_glyphs_removed, 10);
    assert_ne!(document.save().expect("saves"), before);
}
