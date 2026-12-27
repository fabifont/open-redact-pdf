//! Form XObjects: reading their placement, and rewriting a copy of each
//! one that meets a redaction target.

use std::collections::{BTreeMap, BTreeSet};

use crate::content::{
    ContentScope, ensure_supported_operators, matrix_from_operands, operand_name,
    serialize_operations,
};
use crate::images::neutralize_image_operations_with_ctm;
use crate::objects::{Displaced, DisplacedKind, DisplacedOriginal, write_page_resources_inline};
use crate::other_text::{clean_marked_content, refuse_text_behind_paint};
use crate::redact::ApplyReport;
use crate::removed::{FormRemovals, FormStep};
use crate::text_ops::{collect_glyph_removals, count_removed_glyphs, rewrite_text_operations};
use crate::vector::neutralize_vector_operations_with_ctm;
use pdf_content::Operation;
use pdf_graphics::{Color, Matrix, Rect, StateStack};
use pdf_objects::{
    ObjectRef, PageInfo, PdfDictionary, PdfError, PdfFile, PdfObject, PdfResult, PdfStream,
    PdfValue,
};
use pdf_targets::{NormalizedPageTarget, NormalizedRedactionPlan, RedactionMode};
use pdf_text::Glyph;

pub(crate) fn load_xobjects(
    file: &PdfFile,
    resources: &PdfDictionary,
) -> PdfResult<BTreeMap<String, XObjectKind>> {
    let mut output = BTreeMap::new();
    let Some(xobjects_value) = resources.get("XObject") else {
        return Ok(output);
    };
    let xobjects = file.resolve_dict(xobjects_value)?;
    for (name, value) in xobjects {
        let object_ref = match value {
            PdfValue::Reference(object_ref) => *object_ref,
            _ => {
                return Err(PdfError::Unsupported(
                    "direct XObjects are not supported".to_string(),
                ));
            }
        };
        let stream = match file.get_object(object_ref)? {
            PdfObject::Stream(stream) => stream,
            _ => {
                return Err(PdfError::Corrupt(
                    "XObject reference does not point to a stream".to_string(),
                ));
            }
        };
        let subtype = resolved_entry(file, &stream.dict, "Subtype")
            .and_then(PdfValue::as_name)
            .unwrap_or("");
        let kind = match subtype {
            "Image" => XObjectKind::Image {
                object_ref,
                dict: stream.dict.clone(),
            },
            "Form" => XObjectKind::Form {
                bbox: parse_form_bbox(file, &stream.dict),
                matrix: parse_form_matrix(file, &stream.dict),
            },
            other => {
                return Err(PdfError::Unsupported(format!(
                    "XObject subtype {other} is not supported"
                )));
            }
        };
        output.insert(name.clone(), kind);
    }
    Ok(output)
}

/// A dictionary entry, resolved through the file when it is an indirect
/// reference. A reference that does not resolve to a value reads as an
/// absent entry.
///
/// Extraction resolves the same Form stream dictionary entries
/// (`pdf_text`), and the two sides have to agree: a Form whose placement
/// only one of them can read is a Form the apply pass copies, counts as
/// rewritten, and leaves every glyph in.
fn resolved_entry<'a>(
    file: &'a PdfFile,
    dict: &'a PdfDictionary,
    key: &str,
) -> Option<&'a PdfValue> {
    file.resolve(dict.get(key)?).ok()
}

