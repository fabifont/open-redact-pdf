use std::cell::RefCell;
use std::collections::BTreeMap;

use open_redact_pdf::{
    PdfCredential, PdfDocument, PdfError, RedactionPlan, ResourceLimits, SearchOptions,
};
use wasm_bindgen::prelude::*;

#[wasm_bindgen]
pub struct PdfHandle {
    document: RefCell<PdfDocument>,
}

#[wasm_bindgen(js_name = openPdf)]
pub fn open_pdf(input: Vec<u8>) -> Result<PdfHandle, JsValue> {
    let document = PdfDocument::open(&input).map_err(to_js_error)?;
    Ok(PdfHandle {
        document: RefCell::new(document),
    })
}

#[wasm_bindgen(js_name = openPdfWithPassword)]
pub fn open_pdf_with_password(input: Vec<u8>, password: String) -> Result<PdfHandle, JsValue> {
    let document =
        PdfDocument::open_with_password(&input, password.as_bytes()).map_err(to_js_error)?;
    Ok(PdfHandle {
        document: RefCell::new(document),
    })
}

#[wasm_bindgen(js_name = openPdfWithCertificate)]
pub fn open_pdf_with_certificate(
    input: Vec<u8>,
    cert_der: Vec<u8>,
    private_key_der: Vec<u8>,
) -> Result<PdfHandle, JsValue> {
    let document = PdfDocument::open_with_certificate(&input, &cert_der, &private_key_der)
        .map_err(to_js_error)?;
    Ok(PdfHandle {
        document: RefCell::new(document),
    })
}

/// Opens a PDF under limits of the caller's choice on the memory and work it
/// may take. `limits` is an object with some of the fields of
/// `ResourceLimits` in camel case; those left out keep their defaults.
///
/// The certificate counts when there is one, and the password otherwise. A
/// document that is not encrypted needs neither.
#[wasm_bindgen(js_name = openPdfWithLimits)]
pub fn open_pdf_with_limits(
    input: Vec<u8>,
    limits: JsValue,
    password: Option<String>,
    cert_der: Option<Vec<u8>>,
    private_key_der: Option<Vec<u8>>,
) -> Result<PdfHandle, JsValue> {
    // Through a map, because a struct is only asked for the fields it has: a
    // misspelled one would be ignored without a word.
    let fields: BTreeMap<String, u64> = serde_wasm_bindgen::from_value(limits)
        .map_err(|error| JsValue::from_str(&error.to_string()))?;
    let mut limits = ResourceLimits::default();
    for (name, value) in fields {
        if !limits.set(&name, value) {
            let error = PdfError::UnsupportedOption(format!("there is no limit {name}"));
            return Err(to_js_error(error));
        }
    }
    let credential = match (&cert_der, &private_key_der) {
        (Some(cert_der), Some(private_key_der)) => PdfCredential::Certificate {
            cert_der,
            private_key_der,
        },
        _ => PdfCredential::Password(password.as_deref().unwrap_or("").as_bytes()),
    };
    let document =
        PdfDocument::open_with_limits(&input, credential, limits).map_err(to_js_error)?;
    Ok(PdfHandle {
        document: RefCell::new(document),
    })
}

#[wasm_bindgen(js_name = getPageCount)]
pub fn get_page_count(handle: &PdfHandle) -> usize {
    handle.document.borrow().page_count()
}

#[wasm_bindgen(js_name = getPageSize)]
pub fn get_page_size(handle: &PdfHandle, page_index: usize) -> Result<JsValue, JsValue> {
    let page_size = handle
        .document
        .borrow()
        .page_size(page_index)
        .map_err(to_js_error)?;
    serde_wasm_bindgen::to_value(&page_size).map_err(|error| JsValue::from_str(&error.to_string()))
}

#[wasm_bindgen(js_name = extractText)]
pub fn extract_text(handle: &PdfHandle, page_index: usize) -> Result<JsValue, JsValue> {
    let page_text = handle
        .document
        .borrow()
        .extract_text(page_index)
        .map_err(to_js_error)?;
    serde_wasm_bindgen::to_value(&page_text).map_err(|error| JsValue::from_str(&error.to_string()))
}

