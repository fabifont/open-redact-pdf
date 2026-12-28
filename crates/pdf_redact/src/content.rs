//! Content streams as the apply pass rewrites them: operand access, the
//! operators it accepts, serialization, and writing a page's new stream.

use std::collections::BTreeMap;

use pdf_content::{Operation, PaintOperator, parse_content_stream};
use pdf_graphics::Matrix;
use pdf_objects::{
    ObjectRef, PageInfo, PdfDictionary, PdfError, PdfFile, PdfObject, PdfResult, PdfStream,
    PdfValue, append_value, decode_stream, escaped_length, flate_encode,
    limits::{Limit, charge},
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
            // Text between two operators is read as one when its parenthesis
            // is lost, so only what can be an operator is repeated.
            let is_word = op.len() <= 3 && op.bytes().all(|byte| byte.is_ascii_alphanumeric());
            return Err(PdfError::Unsupported(if is_word {
                format!("operator {op} is not supported on redacted pages")
            } else {
                "an operator that PDF does not have is not supported on redacted pages".to_string()
            }));
        }
    }
    Ok(())
}

/// The page's operations between a `q` and a `Q`, so that whatever state
/// they leave behind (clip, CTM, colour, soft mask) is gone when the mark is
/// painted after them.
pub(crate) fn wrapped_page_content(operations: &[Operation]) -> PdfResult<Vec<u8>> {
    let mut output = room_for(operations)?;
    output.extend_from_slice(b"q\n");
    let mut content = balanced_content(operations, output).bytes;
    content.extend_from_slice(b"Q\n");
    Ok(content)
}

struct BalancedContent {
    bytes: Vec<u8>,
    /// Some `Q` or `EMC` had nothing to end and was left out.
    dropped_end: bool,
    /// Some marked content was still open at the end.
    closed_mark: bool,
    /// Some of it belongs to a layer.
    closed_layer: bool,
}

/// `operations` as a stream that neither closes what it did not open nor
/// leaves anything open, and draws the same.
///
/// A `Q` without a `q` is left out. It is not legal (ISO 32000-1 8.4.2) and
/// renderers ignore it, but in a `q ... Q` of ours it would restore the
/// state the page began with. An `EMC` that ends nothing is left out too. In
/// what a page draws it could end marked content of the page or of a Form
/// around it. What the content leaves open is closed at its
/// end, where it can no longer change how the page is drawn: a path the mark
/// would fill along, a text object, marked content whose layer could hide
/// the mark, and each saved state.
///
/// It is written behind what `bytes` has already.
fn balanced_content(operations: &[Operation], mut bytes: Vec<u8>) -> BalancedContent {
    let mut saves = 0usize;
    // Whether each open marked content belongs to a layer.
    let mut marks = Vec::new();
    let mut in_text = false;
    let mut in_path = false;
    let mut dropped_end = false;
    for operation in operations {
        match operation.operator.as_str() {
            "q" => saves += 1,
            "Q" if saves == 0 => {
                dropped_end = true;
                continue;
            }
            "Q" => saves -= 1,
            "BT" => in_text = true,
            "ET" => in_text = false,
            "BMC" | "BDC" => {
                let tag = operation.operands.first().and_then(PdfValue::as_name);
                marks.push(tag == Some("OC"));
            }
            "EMC" => {
                if marks.pop().is_none() {
                    dropped_end = true;
                    continue;
                }
            }
            "m" | "l" | "c" | "v" | "y" | "h" | "re" => in_path = true,
            operator if PaintOperator::from_operator(operator).is_some() => in_path = false,
            _ => {}
        }
        write_operation(&mut bytes, operation);
    }
    if in_path {
        bytes.extend_from_slice(b"n\n");
    }
    if in_text {
        bytes.extend_from_slice(b"ET\n");
    }
    bytes.extend_from_slice(&b"EMC\n".repeat(marks.len()));
    bytes.extend_from_slice(&b"Q\n".repeat(saves));
    BalancedContent {
        bytes,
        dropped_end,
        closed_mark: !marks.is_empty(),
        closed_layer: marks.contains(&true),
    }
}