fn parse_form_bbox(file: &PdfFile, dict: &PdfDictionary) -> Rect {
    // Default to the unit square when the BBox is missing or malformed.
    // This is not a conservative fallback: for a Form whose content sits
    // away from the origin it is the permissive answer, because the
    // intersection test then misses every target that does not cover the
    // origin and the Form is left alone. It stands only because a BBox
    // the reader cannot read at all is a corrupt file rather than a
    // spelling choice, and resolving indirection removes the one spelling
    // that used to land here legitimately.
    let Some(PdfValue::Array(values)) = resolved_entry(file, dict, "BBox") else {
        return Rect {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
        };
    };
    if values.len() != 4 {
        return Rect {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
        };
    }
    let numbers: Option<[f64; 4]> = {
        let mut nums = [0.0; 4];
        for (slot, value) in nums.iter_mut().zip(values.iter()) {
            match value.as_number() {
                Some(n) => *slot = n,
                None => {
                    return Rect {
                        x: 0.0,
                        y: 0.0,
                        width: 1.0,
                        height: 1.0,
                    };
                }
            }
        }
        Some(nums)
    };
    let [x1, y1, x2, y2] = numbers.unwrap();
    Rect {
        x: x1.min(x2),
        y: y1.min(y2),
        width: (x2 - x1).abs(),
        height: (y2 - y1).abs(),
    }
}

