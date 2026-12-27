use pdf_objects::{PdfFile, PdfResult, serialize_pdf};

pub fn save_document(file: &PdfFile) -> PdfResult<Vec<u8>> {
    Ok(serialize_pdf(file))
}