/// How deep the streams a page draws may be nested. Extraction refuses
/// nested Forms long before.
const MAX_DRAWN_STREAM_DEPTH: usize = 32;

/// Balances the streams that `operations` draw, nested ones included: Forms,
/// the groups of soft masks, and tiling patterns. Returns whether a viewer
/// can draw the page in another way than before because of it.
///
/// Extraction and poppler give each of them a state of its own, so a fault
/// in it stays there. Others let it reach the page. In pdf.js a `Q` without
/// a `q` restores what the page saved, which undoes the `q` around the page
/// content and puts the mark in another place, or stops the page from being
/// drawn at all when it is in a soft mask. In pdf.js and Ghostscript marked
/// content left open goes on after the stream, and a hidden layer hides the
/// mark. An `EMC` in the page would come too late: pdf.js skips the end of a
/// Form or group while a layer hides it, and with it the `Q` that belongs
/// there. For the same reason an `EMC` too many must not end a layer of the
/// caller halfway through a group.
pub(crate) fn balance_drawn_streams(
    file: &mut PdfFile,
    operations: &[Operation],
    resources: &PdfDictionary,
) -> PdfResult<bool> {
    let mut balanced = BTreeMap::new();
    collect_unbalanced_streams(file, operations, &mut vec![resources], &mut balanced, 0)?;
    let mut may_look_different = false;
    for (stream_ref, content) in balanced {
        let (Some(content), PdfObject::Stream(stream)) =
            (content, file.get_object_mut(stream_ref)?)
        else {
            continue;
        };
        may_look_different |= content.dropped_end || content.closed_layer;
        stream.dict.remove("Length");
        stream.dict.remove("DecodeParms");
        set_flate_data(stream, content.bytes);
    }
    Ok(may_look_different)
}

/// Fills `visited` with every stream drawn, and its new content where it
/// needs one. `scopes` holds the resources in reach, the innermost last.
fn collect_unbalanced_streams<'a>(
    file: &'a PdfFile,
    operations: &[Operation],
    scopes: &mut Vec<&'a PdfDictionary>,
    visited: &mut BTreeMap<ObjectRef, Option<BalancedContent>>,
    depth: usize,
) -> PdfResult<()> {
    if depth > MAX_DRAWN_STREAM_DEPTH {
        return Err(PdfError::Unsupported(format!(
            "Forms, soft masks and patterns nested more than {MAX_DRAWN_STREAM_DEPTH} deep are \
             not supported on redacted pages"
        )));
    }
    for operation in operations {
        let Some(stream_ref) = drawn_stream(file, operation, scopes) else {
            continue;
        };
        if visited.contains_key(&stream_ref) {
            continue;
        }
        visited.insert(stream_ref, None);
        let Ok(PdfObject::Stream(stream)) = file.get_object(stream_ref) else {
            continue;
        };
        // Extraction has read every Form the page draws and refused what it
        // cannot read. Nothing has read a mask or a pattern: one that is
        // broken is no reason to refuse the page.
        let Ok(content) = decode_stream(stream).and_then(|data| parse_content_stream(&data)) else {
            continue;
        };
        let own = stream.dict.get("Resources");
        let own = own.and_then(|value| file.resolve_dict(value).ok());
        scopes.extend(own);
        collect_unbalanced_streams(file, &content.operations, scopes, visited, depth + 1)?;
        if own.is_some() {
            scopes.pop();
        }
        let content = balanced_content(&content.operations, room_for(&content.operations)?);
        if content.dropped_end || content.closed_mark {
            visited.insert(stream_ref, Some(content));
        }
    }
    Ok(())
}

