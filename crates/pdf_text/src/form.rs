//! How a Form XObject is placed and what its names mean. Extraction and the
//! apply pass both read Forms, and a Form only one of them can place is one
//! whose text a target misses, so there is one reader for both.

use pdf_graphics::Matrix;
use pdf_objects::{PdfDictionary, PdfError, PdfFile, PdfResult, PdfValue};

/// The resolved entry `key`, or `None` when it is absent. Null is absent
/// (ISO 32000-1 7.3.7), and so is a reference to an object that is not in
/// the file (7.3.10).
fn present<'a>(
    file: &'a PdfFile,
    dict: &'a PdfDictionary,
    key: &str,
) -> PdfResult<Option<&'a PdfValue>> {
    match dict.get(key).map(|value| file.resolve(value)) {
        None | Some(Ok(PdfValue::Null) | Err(PdfError::MissingObject(_))) => Ok(None),
        Some(value) => value.map(Some),
    }
}

/// The `/Matrix` of a Form, the identity when it has none.
pub fn form_matrix(file: &PdfFile, dict: &PdfDictionary) -> PdfResult<Matrix> {
    let Some(PdfValue::Array(values)) = present(file, dict, "Matrix")? else {
        return Ok(Matrix::identity());
    };
    let mut numbers = [0.0; 6];
    if values.len() != numbers.len() {
        return Err(PdfError::Corrupt(
            "Matrix array must have six numeric entries".to_string(),
        ));
    }
    for (slot, value) in numbers.iter_mut().zip(values) {
        *slot = file
            .resolve(value)
            .ok()
            .and_then(PdfValue::as_number)
            .ok_or_else(|| PdfError::Corrupt("Matrix entry is not a number".to_string()))?;
    }
    let [a, b, c, d, e, f] = numbers;
    Ok(Matrix { a, b, c, d, e, f })
}

/// The `/Resources` of a Form. A Form without them uses those of the
/// content stream that draws it (ISO 32000-1 7.8.3).
pub fn form_resources<'a>(
    file: &'a PdfFile,
    dict: &'a PdfDictionary,
) -> PdfResult<Option<&'a PdfDictionary>> {
    present(file, dict, "Resources")?
        .map(|value| file.resolve_dict(value))
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::{form_matrix, form_resources};
    use pdf_objects::{ObjectRef, PdfDictionary, PdfFile, PdfObject, PdfValue, XrefForm};

    fn file(objects: &[(u32, PdfValue)]) -> PdfFile {
        PdfFile {
            version: "1.7".to_string(),
            objects: objects
                .iter()
                .map(|(id, value)| (ObjectRef::new(*id, 0), PdfObject::Value(value.clone())))
                .collect(),
            trailer: PdfDictionary::new(),
            max_object_number: 9,
            xref_form: XrefForm::Classic,
        }
    }

    fn dict(key: &str, value: PdfValue) -> PdfDictionary {
        PdfDictionary::from([(key.to_string(), value)])
    }

    fn reference(id: u32) -> PdfValue {
        PdfValue::Reference(ObjectRef::new(id, 0))
    }

    #[test]
    fn matrix_elements_may_be_references() {
        let mut elements: Vec<PdfValue> = (1..=6).map(PdfValue::Integer).collect();
        elements[4] = reference(1);
        let file = file(&[(1, PdfValue::Number(72.5)), (2, PdfValue::Array(elements))]);
        let matrix = form_matrix(&file, &dict("Matrix", reference(2))).expect("a legal matrix");
        assert_eq!((matrix.a, matrix.e, matrix.f), (1.0, 72.5, 6.0));
    }

    #[test]
    fn a_missing_matrix_is_the_identity_and_a_broken_one_an_error() {
        let file = file(&[]);
        assert!(form_matrix(&file, &dict("Matrix", reference(7))).is_ok_and(|m| m.a == 1.0));
        let broken = PdfValue::Array(vec![PdfValue::Name("x".to_string()); 6]);
        assert!(form_matrix(&file, &dict("Matrix", broken)).is_err());
    }

    #[test]
    fn missing_resources_are_no_resources() {
        let file = file(&[(1, PdfValue::Null)]);
        for value in [PdfValue::Null, reference(1), reference(7)] {
            assert!(matches!(
                form_resources(&file, &dict("Resources", value)),
                Ok(None)
            ));
        }
    }
}
