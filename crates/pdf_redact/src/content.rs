//! Content streams as the apply pass rewrites them: operand access, the
//! operators it accepts, serialization, and writing a page's new stream.

use pdf_content::Operation;
use pdf_graphics::Matrix;
use pdf_objects::{
    PageInfo, PdfDictionary, PdfError, PdfFile, PdfObject, PdfResult, PdfStream, PdfValue,
    flate_encode, serialize_value,
};

/// Which content stream [`ensure_supported_operators`] is judging. The
/// two differ over exactly one operator, `BI`.
///
/// A page stream round-trips an inline image: the parser captures the
/// whole `BI ... ID ... EI` run verbatim, [`serialize_operations`] emits
/// those bytes back unchanged, and an inline image under a target is
/// refused by name during the image walk.
///
/// A Form stream gets no such promise. A Form is only re-serialized when
/// it has to be rewritten, and that rewrite already refuses every
/// intersecting Image XObject it meets rather than trust the nested
/// resource handling. An inline image inside a Form would round-trip
/// through the same serializer the page path uses, but no test pins
/// that combination and no geometry check guards it there, so it stays
/// out of the Form allowlist: a coverage decision, not a mechanical
/// necessity, and one a future task can lift by pinning the path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ContentScope {
    Page,
    Form,
}

pub(crate) fn ensure_supported_operators(
    operations: &[Operation],
    scope: ContentScope,
) -> PdfResult<()> {
    // PDF § 7.8.2 lets a BX/EX compatibility section enclose operators that
    // a conforming reader may ignore. Within such a section we still require
    // every operator we recognize to be one we can redact safely, but any
    // unrecognized operator is passed through — matching what a viewer does
    // — so a page that is otherwise supported isn't rejected outright.
    let mut compat_depth: u32 = 0;
    for operation in operations {
        let op = operation.operator.as_str();
        if op == "BX" {
            compat_depth = compat_depth.saturating_add(1);
            continue;
        }
        if op == "EX" {
            compat_depth = compat_depth.saturating_sub(1);
            continue;
        }
        let supported = matches!(
            op,
            // Graphics state
            "q" | "Q" | "cm" | "gs" | "w" | "J" | "j" | "M" | "d" | "ri" | "i"
            // Text state & operators
            | "BT" | "ET" | "Tf" | "Tm" | "Td" | "TD" | "T*"
            | "Tc" | "Tw" | "TL" | "Ts" | "Tz" | "Tr"
            | "Tj" | "TJ" | "'" | "\""
            // Path construction
            | "m" | "l" | "c" | "v" | "y" | "h" | "re"
            // Path painting
            | "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" | "n"
            // Clipping
            | "W" | "W*"
            // Color (device + general)
            | "rg" | "RG" | "g" | "G" | "k" | "K"
            | "cs" | "CS" | "sc" | "SC" | "scn" | "SCN"
            // XObjects
            | "Do"
            // Marked content (safe passthrough)
            | "BMC" | "BDC" | "EMC" | "MP" | "DP"
        ) || (op == "BI" && scope == ContentScope::Page);
        if !supported && compat_depth == 0 {
            return Err(PdfError::Unsupported(format!(
                "operator {} is not supported on redacted pages",
                operation.operator
            )));
        }
    }
    Ok(())
}

/// Wrap the rewritten page content in `q` / `Q` so any state
/// it leaves behind — clipping path, CTM, colour — is
/// discarded before the overlay paints. Without this wrap a
/// rounded clipping path active at the end of the content
/// (common when an Image XObject was placed inside a
/// `... W n /Im1 Do ...` block whose `Q` was malformed or
/// missing) silently re-clips every overlay rectangle to the
/// image's shape, defeating the redaction visual.
pub(crate) fn wrap_page_content(serialized_ops: &[u8], content_bytes: &mut Vec<u8>) {
    content_bytes.extend_from_slice(b"q\n");
    content_bytes.extend_from_slice(serialized_ops);
    content_bytes.extend_from_slice(b"\nQ\n");
}

pub(crate) fn write_page_contents_without_removal(
    file: &mut PdfFile,
    pages: &mut [PageInfo],
    page_index: usize,
    bytes: Vec<u8>,
) -> PdfResult<()> {
    let page = pages
        .get_mut(page_index)
        .ok_or(PdfError::InvalidPageIndex(page_index))?;

    let content_ref = file.allocate_object_ref();
    let mut dict = PdfDictionary::new();
    // FlateDecode-compress the rewritten content stream so the saved PDF does
    // not bloat with plaintext bytes. If compression fails for any reason,
    // fall back to writing the raw bytes.
    let (data, filter) = match flate_encode(&bytes) {
        Ok(compressed) => (compressed, true),
        Err(_) => (bytes, false),
    };
    if filter {
        dict.insert("Filter".to_string(), PdfValue::Name("FlateDecode".into()));
    }
    file.insert_object(content_ref, PdfObject::Stream(PdfStream { dict, data }));
    if let PdfObject::Value(PdfValue::Dictionary(dictionary)) =
        file.get_object_mut(page.page_ref)?
    {
        dictionary.insert("Contents".to_string(), PdfValue::Reference(content_ref));
    }
    page.content_refs = vec![content_ref];
    Ok(())
}