/// The content stream that `operation` draws: a Form, the group of the soft
/// mask it sets, or the tiling pattern it selects.
pub(crate) fn drawn_stream(
    file: &PdfFile,
    operation: &Operation,
    scopes: &[&PdfDictionary],
) -> Option<ObjectRef> {
    let category = match operation.operator.as_str() {
        "Do" => "XObject",
        "gs" => "ExtGState",
        "scn" | "SCN" => "Pattern",
        _ => return None,
    };
    let name = operation.operands.last()?.as_name()?;
    let named = scopes.iter().rev().find_map(|resources| {
        let entries = file.resolve_dict(resources.get(category)?).ok()?;
        entries.get(name)
    })?;
    let drawn = if category == "ExtGState" {
        let mask = file.resolve_dict(named).ok()?.get("SMask")?;
        file.resolve_dict(mask).ok()?.get("G")?
    } else {
        named
    };
    let PdfValue::Reference(stream_ref) = drawn else {
        return None;
    };
    let Ok(PdfObject::Stream(stream)) = file.get_object(*stream_ref) else {
        return None;
    };
    let subtype = stream.dict.get("Subtype");
    let subtype = subtype.and_then(|value| file.resolve(value).ok()?.as_name());
    (category != "XObject" || subtype == Some("Form")).then_some(*stream_ref)
}

/// Makes `bytes` the data of `stream`, compressed so that the saved file
/// does not bloat, or as they are if that fails.
pub(crate) fn set_flate_data(stream: &mut PdfStream, bytes: Vec<u8>) {
    stream.data = match flate_encode(&bytes) {
        Ok(compressed) => {
            let filter = PdfValue::Name("FlateDecode".into());
            stream.dict.insert("Filter".to_string(), filter);
            compressed
        }
        Err(_) => {
            stream.dict.remove("Filter");
            bytes
        }
    }
    .into();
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
    let mut stream = PdfStream {
        dict: PdfDictionary::new(),
        data: Vec::new().into(),
    };
    set_flate_data(&mut stream, bytes);
    file.insert_object(content_ref, PdfObject::Stream(stream));
    if let PdfObject::Value(PdfValue::Dictionary(dictionary)) =
        file.get_object_mut(page.page_ref)?
    {
        dictionary.insert("Contents".to_string(), PdfValue::Reference(content_ref));
    }
    page.content_refs = vec![content_ref];
    Ok(())
}

pub(crate) fn serialize_operations(operations: &[Operation]) -> PdfResult<Vec<u8>> {
    let mut output = room_for(operations)?;
    for operation in operations {
        write_operation(&mut output, operation);
    }
    Ok(output)
}

/// Pays for writing the operations, and makes room for their strings: a byte
/// of one can take four in the content. What else there is was paid for by its
/// number when it was read.
fn room_for(operations: &[Operation]) -> PdfResult<Vec<u8>> {
    fn strings(value: &PdfValue) -> usize {
        match value {
            PdfValue::String(string) => escaped_length(string),
            PdfValue::Array(values) => values.iter().map(strings).sum(),
            PdfValue::Dictionary(entries) => entries.values().map(strings).sum(),
            _ => 0,
        }
    }
    let operands = operations.iter().flat_map(|operation| &operation.operands);
    let length = operands.map(strings).sum::<usize>();
    charge(Limit::Steps, length / 8)?;
    charge(Limit::Memory, length)?;
    Ok(Vec::with_capacity(length))
}

fn write_operation(output: &mut Vec<u8>, operation: &Operation) {
    // An inline image is carried verbatim. `parse_content_stream`
    // captures the whole `BI ... ID ... EI` run as a single opaque
    // operand precisely because its payload is not a PDF string:
    // handing it to `serialize_value` would emit it as a string
    // literal and destroy the image.
    if operation.operator == "BI" {
        if let [PdfValue::String(raw)] = &operation.operands[..] {
            output.extend_from_slice(&raw.0);
            output.push(b'\n');
            return;
        }
    }
    for operand in &operation.operands {
        append_value(output, operand);
        output.push(b' ');
    }
    output.extend_from_slice(operation.operator.as_bytes());
    output.push(b'\n');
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
