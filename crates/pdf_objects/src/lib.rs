mod ccitt;
pub mod crypto;
pub mod document;
pub mod error;
pub mod limits;
pub mod parser;
pub mod pubsec;
pub mod serializer;
pub mod signatures;
pub mod stream;
pub mod token;
pub mod types;

pub use document::{DocumentCatalog, PageInfo, ParsedDocument};
pub use error::{PdfError, PdfResult, shortened};
pub use limits::{Limit, ResourceLimits};
pub use parser::{
    PdfCredential, parse_pdf, parse_pdf_with_certificate, parse_pdf_with_credential,
    parse_pdf_with_password,
};
pub use serializer::{
    append_value, charge_for_saving, decode_name, escaped_length, serialize_dictionary,
    serialize_pdf, serialize_string, serialize_value,
};
pub use signatures::{
    MAX_FIELD_TREE_DEPTH, SignatureEntry, SignatureKind, SignatureScan, scan_signatures,
};
pub use stream::{decode_samples, decode_stream, flate_encode};
pub use types::{
    ObjectRef, ObjectTable, PdfDictionary, PdfFile, PdfObject, PdfStream, PdfString, PdfValue,
    SharedDictionary, StreamData, XrefEntry, XrefForm,
};
