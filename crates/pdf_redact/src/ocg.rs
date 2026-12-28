//! Hidden-by-default Optional Content: the refusal, and the sanitizing
//! pass the caller opts into.

use std::collections::BTreeSet;

use crate::content::serialize_operations;
use crate::other_text::StrippedLayers;
use pdf_content::{Operation, parse_content_stream};
use pdf_objects::{
    ObjectRef, PageInfo, PdfDictionary, PdfError, PdfFile, PdfObject, PdfResult, PdfStream,
    PdfValue, decode_stream,
};

/// Rejects documents whose default Optional Content configuration marks any
/// OCG as off, which is the path taken unless the caller opts in via
/// `sanitizeHiddenOcgs`. Content inside an off-by-default OCG is not shown to
/// the reader but still lives in the content stream; a user who sees only the
/// visible page cannot select that text as a redaction target, so the engine
/// would silently leave the hidden content in the saved PDF. Erroring up
/// front is the same posture the engine takes for the other silent-leak
/// vectors it refuses: encrypted documents outside the supported handler set,
/// unsupported stream filters and predictors, composite font encodings
/// outside `Identity-H` and the four Unicode-keyed CJK CMaps, Type3 fonts,
/// and unknown operators on a redacted page. Form XObjects that intersect
/// targets are not on that list; they are redacted through a per-page copy.
pub(crate) fn reject_hidden_optional_content(file: &PdfFile) -> PdfResult<()> {
    let Some(PdfValue::Reference(root_ref)) = file.trailer.get("Root") else {
        return Ok(());
    };
    let catalog = match file.get_dictionary(*root_ref) {
        Ok(dict) => dict,
        Err(_) => return Ok(()),
    };
    let Some(oc_properties_value) = catalog.get("OCProperties") else {
        return Ok(());
    };
    let oc_properties = match file.resolve_dict(oc_properties_value) {
        Ok(dict) => dict,
        Err(_) => return Ok(()),
    };
    let Some(default_value) = oc_properties.get("D") else {
        return Ok(());
    };
    let default_config = match file.resolve_dict(default_value) {
        Ok(dict) => dict,
        Err(_) => return Ok(()),
    };
    if let Some(off_value) = default_config.get("OFF") {
        let resolved = file.resolve(off_value).unwrap_or(off_value);
        if let Some(entries) = resolved.as_array() {
            if !entries.is_empty() {
                return Err(PdfError::Unsupported(
                    "documents with Optional Content Groups that are off by default are not \
                     supported for redaction: hidden layers may carry sensitive content that is \
                     not visible to the user and therefore cannot be safely targeted"
                        .to_string(),
                ));
            }
        }
    }
    // Also refuse documents that declare a non-default BaseState of "OFF",
    // which hides every OCG unless explicitly turned on.
    if let Some(base_state) = default_config.get("BaseState").and_then(PdfValue::as_name) {
        if base_state == "OFF" || base_state == "Unchanged" {
            return Err(PdfError::Unsupported(format!(
                "documents with /OCProperties /D /BaseState /{base_state} are not supported for \
                 redaction because hidden layers cannot be safely targeted"
            )));
        }
    }
    Ok(())
}

/// Opt-in version of [`reject_hidden_optional_content`]. Rather than
/// refusing the document, collect every OCG that is off in the default
/// configuration, strip matching `BDC /OC /<name> ... EMC` runs from
/// every page's content stream, and clear the hidden state in the
/// catalog so the saved output no longer advertises a partially
/// disabled layer. Form XObject content is currently only scanned at
/// the top-level — OCG markers inside nested Form bodies are not
/// rewritten and are flagged via a warning so callers can audit.
pub(crate) fn sanitize_hidden_optional_content(
    file: &mut PdfFile,
    pages: &mut [PageInfo],
    warnings: &mut Vec<String>,
) -> PdfResult<()> {
    let hidden_refs = collect_hidden_ocg_refs(file)?;
    if hidden_refs.is_empty() {
        return Ok(());
    }

    let mut layers = StrippedLayers::default();
    for page in pages.iter_mut() {
        let hidden_names = collect_hidden_ocg_names_for_page(file, &page.resources, &hidden_refs)?;
        if hidden_names.is_empty() {
            continue;
        }
        layers.note_text(file, page, &|operations| {
            hidden_ocg_operations(operations, &hidden_names, &mut Vec::new())
        });
        // The streams of a page are one content (ISO 32000-1 7.8.2), so a
        // layer can begin in one and end in another.
        let mut open = Vec::new();
        for content_ref in page.content_refs.clone() {
            rewrite_content_stream_stripping_hidden_ocgs(
                file,
                page,
                content_ref,
                &hidden_names,
                &mut open,
                &mut layers,
            )?;
        }
        layers.finish_page(file, page)?;
        if page.resources.contains_key("XObject") {
            // Nested Form XObjects may themselves contain BDC /OC blocks.
            // Surface a warning so callers know the current implementation
            // does not walk into them.
            warnings.push(format!(
                "sanitize_hidden_ocgs: Form XObject content on page {} was not rewritten; \
                 nested OCG markers inside Forms are not yet stripped",
                page.page_ref.object_number
            ));
        }
    }

    layers.finish(file, warnings);
    clear_hidden_optional_content_config(file)?;
    Ok(())
}