fn parse_form_matrix(file: &PdfFile, dict: &PdfDictionary) -> Matrix {
    let Some(PdfValue::Array(values)) = resolved_entry(file, dict, "Matrix") else {
        return Matrix::identity();
    };
    if values.len() != 6 {
        return Matrix::identity();
    }
    let mut nums = [0.0; 6];
    for (slot, value) in nums.iter_mut().zip(values.iter()) {
        match value.as_number() {
            Some(n) => *slot = n,
            None => return Matrix::identity(),
        }
    }
    Matrix {
        a: nums[0],
        b: nums[1],
        c: nums[2],
        d: nums[3],
        e: nums[4],
        f: nums[5],
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum XObjectKind {
    Image {
        object_ref: ObjectRef,
        dict: PdfDictionary,
    },
    Form {
        bbox: Rect,
        matrix: Matrix,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct FormRedaction {
    pub(crate) name: String,
    /// The Form this copy replaced. Its content stream still carries the
    /// unredacted text and paint, so the caller both proposes it to the
    /// sweep and reports it if the sweep could not collect it.
    pub(crate) original_ref: ObjectRef,
    /// The originals of every Form nested inside this one that the same
    /// rewrite replaced. They carry the same unredacted content and are
    /// retained by the same shapes, but they answer to no page resource
    /// name, so they are reported by object number instead. Kept
    /// separately because an outer original can be collected while an
    /// inner one another page draws directly is not, which would
    /// otherwise leave a retained original with nothing reporting it.
    pub(crate) nested_originals: Vec<ObjectRef>,
    pub(crate) new_ref: ObjectRef,
    pub(crate) glyphs_removed: usize,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn redact_intersecting_forms(
    file: &mut PdfFile,
    page: &PageInfo,
    operations: &[Operation],
    targets: &[&NormalizedPageTarget],
    page_transform: Matrix,
    xobjects: &BTreeMap<String, XObjectKind>,
    form_glyph_groups: &BTreeMap<ObjectRef, Vec<Glyph>>,
    mode: RedactionMode,
    min_glyph_overlap: f64,
    warnings: &mut Vec<String>,
    displaced: &mut BTreeSet<ObjectRef>,
    removed_in_forms: &mut Vec<FormRemovals>,
) -> PdfResult<Vec<FormRedaction>> {
    // Walk the page content stream once to find each Do of a Form XObject
    // whose bounding quad in page space intersects a redaction target. We
    // track each (name, invocation CTM) because a nested Do inside a Form
    // is handled the same way one level down: redact_form_xobject
    // recurses on any inner Form whose quad also intersects, up to
    // MAX_FORM_REDACTION_DEPTH.
    let mut intersecting: Vec<(String, ObjectRef)> = Vec::new();
    let mut ctm = Matrix::identity();
    let mut ctm_stack = StateStack::new();
    for operation in operations {
        match operation.operator.as_str() {
            "q" => ctm_stack.push(ctm),
            "Q" => {
                if let Some(saved) = ctm_stack.pop() {
                    ctm = saved;
                }
            }
            "cm" => ctm = matrix_from_operands(&operation.operands)?.multiply(ctm),
            "Do" => {
                let name = operand_name(operation, 0)?;
                if let Some(XObjectKind::Form { bbox, matrix }) = xobjects.get(name) {
                    let quad = bbox
                        .to_quad()
                        .transform(matrix.multiply(ctm).multiply(page_transform));
                    if targets.iter().any(|target| target.intersects_quad(&quad)) {
                        if let Some(form_ref) = lookup_form_ref(file, &page.resources, name)? {
                            intersecting.push((name.to_string(), form_ref));
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // The page's own content stream starts with CTM = identity and the
    // page-space mapping is applied after the Form's own Matrix, so the
    // base invocation CTM passed down to a top-level Form's redactor is
    // effectively the CTM active at the Do (captured during the walk above).
    // We do the walk again because the mutable recursive calls below require
    // exclusive &mut to file.
    let mut walk_ctm = Matrix::identity();
    let mut walk_stack = StateStack::new();
    let mut invocation_ctms: BTreeMap<ObjectRef, Matrix> = BTreeMap::new();
    for operation in operations {
        match operation.operator.as_str() {
            "q" => walk_stack.push(walk_ctm),
            "Q" => {
                if let Some(saved) = walk_stack.pop() {
                    walk_ctm = saved;
                }
            }
            "cm" => walk_ctm = matrix_from_operands(&operation.operands)?.multiply(walk_ctm),
            "Do" => {
                let name = operand_name(operation, 0)?;
                if let Some(form_ref) = lookup_form_ref(file, &page.resources, name)? {
                    invocation_ctms.entry(form_ref).or_insert(walk_ctm);
                }
            }
            _ => {}
        }
    }

    let mut redactions = Vec::with_capacity(intersecting.len());
    for (name, form_ref) in intersecting {
        let base_ctm = invocation_ctms
            .get(&form_ref)
            .copied()
            .unwrap_or(Matrix::identity());
        let mut nested_originals = Vec::new();
        let (new_ref, removed) = redact_form_xobject(
            file,
            form_ref,
            form_glyph_groups,
            targets,
            page_transform,
            base_ctm,
            mode,
            min_glyph_overlap,
            warnings,
            displaced,
            removed_in_forms,
            &mut nested_originals,
            0,
        )?;
        redactions.push(FormRedaction {
            name,
            original_ref: form_ref,
            nested_originals,
            new_ref,
            glyphs_removed: removed,
        });
    }
    Ok(redactions)
}

fn lookup_form_ref(
    file: &PdfFile,
    resources: &PdfDictionary,
    name: &str,
) -> PdfResult<Option<ObjectRef>> {
    let xobject_dict = match resources.get("XObject") {
        Some(value) => file.resolve_dict(value)?,
        None => return Ok(None),
    };
    match xobject_dict.get(name) {
        Some(PdfValue::Reference(object_ref)) => Ok(Some(*object_ref)),
        _ => Ok(None),
    }
}

const MAX_FORM_REDACTION_DEPTH: usize = 8;

#[allow(clippy::too_many_arguments)]
fn redact_form_xobject(
    file: &mut PdfFile,
    form_ref: ObjectRef,
    form_glyphs_by_ref: &BTreeMap<ObjectRef, Vec<Glyph>>,
    targets: &[&NormalizedPageTarget],
    page_transform: Matrix,
    base_ctm: Matrix,
    mode: RedactionMode,
    min_glyph_overlap: f64,
    warnings: &mut Vec<String>,
    displaced: &mut BTreeSet<ObjectRef>,
    removed_in_forms: &mut Vec<FormRemovals>,
    nested_originals: &mut Vec<ObjectRef>,
    depth: usize,
) -> PdfResult<(ObjectRef, usize)> {
    if depth >= MAX_FORM_REDACTION_DEPTH {
        return Err(PdfError::Unsupported(format!(
            "Form XObject redaction exceeds the supported recursion depth of \
             {MAX_FORM_REDACTION_DEPTH}"
        )));
    }
    let original = match file.get_object(form_ref)? {
        PdfObject::Stream(stream) => stream.clone(),
        _ => {
            return Err(PdfError::Corrupt(format!(
                "Form XObject {} {} is not a stream",
                form_ref.object_number, form_ref.generation
            )));
        }
    };

    let form_matrix = parse_form_matrix(file, &original.dict);
    // CTM active while interpreting this Form's content stream.
    let form_invocation_ctm = form_matrix.multiply(base_ctm);

    let form_resources: PdfDictionary = match original.dict.get("Resources") {
        Some(value) => file.resolve_dict(value).cloned().unwrap_or_default(),
        None => PdfDictionary::new(),
    };

    let decoded = pdf_objects::decode_stream(&original)?;
    let parsed = pdf_content::parse_content_stream(&decoded)?;
    ensure_supported_operators(&parsed.operations, ContentScope::Form)?;

    // Walk the Form's content to find nested Do of Form XObjects whose
    // bounding quad in page space intersects any target. For each, recurse
    // so the inner Form's content is rewritten too; record the override so
    // we can repoint this Form's own Resources.XObject at the copy.
    let inner_xobjects = load_xobjects(file, &form_resources)?;
    let mut inner_targets: Vec<(String, ObjectRef)> = Vec::new();
    let mut inner_invocation_ctms: BTreeMap<ObjectRef, Matrix> = BTreeMap::new();
    {
        let mut ctm = form_invocation_ctm;
        let mut stack = StateStack::new();
        for operation in &parsed.operations {
            match operation.operator.as_str() {
                "q" => stack.push(ctm),
                "Q" => {
                    if let Some(saved) = stack.pop() {
                        ctm = saved;
                    }
                }
                "cm" => ctm = matrix_from_operands(&operation.operands)?.multiply(ctm),
                "Do" => {
                    let name = operand_name(operation, 0)?;
                    if let Some(XObjectKind::Form { bbox, matrix }) = inner_xobjects.get(name) {
                        let quad = bbox
                            .to_quad()
                            .transform(matrix.multiply(ctm).multiply(page_transform));
                        if targets.iter().any(|target| target.intersects_quad(&quad)) {
                            if let Some(inner_ref) = lookup_form_ref(file, &form_resources, name)? {
                                inner_invocation_ctms.entry(inner_ref).or_insert(ctm);
                                inner_targets.push((name.to_string(), inner_ref));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let mut glyphs_removed_total = 0usize;
    let mut inner_overrides: BTreeMap<String, ObjectRef> = BTreeMap::new();
    for (name, inner_ref) in inner_targets {
        let invocation_ctm = inner_invocation_ctms
            .get(&inner_ref)
            .copied()
            .unwrap_or(form_invocation_ctm);
        let (new_ref, removed) = redact_form_xobject(
            file,
            inner_ref,
            form_glyphs_by_ref,
            targets,
            page_transform,
            invocation_ctm,
            mode,
            min_glyph_overlap,
            warnings,
            displaced,
            removed_in_forms,
            nested_originals,
            depth + 1,
        )?;
        inner_overrides.insert(name, new_ref);
        glyphs_removed_total += removed;
    }

    let empty = Vec::new();
    let own_glyphs = form_glyphs_by_ref.get(&form_ref).unwrap_or(&empty);
    let own_removals = collect_glyph_removals(own_glyphs, targets, min_glyph_overlap);
    let removals = &own_removals.removals;
    glyphs_removed_total += count_removed_glyphs(removals);
    let mut new_ops = parsed.operations.clone();
    clean_marked_content(file, &form_resources, &mut new_ops, removals, warnings)?;
    rewrite_text_operations(&mut new_ops, removals, mode, warnings)?;

    // Neutralize vector paint and Image XObject invocations inside the Form
    // the same way we do on the page, but starting the CTM at this Form's
    // invocation CTM so the resulting quads are in page space.
    neutralize_vector_operations_with_ctm(
        file,
        &form_resources,
        &mut new_ops,
        targets,
        page_transform,
        form_invocation_ctm,
        warnings,
    )?;
    let redacted_inner_form_names: BTreeSet<String> = inner_overrides.keys().cloned().collect();
    // Image streams inside Forms cannot yet be copy-on-write masked or
    // removed from the copied Form's nested Resources safely. Refuse any
    // intersecting image here instead of rewriting its Do to a visual no-op
    // while leaving the sensitive raster bytes recoverable in the output.
    let inner_outcome = neutralize_image_operations_with_ctm(
        &mut new_ops,
        targets,
        page_transform,
        &inner_xobjects,
        &redacted_inner_form_names,
        form_invocation_ctm,
        Color::BLACK,
    )?;
    if inner_outcome.removed_count > 0
        || inner_outcome.removed_unsupported_count > 0
        || inner_outcome.masked_count > 0
    {
        return Err(PdfError::Unsupported(
            "Image XObjects intersecting redaction targets inside Form XObjects are not \
             supported safely"
                .to_string(),
        ));
    }

    let serialized = serialize_operations(&new_ops);
    let (data, use_flate) = match pdf_objects::flate_encode(&serialized) {
        Ok(compressed) => (compressed, true),
        Err(_) => (serialized, false),
    };

    let mut new_dict = original.dict.clone();
    new_dict.remove("Length");
    new_dict.remove("Filter");
    new_dict.remove("DecodeParms");
    if use_flate {
        new_dict.insert("Filter".to_string(), PdfValue::Name("FlateDecode".into()));
    }

    // If any inner Form was redacted, rewrite this Form's Resources.XObject
    // entries so the saved PDF references the redacted copies. Other Forms
    // (and other pages) that still use the original refs are unaffected.
    if !inner_overrides.is_empty() {
        let existing_xobject: PdfDictionary = match form_resources.get("XObject") {
            Some(value) => file.resolve_dict(value).cloned().unwrap_or_default(),
            None => PdfDictionary::new(),
        };
        // Inlining this Form's resources strands whatever indirect
        // objects they came from, and a stranded `/XObject` map still
        // names the ORIGINAL inner Forms. Proposing them to the sweep is
        // what lets the cascade below reach those inner originals.
        if let Some(PdfValue::Reference(resources_ref)) = original.dict.get("Resources") {
            displaced.insert(*resources_ref);
        }
        if let Some(PdfValue::Reference(xobjects_ref)) = form_resources.get("XObject") {
            displaced.insert(*xobjects_ref);
        }
        let mut new_xobject = existing_xobject;
        for (name, new_ref) in &inner_overrides {
            new_xobject.insert(name.clone(), PdfValue::Reference(*new_ref));
        }
        let mut new_resources = form_resources.clone();
        new_resources.insert("XObject".to_string(), PdfValue::Dictionary(new_xobject));
        new_dict.insert("Resources".to_string(), PdfValue::Dictionary(new_resources));
    }

    let new_ref = file.allocate_object_ref();
    file.insert_object(
        new_ref,
        PdfObject::Stream(PdfStream {
            dict: new_dict,
            data,
        }),
    );
    removed_in_forms.push(FormRemovals {
        original_ref: form_ref,
        copy_ref: new_ref,
        stream: own_removals,
    });
    // The Form this copy replaces still holds the unredacted operations,
    // and the writer emits every object whether or not anything reaches
    // it, so an original nothing points at any more ships the text the
    // redaction just removed. Propose it to the sweep, which drops only
    // what nothing references: a Form another page still draws survives.
    //
    // Nested Forms cascade on their own. Every recursion above records
    // its own `form_ref` here, so an inner original is a candidate too;
    // once the outer original is proven dead the sweep stops counting
    // references out of it, which is what frees the inner one on the
    // next pass. The chain of resource dictionaries between them is
    // recorded above for the same reason: an indirect `/XObject` map
    // left behind would keep the inner original alive on its own.
    displaced.insert(form_ref);
    // Inner originals are also listed on their own, because the cascade
    // is not the only outcome: a page that was not redacted can draw an
    // inner Form directly, which retains it while the outer original
    // around it is collected. Reporting only the outer one would then
    // report nothing at all about a retained original.
    if depth > 0 {
        nested_originals.push(form_ref);
    }
    Ok((new_ref, glyphs_removed_total))
}

/// Repoint the page's `/XObject` names at the per-page Form copies.
///
/// This inlines both the `/XObject` map and the page's `/Resources`, so
/// like [`rewire_page_xobject`] it strands whatever indirect objects
/// those replaced, and a stranded `/XObject` map still names the
/// ORIGINAL images. It runs before the partial-mask loop on the same
/// page, so without this registration a page carrying both a redacted
/// Form and a partially masked image would leave the mask loop nothing
/// indirect left to record, and the unmasked original would ship.
pub(crate) fn override_page_xobject_refs(
    file: &mut PdfFile,
    page: &mut PageInfo,
    redactions: &[FormRedaction],
    stale: &mut BTreeSet<ObjectRef>,
) -> PdfResult<()> {
    let existing_xobject: PdfDictionary = match page.resources.get("XObject") {
        Some(value) => file.resolve_dict(value).cloned().unwrap_or_default(),
        None => PdfDictionary::new(),
    };
    if let Some(PdfValue::Reference(xobjects_ref)) = page.resources.get("XObject") {
        stale.insert(*xobjects_ref);
    }
    let mut new_xobject = existing_xobject;
    for redaction in redactions {
        new_xobject.insert(
            redaction.name.clone(),
            PdfValue::Reference(redaction.new_ref),
        );
    }
    let mut new_resources = page.resources.clone();
    new_resources.insert(
        "XObject".to_string(),
        PdfValue::Dictionary(new_xobject.clone()),
    );

    // Keep the in-memory PageInfo.resources cache in sync with what we
    // write to the page object so any later rewrite (e.g. partial image
    // mask) reads the post-override state instead of a stale snapshot.
    page.resources = new_resources.clone();

    let page_ref = page.page_ref;
    write_page_resources_inline(file, page_ref, new_resources, stale)
}

/// Partition glyphs by their origin: page content stream vs. Form
/// XObject. Form-origin glyphs carry operation indices and byte
/// locations relative to the Form's stream, so they cannot be mixed
/// with the page's operations when rewriting.
pub(crate) fn partition_glyphs(
    glyphs: Vec<Glyph>,
) -> (Vec<Glyph>, BTreeMap<ObjectRef, Vec<Glyph>>) {
    let mut page_glyphs = Vec::with_capacity(glyphs.len());
    let mut form_glyph_groups: BTreeMap<ObjectRef, Vec<Glyph>> = BTreeMap::new();
    for glyph in glyphs.into_iter() {
        match glyph.source_form {
            None => page_glyphs.push(glyph),
            Some(form_ref) => form_glyph_groups.entry(form_ref).or_default().push(glyph),
        }
    }
    (page_glyphs, form_glyph_groups)
}

/// The Form step of one page: rewrites the Forms that meet a target,
/// repoints the page at the copies, and returns the names it repointed.
///
/// `operations` is the page's working copy, so a `Do` can be given another
/// name here. It is a slice because the glyph removals still index it:
/// operations can be edited, not added, dropped or reordered.
#[allow(clippy::too_many_arguments)]
pub(crate) fn redact_page_forms(
    file: &mut PdfFile,
    pages: &mut [PageInfo],
    page_index: usize,
    page: &PageInfo,
    operations: &mut [Operation],
    targets: &[&NormalizedPageTarget],
    page_transform: Matrix,
    xobjects: &BTreeMap<String, XObjectKind>,
    form_glyph_groups: &BTreeMap<ObjectRef, Vec<Glyph>>,
    plan: &NormalizedRedactionPlan,
    report: &mut ApplyReport,
    displaced: &mut Displaced,
    removed_in_forms: &mut FormStep,
) -> PdfResult<BTreeSet<String>> {
    // Here because nothing on the page is changed yet.
    refuse_text_behind_paint(file, page, operations, targets, plan.min_glyph_overlap)?;
    removed_in_forms.last_object_before = file.max_object_number;

    // Identify Forms invoked on this page whose bounding quad overlaps a
    // target, and redact each of them by allocating a per-page copy and
    // rewriting its content stream.
    let form_redactions = redact_intersecting_forms(
        file,
        page,
        operations,
        targets,
        page_transform,
        xobjects,
        form_glyph_groups,
        plan.mode,
        plan.min_glyph_overlap,
        &mut report.warnings,
        &mut displaced.cowed_originals,
        removed_in_forms,
    )?;
    let redacted_form_names: BTreeSet<String> =
        form_redactions.iter().map(|r| r.name.clone()).collect();
    for redaction in &form_redactions {
        report.text_glyphs_removed += redaction.glyphs_removed;
        displaced.originals.push(DisplacedOriginal {
            page_index,
            names: redaction.name.clone(),
            original_ref: redaction.original_ref,
            kind: DisplacedKind::Form,
        });
        for nested_ref in &redaction.nested_originals {
            displaced.originals.push(DisplacedOriginal {
                page_index,
                names: redaction.name.clone(),
                original_ref: *nested_ref,
                kind: DisplacedKind::NestedForm,
            });
        }
    }
    report.form_xobjects_rewritten += form_redactions.len();
    if !form_redactions.is_empty() {
        override_page_xobject_refs(
            file,
            &mut pages[page_index],
            &form_redactions,
            &mut displaced.cowed_originals,
        )?;
    }
    Ok(redacted_form_names)
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::{MAX_FORM_REDACTION_DEPTH, redact_form_xobject};
    use pdf_graphics::Matrix;
    use pdf_objects::{ObjectRef, PdfFile, XrefForm};
    use pdf_targets::RedactionMode;

    #[test]
    fn form_redaction_depth_limit_fails_instead_of_leaving_content_untouched() {
        let mut file = PdfFile {
            version: "1.7".to_string(),
            objects: BTreeMap::new(),
            trailer: BTreeMap::new(),
            max_object_number: 0,
            xref_form: XrefForm::Classic,
        };
        let mut warnings = Vec::new();
        let mut displaced = BTreeSet::new();
        let mut nested = Vec::new();
        let error = redact_form_xobject(
            &mut file,
            ObjectRef::new(1, 0),
            &BTreeMap::new(),
            &[],
            Matrix::identity(),
            Matrix::identity(),
            RedactionMode::Redact,
            0.0,
            &mut warnings,
            &mut displaced,
            &mut Vec::new(),
            &mut nested,
            MAX_FORM_REDACTION_DEPTH,
        )
        .expect_err("over-depth Form content must never pass through");

        assert!(error.to_string().contains("supported recursion depth"));
        // The depth limit returns before this frame copies anything, so
        // it displaced nothing and proposes nothing. Later failure paths
        // can leave entries behind from recursions that already finished,
        // which is harmless: the apply returns Err and the set is dropped
        // without a sweep, so nothing is ever removed.
        assert!(
            displaced.is_empty() && nested.is_empty(),
            "a Form refused at the depth limit displaced nothing"
        );
        assert!(
            warnings.is_empty(),
            "a hard failure should not be a warning"
        );
    }
}