#[wasm_bindgen(js_name = getPageGlyphs)]
pub fn get_page_glyphs(handle: &PdfHandle, page_index: usize) -> Result<JsValue, JsValue> {
    let glyphs = handle
        .document
        .borrow()
        .page_glyphs(page_index)
        .map_err(to_js_error)?;
    serde_wasm_bindgen::to_value(&glyphs).map_err(|error| JsValue::from_str(&error.to_string()))
}

/// Reports the document's digital signatures.
///
/// Computed on demand rather than cached, because `applyRedactions` can
/// remove signatures and a cached answer would go stale.
#[wasm_bindgen(js_name = getSignatures)]
pub fn get_signatures(handle: &PdfHandle) -> Result<JsValue, JsValue> {
    let signatures = handle.document.borrow().signatures().map_err(to_js_error)?;
    serde_wasm_bindgen::to_value(&signatures).map_err(|error| JsValue::from_str(&error.to_string()))
}

/// Searches a page, optionally under `SearchOptions`.
///
/// `options` is optional on the JS side: `undefined` and `null` both mean
/// the defaults. The check has to be explicit because
/// `serde_wasm_bindgen` deserializes `undefined` into an error rather than
/// into a `Default`, so an omitted fourth argument would otherwise throw.
#[wasm_bindgen(js_name = searchText)]
pub fn search_text(
    handle: &PdfHandle,
    page_index: usize,
    query: String,
    options: JsValue,
) -> Result<JsValue, JsValue> {
    let options: SearchOptions = if options.is_undefined() || options.is_null() {
        SearchOptions::default()
    } else {
        serde_wasm_bindgen::from_value(options)
            .map_err(|error| JsValue::from_str(&error.to_string()))?
    };
    let matches = handle
        .document
        .borrow()
        .search_text_with_options(page_index, &query, &options)
        .map_err(to_js_error)?;
    serde_wasm_bindgen::to_value(&matches).map_err(|error| JsValue::from_str(&error.to_string()))
}

/// Searches a page with a regular expression, optionally under
/// `SearchOptions`.
///
/// `options` is optional in the same way `searchText`'s is, and for the
/// same reason.
///
/// Three things throw rather than returning no matches, because the
/// engine refuses to answer "no matches" to a question it cannot ask: a
/// pattern that does not compile, a pattern whose compiled form exceeds
/// the size cap, and a pattern that can *only* match text containing a
/// newline. That last test is on what the pattern compiled to, not on
/// how it was typed, and only patterns with no newline-free match at all
/// are refused: `\n`, `\x0a` and `[\n]` throw, while `[^\n]+`, `.`,
/// `(?s).`, `\s` and `\D` are all accepted and search normally.
///
/// The size cap is on the compiled program, not on how long the search
/// runs. A small pattern can pass it and still take seconds on a large
/// page, and this call is synchronous, so run it in a worker when the tab
/// has to stay responsive.
#[wasm_bindgen(js_name = searchRegex)]
pub fn search_regex(
    handle: &PdfHandle,
    page_index: usize,
    pattern: String,
    options: JsValue,
) -> Result<JsValue, JsValue> {
    let options: SearchOptions = if options.is_undefined() || options.is_null() {
        SearchOptions::default()
    } else {
        serde_wasm_bindgen::from_value(options)
            .map_err(|error| JsValue::from_str(&error.to_string()))?
    };
    let matches = handle
        .document
        .borrow()
        .search_regex(page_index, &pattern, &options)
        .map_err(to_js_error)?;
    serde_wasm_bindgen::to_value(&matches).map_err(|error| JsValue::from_str(&error.to_string()))
}

#[wasm_bindgen(js_name = applyRedactions)]
pub fn apply_redactions(handle: &PdfHandle, plan: JsValue) -> Result<JsValue, JsValue> {
    let plan: RedactionPlan = serde_wasm_bindgen::from_value(plan)
        .map_err(|error| JsValue::from_str(&error.to_string()))?;
    let report = handle
        .document
        .borrow_mut()
        .apply_redactions(plan)
        .map_err(to_js_error)?;
    serde_wasm_bindgen::to_value(&report).map_err(|error| JsValue::from_str(&error.to_string()))
}

#[wasm_bindgen(js_name = savePdf)]
pub fn save_pdf(handle: &PdfHandle) -> Result<Vec<u8>, JsValue> {
    handle.document.borrow().save().map_err(to_js_error)
}

fn to_js_error(error: PdfError) -> JsValue {
    JsValue::from_str(&error.to_string())
}