pub(crate) fn collect_hidden_ocg_refs(file: &PdfFile) -> PdfResult<BTreeSet<ObjectRef>> {
    let Some(PdfValue::Reference(root_ref)) = file.trailer.get("Root") else {
        return Ok(BTreeSet::new());
    };
    let Ok(catalog) = file.get_dictionary(*root_ref) else {
        return Ok(BTreeSet::new());
    };
    let Some(oc_properties_value) = catalog.get("OCProperties") else {
        return Ok(BTreeSet::new());
    };
    let Ok(oc_properties) = file.resolve_dict(oc_properties_value) else {
        return Ok(BTreeSet::new());
    };
    let Some(default_value) = oc_properties.get("D") else {
        return Ok(BTreeSet::new());
    };
    let Ok(default_config) = file.resolve_dict(default_value) else {
        return Ok(BTreeSet::new());
    };

    let base_state = default_config
        .get("BaseState")
        .and_then(PdfValue::as_name)
        .unwrap_or("ON");

    let mut hidden = BTreeSet::new();
    if matches!(base_state, "OFF" | "Unchanged") {
        // All OCGs are hidden (except those in the /ON list).
        if let Some(all_ocgs_value) = oc_properties.get("OCGs") {
            if let Some(entries) = file
                .resolve(all_ocgs_value)
                .unwrap_or(all_ocgs_value)
                .as_array()
            {
                for entry in entries {
                    if let PdfValue::Reference(object_ref) = entry {
                        hidden.insert(*object_ref);
                    }
                }
            }
        }
        if let Some(on_value) = default_config.get("ON") {
            if let Some(entries) = file.resolve(on_value).unwrap_or(on_value).as_array() {
                for entry in entries {
                    if let PdfValue::Reference(object_ref) = entry {
                        hidden.remove(object_ref);
                    }
                }
            }
        }
    } else if let Some(off_value) = default_config.get("OFF") {
        if let Some(entries) = file.resolve(off_value).unwrap_or(off_value).as_array() {
            for entry in entries {
                if let PdfValue::Reference(object_ref) = entry {
                    hidden.insert(*object_ref);
                }
            }
        }
    }
    Ok(hidden)
}

fn collect_hidden_ocg_names_for_page(
    file: &PdfFile,
    page_resources: &PdfDictionary,
    hidden_refs: &BTreeSet<ObjectRef>,
) -> PdfResult<BTreeSet<String>> {
    let Some(properties_value) = page_resources.get("Properties") else {
        return Ok(BTreeSet::new());
    };
    let Ok(properties) = file.resolve_dict(properties_value) else {
        return Ok(BTreeSet::new());
    };
    let mut hidden_names: BTreeSet<String> = BTreeSet::new();
    for (name, value) in properties.iter() {
        let resolved_ref = if let PdfValue::Reference(object_ref) = value {
            *object_ref
        } else {
            // Direct OCG dicts do not carry a stable object ref, so we
            // can only match by reference here. That matches how real
            // writers emit OCG properties in practice.
            continue;
        };
        if hidden_refs.contains(&resolved_ref) {
            hidden_names.insert(name.clone());
        }
    }
    Ok(hidden_names)
}

