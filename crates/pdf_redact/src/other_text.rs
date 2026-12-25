//! Content of the document that is not a glyph on a page: metadata,
//! attachments, and the other channels that can repeat a page's text.

use std::collections::BTreeSet;

use crate::objects::collect_reachable_refs;
use crate::removed::{PageRemovals, RemovedContent};
use crate::text_ops::GlyphRemovalMap;
use pdf_content::Operation;
use pdf_objects::{PageInfo, PdfDictionary, PdfError, PdfFile, PdfObject, PdfResult, PdfValue};

pub(crate) fn strip_metadata(file: &mut PdfFile) -> PdfResult<()> {
    // Resolve the Info reference before removing it so we can delete the object
    let info_ref = match file.trailer.get("Info") {
        Some(PdfValue::Reference(object_ref)) => Some(*object_ref),
        _ => None,
    };
    file.trailer.remove("Info");
    if let Some(info_ref) = info_ref {
        file.objects.remove(&info_ref);
    }

    let root_ref = match file.trailer.get("Root") {
        Some(PdfValue::Reference(object_ref)) => *object_ref,
        _ => return Err(PdfError::Corrupt("trailer Root is missing".to_string())),
    };

    // Resolve the Metadata stream reference before removing it
    let metadata_ref = file
        .get_dictionary(root_ref)?
        .get("Metadata")
        .and_then(|v| match v {
            PdfValue::Reference(r) => Some(*r),
            _ => None,
        });

    if let PdfObject::Value(PdfValue::Dictionary(dictionary)) = file.get_object_mut(root_ref)? {
        dictionary.remove("Metadata");
    }
    if let Some(metadata_ref) = metadata_ref {
        file.objects.remove(&metadata_ref);
    }
    Ok(())
}

pub(crate) fn strip_attachments(file: &mut PdfFile) -> PdfResult<()> {
    let root_ref = match file.trailer.get("Root") {
        Some(PdfValue::Reference(object_ref)) => *object_ref,
        _ => return Err(PdfError::Corrupt("trailer Root is missing".to_string())),
    };
    let names_ref = match file.get_dictionary(root_ref)?.get("Names") {
        Some(PdfValue::Reference(names_ref)) => Some(*names_ref),
        _ => None,
    };

    // Collect all object refs reachable from EmbeddedFiles so we can remove them
    let mut refs_to_remove = Vec::new();
    if let Some(names_ref) = names_ref {
        if let Ok(names_dict) = file.get_dictionary(names_ref) {
            if let Some(ef_value) = names_dict.get("EmbeddedFiles").cloned() {
                collect_reachable_refs(
                    file,
                    &ef_value,
                    &mut refs_to_remove,
                    &mut BTreeSet::new(),
                    &[],
                );
            }
        }
    }

    // Remove Names key from the root catalog
    if let PdfObject::Value(PdfValue::Dictionary(dictionary)) = file.get_object_mut(root_ref)? {
        dictionary.remove("Names");
    }

    // Also remove EmbeddedFiles from the Names dictionary itself
    if let Some(names_ref) = names_ref {
        if let Ok(PdfObject::Value(PdfValue::Dictionary(names))) = file.get_object_mut(names_ref) {
            names.remove("EmbeddedFiles");
        }
    }

    // Remove all collected attachment objects from the file
    for obj_ref in refs_to_remove {
        file.objects.remove(&obj_ref);
    }
    Ok(())
}

/// Cleans the marked-content properties that can repeat a removed glyph:
/// `/ActualText`, `/Alt` and `/E` on the `BDC` operators enclosing it.
/// Nothing is cleaned yet.
///
/// Called for the page and for each rewritten Form, before
/// `rewrite_text_operations`, because the keys of `removals` index
/// `operations` as extraction walked them and later steps may move them.
/// `resources` are those of the same content stream.
pub(crate) fn clean_marked_content(
    _file: &PdfFile,
    _resources: &PdfDictionary,
    _operations: &mut [Operation],
    _removals: &GlyphRemovalMap,
    _warnings: &mut Vec<String>,
) -> PdfResult<()> {
    Ok(())
}

/// Cleans what a touched page carries outside its content stream: the
/// structure elements that own a removed glyph, and the page `/Thumb`.
/// Nothing is cleaned yet.
///
/// Called at the end of each page. `original_operations` is the page's
/// content as it was before any step rewrote it, which is what the byte
/// ranges in `removals.page` index; `removals.forms` has the Forms.
pub(crate) fn clean_page(
    _file: &mut PdfFile,
    _page: &PageInfo,
    _original_operations: &[Operation],
    _removals: &PageRemovals,
    _warnings: &mut Vec<String>,
) -> PdfResult<()> {
    Ok(())
}

/// Cleans the document-level text that can repeat what a page says:
/// outline titles, destination names and page labels. Nothing is cleaned
/// yet, whatever `strip_navigation` says, and no warning is given.
///
/// Called once, after the last page and before the displaced objects are
/// swept. `removed` is what a stronger warning can be decided from.
pub(crate) fn clean_navigation(
    _file: &mut PdfFile,
    _strip_navigation: bool,
    _removed: &RemovedContent,
    _warnings: &mut Vec<String>,
) -> PdfResult<()> {
    Ok(())
}

/// A paint whose appearance comes from a content stream of its own.
#[derive(Debug, Clone, Copy)]
#[allow(dead_code)] // The vector step does not ask yet.
pub(crate) enum PaintSource<'a> {
    /// A tiling pattern, by its name in `/Resources /Pattern`.
    TilingPattern(&'a str),
    /// The soft mask of a graphics state, by its name in
    /// `/Resources /ExtGState`.
    SoftMask(&'a str),
}

/// Whether the content stream behind `source` shows text, following nested
/// Forms. `Ok(true)` and any error both mean the caller must refuse;
/// only `Ok(false)` allows it to cut or drop the paint.
///
/// This stub cannot look, so it refuses every question.
#[allow(dead_code)] // The vector step does not ask yet.
pub(crate) fn paint_source_contains_text(
    _file: &PdfFile,
    _resources: &PdfDictionary,
    source: PaintSource<'_>,
) -> PdfResult<bool> {
    let what = match source {
        PaintSource::TilingPattern(name) => format!("tiling pattern /{name}"),
        PaintSource::SoftMask(name) => format!("soft mask of graphics state /{name}"),
    };
    Err(PdfError::Unsupported(format!(
        "{what} intersects a redaction target and cannot be checked for text"
    )))
}

#[cfg(test)]
mod tests {
    use super::{PaintSource, paint_source_contains_text};
    use pdf_objects::{PdfDictionary, PdfError, PdfFile, XrefForm};

    #[test]
    fn an_unanswerable_paint_source_is_refused_by_name() {
        let file = PdfFile {
            version: "1.7".to_string(),
            objects: Default::default(),
            trailer: Default::default(),
            max_object_number: 0,
            xref_form: XrefForm::Classic,
        };
        for (source, name) in [
            (PaintSource::TilingPattern("P1"), "/P1"),
            (PaintSource::SoftMask("GS1"), "/GS1"),
        ] {
            match paint_source_contains_text(&file, &PdfDictionary::new(), source) {
                Err(PdfError::Unsupported(message)) => assert!(message.contains(name)),
                other => panic!("expected a refusal, got {other:?}"),
            }
        }
    }
}
