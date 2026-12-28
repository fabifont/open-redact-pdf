use pdf_objects::parser::MAX_OBJECT_NUMBER;
use pdf_objects::{PdfError, PdfFile, PdfResult, charge_for_saving, serialize_pdf};

/// Writes the whole document.
///
/// A redaction adds objects with numbers above all others, the deleted ones
/// included. A document that comes with the highest number there is has none
/// left for them, and what would be written is a file no reader has to open,
/// this engine included. One that would take more memory or time to write than
/// the limits allow is refused before the first byte.
pub fn save_document(file: &PdfFile) -> PdfResult<Vec<u8>> {
    if file.max_object_number > MAX_OBJECT_NUMBER {
        return Err(PdfError::Unsupported(format!(
            "the document has no object numbers left: a new object would be above {MAX_OBJECT_NUMBER}"
        )));
    }
    charge_for_saving(file)?;
    Ok(serialize_pdf(file))
}
