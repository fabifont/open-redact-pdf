//! [`PdfError`] as plain data, for callers on the other side of JSON or wasm.

use pdf_graphics::Rect;
use pdf_objects::{PdfError, shortened};
use serde::{Deserialize, Serialize};

/// A [`PdfError`] with a stable `kind` and its parts in fields of their own.
///
/// The browser package throws this and `orp-devtool` prints it. A caller
/// branches on `kind` and the other fields; `message` is for people and may
/// change with any release.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum PdfErrorDetails {
    /// The bytes are no PDF, or a part of it cannot be read.
    Parse { message: String },
    /// The file contradicts itself.
    Corrupt { message: String },
    /// The file, or the place a target covers, needs something the engine
    /// does not do.
    Unsupported {
        message: String,
        /// The message without its prefix: what is not supported.
        feature: String,
        /// The plan option that lets this apply go ahead, at the cost its
        /// documentation names. Absent when none is known to.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remedy: Option<Remedy>,
    },
    /// The document has no such page.
    InvalidPageIndex { message: String, page_index: usize },
    /// The file refers to something it does not contain.
    MissingObject { message: String },
    /// A value in the plan, or a search pattern, that cannot be used.
    UnsupportedOption { message: String },
    /// The password or certificate does not open the document.
    InvalidPassword { message: String },
    /// The engine found its own result wrong and dropped it. The document is
    /// unchanged.
    VerificationFailed {
        message: String,
        /// One of `ledger`, `stillness`, `emptiness`, `mark`, `references`,
        /// `residue` and `layers`.
        check: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        page_index: Option<usize>,
        /// One of a fixed set of sentences. Never quotes the document.
        reason: String,
        /// Where the comment or form field is that the failure is about, in
        /// page space, at least 1 wide and high. For `residue`, a target
        /// there completes the plan.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        area: Option<Rect>,
    },
    /// The document asks for more memory or work than the limits allow.
    LimitExceeded {
        message: String,
        /// The name of the limit, such as `glyphs`.
        limit: String,
        allowed: u64,
    },
    /// The plan or options are not of the expected shape. No [`PdfError`]
    /// becomes this; it is for the layers that read plans from outside.
    InvalidInput { message: String },
}

/// The plan option that lifts a refusal, by its name in the plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Remedy {
    /// Set it to `true`; the signatures are removed.
    AllowInvalidatingSignatures,
    /// Set it to `true`; the hidden layers are removed.
    SanitizeHiddenOcgs,
    /// Set it to `"remove"`; the image goes as a whole.
    UnsupportedImageFallback,
}

impl From<&PdfError> for PdfErrorDetails {
    fn from(error: &PdfError) -> Self {
        let message = error.to_string();
        match error {
            PdfError::Parse(_) => Self::Parse { message },
            PdfError::Corrupt(_) => Self::Corrupt { message },
            PdfError::Unsupported(feature) => Self::Unsupported {
                message,
                feature: shortened(feature),
                remedy: remedy_for(feature),
            },
            PdfError::InvalidPageIndex(page_index) => Self::InvalidPageIndex {
                message,
                page_index: *page_index,
            },
            PdfError::MissingObject(_) => Self::MissingObject { message },
            PdfError::UnsupportedOption(_) => Self::UnsupportedOption { message },
            PdfError::InvalidPassword => Self::InvalidPassword { message },
            PdfError::LimitExceeded { limit, allowed, .. } => Self::LimitExceeded {
                message,
                limit: (*limit).to_string(),
                allowed: *allowed,
            },
            PdfError::VerificationFailed {
                check,
                page_index,
                reason,
                area,
            } => Self::VerificationFailed {
                message,
                check: (*check).to_string(),
                page_index: *page_index,
                reason: (*reason).to_string(),
                area: area.map(|[left, lower, right, upper]| {
                    let (x, width) = extent(left, right);
                    let (y, height) = extent(lower, upper);
                    Rect {
                        x,
                        y,
                        width,
                        height,
                    }
                }),
            },
        }
    }
}

/// Start and length of a side. An annotation may have none, and a target
/// without an extent is refused, so it gets the least one around its place.
fn extent(from: i32, to: i32) -> (f64, f64) {
    let length = f64::from(to) - f64::from(from);
    let missing = (1.0 - length).max(0.0);
    (f64::from(from) - missing / 2.0, length + missing)
}

/// `PdfError::Unsupported` holds only a sentence, so the refusals an option
/// lifts are told by theirs. A sentence that changes costs the caller the
/// hint and nothing else; `sdk_types.rs` applies each remedy to a real file.
pub(crate) fn remedy_for(feature: &str) -> Option<Remedy> {
    let is_partly_covered_image = || {
        let (page, rest) = feature.split_once(": ")?;
        Some(page.starts_with("page ") && rest.starts_with("image /"))
    };
    if feature.contains("set allowInvalidatingSignatures") {
        Some(Remedy::AllowInvalidatingSignatures)
    } else if feature.starts_with("documents with Optional Content ")
        || feature.starts_with("documents with /OCProperties /D /BaseState")
    {
        Some(Remedy::SanitizeHiddenOcgs)
    } else if is_partly_covered_image() == Some(true)
        || feature.starts_with("DCTDecode JPEG decode failed")
        || feature.contains("set unsupportedImageFallback")
    {
        Some(Remedy::UnsupportedImageFallback)
    } else {
        None
    }
}
