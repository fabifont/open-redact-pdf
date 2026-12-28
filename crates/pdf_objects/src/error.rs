use std::error::Error;
use std::fmt::{Display, Formatter};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PdfError {
    Parse(String),
    Corrupt(String),
    Unsupported(String),
    InvalidPageIndex(usize),
    MissingObject(String),
    UnsupportedOption(String),
    InvalidPassword,
    /// The file asks for more than [`crate::ResourceLimits`] allows. The
    /// limits can be raised for a document that is really that large; the
    /// defaults keep a browser tab alive.
    LimitExceeded {
        /// The field of the limits, as JSON spells it: `glyphs`.
        limit: &'static str,
        /// What it counts: `glyphs on a page`.
        noun: &'static str,
        allowed: u64,
    },
    /// The engine checked what an apply made and found it wrong. The
    /// document is unchanged.
    ///
    /// This is a fault of the engine or a shape of file it does not get
    /// right. The reason is one of a fixed set of sentences, so it cannot
    /// have any content of the document in it.
    VerificationFailed {
        /// One of `ledger`, `stillness`, `emptiness`, `mark`, `references`,
        /// `residue` and `layers`.
        check: &'static str,
        /// `None` when it is not about one page.
        page_index: Option<usize>,
        reason: &'static str,
        /// Where on the page the annotation is that the failure is about:
        /// the left, lower, right and upper edge in page space, rounded
        /// outward. When its text repeats what was removed, a target there makes
        /// the plan complete.
        area: Option<[i32; 4]>,
    },
}

pub type PdfResult<T> = Result<T, PdfError>;

impl Display for PdfError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            PdfError::Parse(message) => write!(f, "parse error: {message}"),
            PdfError::Corrupt(message) => write!(f, "corrupt pdf: {message}"),
            PdfError::Unsupported(message) => write!(f, "unsupported feature: {message}"),
            PdfError::InvalidPageIndex(index) => write!(f, "invalid page index: {index}"),
            PdfError::MissingObject(message) => write!(f, "missing object: {message}"),
            PdfError::UnsupportedOption(message) => write!(f, "unsupported option: {message}"),
            PdfError::LimitExceeded {
                limit,
                noun,
                allowed,
            } => write!(
                f,
                "resource limit exceeded: more than {allowed} {noun} ({limit})"
            ),
            PdfError::VerificationFailed {
                check,
                page_index,
                reason,
                area,
            } => {
                write!(f, "verification failed ({check}): ")?;
                if let Some(page_index) = page_index {
                    write!(f, "page {page_index}: ")?;
                }
                f.write_str(reason)?;
                match area {
                    Some([left, lower, right, upper]) => {
                        write!(f, " (from {left}, {lower} to {right}, {upper})")
                    }
                    None => Ok(()),
                }
            }
            PdfError::InvalidPassword => write!(
                f,
                "invalid password: the supplied password does not authenticate as the user or owner password for this document"
            ),
        }
    }
}

impl Error for PdfError {}