pub(crate) fn serialize_operations(operations: &[Operation]) -> Vec<u8> {
    let mut output: Vec<u8> = Vec::new();
    for operation in operations {
        // An inline image is carried verbatim. `parse_content_stream`
        // captures the whole `BI ... ID ... EI` run as a single opaque
        // operand precisely because its payload is not a PDF string:
        // handing it to `serialize_value` would emit it as a string
        // literal and destroy the image.
        if operation.operator == "BI" {
            if let [PdfValue::String(raw)] = &operation.operands[..] {
                output.extend_from_slice(&raw.0);
                output.push(b'\n');
                continue;
            }
        }
        for operand in &operation.operands {
            output.extend_from_slice(serialize_value(operand).as_bytes());
            output.push(b' ');
        }
        output.extend_from_slice(operation.operator.as_bytes());
        output.push(b'\n');
    }
    output
}

pub(crate) fn matrix_from_operands(operands: &[PdfValue]) -> PdfResult<Matrix> {
    if operands.len() != 6 {
        return Err(PdfError::Corrupt("cm expects six operands".to_string()));
    }
    Ok(Matrix {
        a: operands[0]
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("cm operand is not numeric".to_string()))?,
        b: operands[1]
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("cm operand is not numeric".to_string()))?,
        c: operands[2]
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("cm operand is not numeric".to_string()))?,
        d: operands[3]
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("cm operand is not numeric".to_string()))?,
        e: operands[4]
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("cm operand is not numeric".to_string()))?,
        f: operands[5]
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("cm operand is not numeric".to_string()))?,
    })
}

pub(crate) fn operand_number(operation: &Operation, index: usize) -> PdfResult<f64> {
    operation
        .operands
        .get(index)
        .and_then(PdfValue::as_number)
        .ok_or_else(|| PdfError::Corrupt(format!("operand {index} is not numeric")))
}

pub(crate) fn operand_name(operation: &Operation, index: usize) -> PdfResult<&str> {
    operation
        .operands
        .get(index)
        .and_then(PdfValue::as_name)
        .ok_or_else(|| PdfError::Corrupt(format!("operand {index} is not a name")))
}

pub(crate) fn format_number(value: f64) -> String {
    if value.fract().abs() < 1e-6 {
        format!("{:.0}", value)
    } else {
        let mut string = format!("{value:.4}");
        while string.ends_with('0') {
            string.pop();
        }
        if string.ends_with('.') {
            string.pop();
        }
        string
    }
}

#[cfg(test)]
mod tests {
    use super::{ContentScope, ensure_supported_operators};
    use pdf_content::Operation;
    use pdf_objects::{PdfString, PdfValue};

    #[test]
    fn accepts_common_graphics_state_operators() {
        let operations = vec![
            Operation {
                operator: "j".to_string(),
                operands: vec![],
            },
            Operation {
                operator: "J".to_string(),
                operands: vec![],
            },
            Operation {
                operator: "M".to_string(),
                operands: vec![],
            },
            Operation {
                operator: "d".to_string(),
                operands: vec![],
            },
            Operation {
                operator: "ri".to_string(),
                operands: vec![],
            },
            Operation {
                operator: "i".to_string(),
                operands: vec![],
            },
        ];

        ensure_supported_operators(&operations, ContentScope::Page)
            .expect("operators should be supported");
    }

    #[test]
    fn bx_ex_compat_section_masks_unknown_operator() {
        // Unknown operator `sh` outside a BX/EX section is rejected so the
        // engine never silently drops a paint call that would leave visible
        // content behind.
        let outside = vec![Operation {
            operator: "sh".to_string(),
            operands: vec![],
        }];
        assert!(ensure_supported_operators(&outside, ContentScope::Page).is_err());

        // Inside a BX/EX compatibility section the same operator is allowed
        // through, matching the PDF § 7.8.2 rule that conforming readers
        // may ignore unrecognized operators in that context.
        let inside = vec![
            Operation {
                operator: "BX".to_string(),
                operands: vec![],
            },
            Operation {
                operator: "sh".to_string(),
                operands: vec![],
            },
            Operation {
                operator: "EX".to_string(),
                operands: vec![],
            },
        ];
        ensure_supported_operators(&inside, ContentScope::Page)
            .expect("unknown operator inside BX/EX should be accepted");

        // Once the BX/EX section closes, the same unknown operator is again
        // rejected.
        let after = vec![
            Operation {
                operator: "BX".to_string(),
                operands: vec![],
            },
            Operation {
                operator: "EX".to_string(),
                operands: vec![],
            },
            Operation {
                operator: "sh".to_string(),
                operands: vec![],
            },
        ];
        assert!(ensure_supported_operators(&after, ContentScope::Page).is_err());
    }

    #[test]
    fn inline_images_are_supported_on_pages_but_not_inside_forms() {
        let operations = vec![Operation {
            operator: "BI".to_string(),
            operands: vec![PdfValue::String(PdfString(b"BI /W 1 ID \xff EI".to_vec()))],
        }];
        // A page re-serializes the captured run verbatim, so the image
        // survives a redaction that does not touch it.
        ensure_supported_operators(&operations, ContentScope::Page)
            .expect("a page round-trips an inline image");
        // A Form rewrite has no such pinned path, so it refuses rather
        // than emit bytes nothing checks.
        assert!(
            ensure_supported_operators(&operations, ContentScope::Form).is_err(),
            "a Form that has to be rewritten must refuse an inline image"
        );
    }
}