fn rewrite_content_stream_stripping_hidden_ocgs(
    file: &mut PdfFile,
    page: &PageInfo,
    content_ref: ObjectRef,
    hidden_names: &BTreeSet<String>,
    open: &mut Vec<bool>,
    layers: &mut StrippedLayers,
) -> PdfResult<()> {
    let stream = match file.objects.get(&content_ref) {
        Some(PdfObject::Stream(stream)) => stream.clone(),
        _ => return Ok(()),
    };
    let decoded = decode_stream(&stream)?;
    let parsed = parse_content_stream(&decoded)?;
    let mut operations = parsed.operations;
    let hidden = hidden_ocg_operations(&operations, hidden_names, open);
    if !hidden.contains(&true) {
        return Ok(());
    }
    layers.clean_stream(file, page, content_ref, &mut operations, &hidden);
    let kept = operations.into_iter().zip(&hidden);
    let filtered: Vec<Operation> = kept
        .filter(|(_, hidden)| !**hidden)
        .map(|(operation, _)| operation)
        .collect();
    let new_bytes = serialize_operations(&filtered);
    let mut new_dict = stream.dict.clone();
    // The sanitized bytes replace the original encoded payload; drop
    // the filter pipeline so the saved output re-encodes from plain
    // bytes (the writer compresses content streams on save).
    new_dict.remove("Filter");
    new_dict.remove("DecodeParms");
    new_dict.insert(
        "Length".to_string(),
        PdfValue::Integer(new_bytes.len() as i64),
    );
    file.objects.insert(
        content_ref,
        PdfObject::Stream(PdfStream {
            dict: new_dict,
            data: new_bytes.into(),
        }),
    );
    Ok(())
}

/// Which `operations` belong to a marked-content section whose opening
/// `BDC` carries a tag of `OC` and a name operand that appears in
/// `hidden_names`, the opening and closing operators included. Sections
/// nested inside a hidden one are hidden too; unrelated ones (Span,
/// Artifact, etc.) are not.
///
/// `open` says for each section that is open whether it is the hidden one: at
/// the start of `operations`, and when this returns at their end. It tracks
/// nesting so that a `BDC /OC /hidden` inside a `BMC /Span` still ends at its
/// own `EMC`.
fn hidden_ocg_operations(
    operations: &[Operation],
    hidden_names: &BTreeSet<String>,
    open: &mut Vec<bool>,
) -> Vec<bool> {
    let mut inside = open.contains(&true);
    let mut hidden = Vec::with_capacity(operations.len());
    for operation in operations {
        let was_inside = inside;
        match operation.operator.as_str() {
            "BMC" | "BDC" => {
                let opens = !inside
                    && operation.operator == "BDC"
                    && is_hidden_oc_bdc(operation, hidden_names);
                open.push(opens);
                inside |= opens;
            }
            "EMC" => inside &= !open.pop().unwrap_or(false),
            _ => {}
        }
        hidden.push(was_inside || inside);
    }
    hidden
}

fn is_hidden_oc_bdc(op: &Operation, hidden_names: &BTreeSet<String>) -> bool {
    if op.operands.len() != 2 {
        return false;
    }
    let tag = match op.operands[0].as_name() {
        Some(name) => name,
        None => return false,
    };
    if tag != "OC" {
        return false;
    }
    match &op.operands[1] {
        PdfValue::Name(name) => hidden_names.contains(name),
        _ => false,
    }
}

fn clear_hidden_optional_content_config(file: &mut PdfFile) -> PdfResult<()> {
    let Some(PdfValue::Reference(root_ref)) = file.trailer.get("Root") else {
        return Ok(());
    };
    let root_ref = *root_ref;
    let mut catalog = match file.get_dictionary(root_ref) {
        Ok(dict) => dict.clone(),
        Err(_) => return Ok(()),
    };
    let Some(oc_properties_ref_or_dict) = catalog.get("OCProperties").cloned() else {
        return Ok(());
    };

    let mut oc_properties = file
        .resolve_dict(&oc_properties_ref_or_dict)
        .cloned()
        .unwrap_or_default();
    let oc_properties_ref = match &oc_properties_ref_or_dict {
        PdfValue::Reference(reference) => Some(*reference),
        _ => None,
    };

    if let Some(default_value) = oc_properties.get("D").cloned() {
        let default_ref = match &default_value {
            PdfValue::Reference(reference) => Some(*reference),
            _ => None,
        };
        let mut default_config = file
            .resolve_dict(&default_value)
            .cloned()
            .unwrap_or_default();
        default_config.remove("OFF");
        default_config.insert("BaseState".to_string(), PdfValue::Name("ON".to_string()));

        if let Some(reference) = default_ref {
            file.objects.insert(
                reference,
                PdfObject::Value(PdfValue::Dictionary(default_config)),
            );
        } else {
            oc_properties.insert("D".to_string(), PdfValue::Dictionary(default_config));
        }
    }

    if let Some(reference) = oc_properties_ref {
        file.objects.insert(
            reference,
            PdfObject::Value(PdfValue::Dictionary(oc_properties)),
        );
    } else {
        catalog.insert(
            "OCProperties".to_string(),
            PdfValue::Dictionary(oc_properties),
        );
        file.objects
            .insert(root_ref, PdfObject::Value(PdfValue::Dictionary(catalog)));
    }

    Ok(())
}
