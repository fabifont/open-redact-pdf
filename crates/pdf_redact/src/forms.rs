//! Form XObjects: reading what a content stream draws, and giving every
//! placement of a Form that meets a redaction target a redacted copy of its
//! own.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ops::Bound::{Included, Unbounded};

use crate::content::{
    ContentScope, ensure_supported_operators, operand_name, serialize_operations,
};
use crate::images::neutralize_image_operations;
use crate::objects::{
    Displaced, DisplacedKind, DisplacedOriginal, XObjectNames, drawn_objects, drawn_with,
    hold_names, names_as_text, write_page_resources_inline,
};
use crate::other_text::refuse_text_behind_paint;
use crate::redact::ApplyReport;
use crate::removed::{FormRemovals, FormStep};
use crate::text_ops::{collect_glyph_removals, count_removed_glyphs, rewrite_text_operations};
use crate::vector::{PaintState, PaintWalk, neutralize_vector_operations, upright_area};
use pdf_content::Operation;
use pdf_graphics::{Matrix, Rect};
use pdf_objects::limits::{
    GLYPH_BYTES, Limit, charge, charge_values, dictionary_cost, for_step, keep, spend,
};
use pdf_objects::{
    ObjectRef, PageInfo, PdfDictionary, PdfError, PdfFile, PdfObject, PdfResult, PdfStream,
    PdfValue,
};
use pdf_targets::{NormalizedPageTarget, NormalizedRedactionPlan, targets_select_glyph};
use pdf_text::{Glyph, InvocationPath, form_matrix, form_resources};

/// What a `Do` operator with a given name draws. A name that draws nothing,
/// because no object is behind it, has no entry.
#[derive(Debug, Clone)]
pub(crate) enum XObjectKind {
    Image {
        object_ref: ObjectRef,
        /// `/Width` and `/Height`, when they are whole numbers.
        size: Option<(i64, i64)>,
    },
    Form {
        object_ref: ObjectRef,
        /// `None` when the entry is missing or malformed. It says nothing
        /// about where the content is then.
        bbox: Option<Rect>,
        matrix: Matrix,
    },
    /// An XObject this engine cannot handle, with the reason. It is an error
    /// where it is drawn; naming it in the resources harms nobody.
    Unusable(PdfError),
}

impl XObjectKind {
    fn object_ref(&self) -> Option<ObjectRef> {
        match self {
            Self::Image { object_ref, .. } | Self::Form { object_ref, .. } => Some(*object_ref),
            Self::Unusable(_) => None,
        }
    }
}

/// The XObjects a page's resources name.
pub(crate) fn load_xobjects(
    file: &PdfFile,
    resources: &PdfDictionary,
) -> PdfResult<BTreeMap<String, XObjectKind>> {
    let mut output = BTreeMap::new();
    add_xobjects(file, resources, &mut output)?;
    Ok(output)
}

/// Adds the XObjects `resources` names to `output`, hiding entries of the
/// same name. For a Form, `output` starts with what its caller sees: a name
/// a Form does not define is looked up there, as extraction does.
fn add_xobjects(
    file: &PdfFile,
    resources: &PdfDictionary,
    output: &mut BTreeMap<String, XObjectKind>,
) -> PdfResult<()> {
    for (name, value) in xobject_entries(file, resources)?.into_iter().flatten() {
        let kind = match value {
            PdfValue::Reference(object_ref) => match file.objects.get(object_ref) {
                // A reference to nothing is null (ISO 32000-1 7.3.10), and a
                // null entry is no entry (7.3.7).
                None | Some(PdfObject::Value(PdfValue::Null)) => continue,
                Some(PdfObject::Stream(stream)) => xobject_kind(file, *object_ref, &stream.dict),
                Some(PdfObject::Value(_)) => Err(PdfError::Corrupt(
                    "XObject reference does not point to a stream".to_string(),
                )),
            },
            PdfValue::Null => continue,
            _ => Err(PdfError::Unsupported(
                "direct XObjects are not supported".to_string(),
            )),
        };
        output.insert(name.clone(), kind.unwrap_or_else(XObjectKind::Unusable));
    }
    Ok(())
}

/// The `/XObject` dictionary of `resources`, or `None` when there is none.
pub(crate) fn xobject_entries<'a>(
    file: &'a PdfFile,
    resources: &'a PdfDictionary,
) -> PdfResult<Option<&'a PdfDictionary>> {
    let Some(value) = resources.get("XObject") else {
        return Ok(None);
    };
    match file.resolve(value) {
        Ok(PdfValue::Null) | Err(PdfError::MissingObject(_)) => Ok(None),
        _ => file.resolve_dict(value).map(Some),
    }
}

fn xobject_kind(
    file: &PdfFile,
    object_ref: ObjectRef,
    dict: &PdfDictionary,
) -> PdfResult<XObjectKind> {
    match resolved_entry(file, dict, "Subtype")
        .and_then(PdfValue::as_name)
        .unwrap_or("")
    {
        "Image" => {
            // A page can name one image any number of times, so nothing of it
            // is copied.
            let side = |key| resolved_entry(file, dict, key)?.as_integer();
            let size = side("Width").zip(side("Height"));
            Ok(XObjectKind::Image { object_ref, size })
        }
        "Form" => Ok(XObjectKind::Form {
            object_ref,
            bbox: form_bbox(file, dict),
            matrix: form_matrix(file, dict)?,
        }),
        other => Err(PdfError::Unsupported(format!(
            "XObject subtype {other} is not supported"
        ))),
    }
}

fn resolved_entry<'a>(
    file: &'a PdfFile,
    dict: &'a PdfDictionary,
    key: &str,
) -> Option<&'a PdfValue> {
    file.resolve(dict.get(key)?).ok()
}

fn form_bbox(file: &PdfFile, dict: &PdfDictionary) -> Option<Rect> {
    let values = resolved_entry(file, dict, "BBox")?.as_array()?;
    let mut numbers = [0.0; 4];
    if values.len() != numbers.len() {
        return None;
    }
    for (slot, value) in numbers.iter_mut().zip(values) {
        *slot = file.resolve(value).ok()?.as_number()?;
    }
    let [left, bottom, right, top] = numbers;
    Some(
        Rect {
            x: left,
            y: bottom,
            width: right - left,
            height: top - bottom,
        }
        .normalize(),
    )
}

/// How deep Forms may nest. Extraction refuses a page at the same depth, so
/// every text it finds can be redacted.
const MAX_FORM_REDACTION_DEPTH: usize = 16;

/// What copying one name in reach costs, or comparing it, in steps.
const NAME_STEPS: usize = 16;

/// What rewriting a Form for one placement costs whatever is in it, in steps:
/// it is read, written, compared with the original and read again.
const FORM_COPY_STEPS: usize = 1024;

/// Gives the Forms one page draws their redacted copies.
///
/// It walks the content the way extraction does and keeps the path of `Do`
/// operations it came by, which is the [`Glyph::invocation`] of the glyphs
/// it meets. So a Form is handled once for each place it is drawn at, with
/// the matrix and the glyphs of that place.
struct FormPass<'a> {
    file: &'a mut PdfFile,
    page_index: usize,
    targets: &'a [&'a NormalizedPageTarget],
    page_transform: Matrix,
    plan: &'a NormalizedRedactionPlan,
    glyphs: &'a BTreeMap<InvocationPath, Vec<Glyph>>,
    report: &'a mut ApplyReport,
    originals: &'a mut Vec<DisplacedOriginal>,
    removed: &'a mut Vec<FormRemovals>,
    /// The `Do` operations that lead to the stream being walked.
    path: Vec<usize>,
    /// The Forms being drawn, outermost first.
    drawing: Vec<ObjectRef>,
    /// The page's name for the outermost of them.
    page_name: String,
    /// The answers [`FormPass::draws_itself`] gave.
    draws_itself: Vec<(ObjectRef, String, bool)>,
}

impl FormPass<'_> {
    /// Handles every Form `operations` draws, and points the `Do` of each
    /// one that lost something at its copy. Returns the copies by the new
    /// name each was given; the caller adds them to the resources.
    ///
    /// The name is always new. The old one can still be in use: by another
    /// placement, or by a Form that has no such entry of its own.
    ///
    /// `scopes` are the resources in reach, the outermost first, and `state`
    /// is the one the stream starts with.
    fn redact_drawn_forms<'s>(
        &mut self,
        operations: &mut [Operation],
        scopes: &[&'s PdfDictionary],
        xobjects: &BTreeMap<String, XObjectKind>,
        state: PaintState<'s>,
    ) -> PdfResult<BTreeMap<String, ObjectRef>> {
        let mut copies = BTreeMap::new();
        let mut numbers: BTreeMap<String, usize> = BTreeMap::new();
        let mut walk = PaintWalk::new(state);
        for (index, operation) in operations.iter_mut().enumerate() {
            walk.step(self.file, scopes, operation)?;
            walk.follow_clip(operation, self.page_transform)?;
            if operation.operator != "Do" {
                continue;
            }
            let name = operand_name(operation, 0)?;
            let Some(XObjectKind::Form {
                object_ref,
                bbox,
                matrix,
            }) = xobjects.get(name)
            else {
                continue;
            };
            self.path.push(index);
            let form_ctm = matrix.multiply(walk.state.ctm);
            let copy = if self.meets_a_target(*bbox, form_ctm) {
                if self.path.len() == 1 {
                    self.page_name = name.to_string();
                }
                // A Form starts with the state at its `Do` (ISO 32000-1
                // 8.10.1).
                let mut state = walk.state.clone();
                let to_page = form_ctm.multiply(self.page_transform);
                state.enter_form(form_ctm, bbox.and_then(|area| upright_area(area, to_page)));
                // What it copies is held while the Forms inside it are read, and
                // the removed glyphs until the page is done.
                let known = self.removed.len();
                let copy = for_step(|| self.redact_form(*object_ref, state, scopes, xobjects))?;
                let removed = self.removed[known..].iter();
                let glyphs: usize = removed.map(|form| form.stream.glyphs.len()).sum();
                charge(Limit::Memory, glyphs * GLYPH_BYTES)?;
                copy
            } else {
                None
            };
            self.path.pop();
            if let Some(copy) = copy {
                let number = numbers.entry(name.to_string()).or_default();
                let name = unused_name(name, number, |name| {
                    xobjects.contains_key(name) || copies.contains_key(name)
                });
                copies.insert(name.clone(), copy);
                operation.operands[0] = PdfValue::Name(name);
            }
        }
        Ok(copies)
    }

    /// Whether a target touches the Form at this placement: its `/BBox`, or
    /// a glyph it or a Form inside it shows. A glyph outside the box is
    /// clipped away, but the text is still there to be copied.
    fn meets_a_target(&self, bbox: Option<Rect>, form_ctm: Matrix) -> bool {
        let to_page = form_ctm.multiply(self.page_transform);
        let touches_box = |target: &&NormalizedPageTarget| {
            bbox.is_none_or(|bbox| target.intersects_quad(&bbox.to_quad().transform(to_page)))
        };
        self.targets.iter().any(touches_box)
            // Paths sort in order of the page, so those that go on from this
            // one follow it.
            || self
                .glyphs
                .range::<[usize], _>((Included(self.path.as_slice()), Unbounded))
                .take_while(|(path, _)| path.starts_with(&self.path))
                .flat_map(|(_, glyphs)| glyphs)
                .any(|glyph| {
                    targets_select_glyph(
                        self.targets,
                        &glyph.selection,
                        glyph.ink_fills_selection(),
                        self.plan.min_glyph_overlap,
                    )
                })
    }

    /// Whether a Form draws itself, directly or through another one. The name
    /// it uses can be its own or that of any caller. A copy draws what the
    /// original does or copies of that, so the original is what is walked,
    /// once for all places where the names mean the same.
    fn draws_itself(
        &mut self,
        form_ref: ObjectRef,
        operations: &[Operation],
        xobjects: &BTreeMap<String, XObjectKind>,
    ) -> bool {
        // The call fails when they are used up, whatever this answers.
        if !hold_names(xobjects.keys(), NAME_STEPS) {
            return true;
        }
        let mut names = XObjectNames::new();
        for (name, kind) in xobjects {
            if let Some(object_ref) = kind.object_ref() {
                names.insert(name.clone(), object_ref);
            }
        }
        let text = names_as_text(&names);
        let _ = spend(self.draws_itself.len() * (1 + text.len() / 1024));
        let known = self
            .draws_itself
            .iter()
            .find(|(form, names, _)| *form == form_ref && *names == text);
        if let Some((.., answer)) = known {
            return *answer;
        }
        let answer = drawn_objects(self.file, operations, names)
            .is_none_or(|drawn| drawn.contains(&form_ref));
        let _ = keep(text.len());
        self.draws_itself.push((form_ref, text, answer));
        answer
    }

    /// Writes the redacted copy of the Form for the placement `self.path`
    /// leads to, or returns `None` when the targets remove nothing from it.
    ///
    /// `state` is the one its content starts with. `callers` are the
    /// resources in reach where it is drawn, and `caller_xobjects` what they
    /// name.
    fn redact_form(
        &mut self,
        form_ref: ObjectRef,
        state: PaintState<'_>,
        callers: &[&PdfDictionary],
        caller_xobjects: &BTreeMap<String, XObjectKind>,
    ) -> PdfResult<Option<ObjectRef>> {
        // A Form that draws itself draws nothing the second time, as in
        // extraction.
        if self.drawing.contains(&form_ref) {
            return Ok(None);
        }
        if self.path.len() > MAX_FORM_REDACTION_DEPTH {
            return Err(PdfError::Unsupported(format!(
                "Form XObject redaction exceeds the supported recursion depth of \
                 {MAX_FORM_REDACTION_DEPTH}"
            )));
        }
        // The copy keeps only what it is drawn with. The rest is not even read:
        // a page can draw one Form thousands of times.
        let original = match self.file.get_object(form_ref)? {
            PdfObject::Stream(stream) => PdfStream {
                dict: drawn_with(&stream.dict)?,
                data: stream.data.clone(),
            },
            PdfObject::Value(_) => {
                return Err(PdfError::Corrupt(format!(
                    "Form XObject {} {} is not a stream",
                    form_ref.object_number, form_ref.generation
                )));
            }
        };
        let own_resources = form_resources(self.file, &original.dict)?;
        let cost = own_resources.map_or(0, dictionary_cost);
        charge(Limit::Steps, cost + FORM_COPY_STEPS)?;
        charge_values(cost)?;
        let own_resources = own_resources.cloned();
        // Most Forms name none of their own. The page can name ten thousand.
        let mut xobjects = Cow::Borrowed(caller_xobjects);
        if let Some(own) = &own_resources {
            let entries = xobject_entries(self.file, own)?;
            if let Some(entries) = entries.filter(|entries| !entries.is_empty()) {
                hold_names(entries.keys().chain(caller_xobjects.keys()), NAME_STEPS);
                charge(Limit::Steps, 0)?;
                add_xobjects(self.file, own, xobjects.to_mut())?;
            }
        }
        let mut scopes = callers.to_vec();
        scopes.extend(&own_resources);
        let resources = scopes[scopes.len() - 1];
        let form_ctm = state.ctm;

        let decoded = pdf_objects::decode_stream(&original)?;
        let parsed = pdf_content::parse_content_stream(&decoded)?;
        ensure_supported_operators(&parsed.operations, ContentScope::Form)?;
        let mut operations = parsed.operations.clone();

        self.drawing.push(form_ref);
        let copies = self.redact_drawn_forms(&mut operations, &scopes, &xobjects, state.clone())?;
        self.drawing.pop();

        let glyphs = self
            .glyphs
            .get(self.path.as_slice())
            .map_or(&[][..], Vec::as_slice);
        let removals = collect_glyph_removals(glyphs, self.targets, self.plan.min_glyph_overlap);
        rewrite_text_operations(&mut operations, &removals.removals, self.plan.mode)?;
        let paths_removed = neutralize_vector_operations(
            self.file,
            &scopes,
            &mut operations,
            self.targets,
            self.page_transform,
            state,
            self.plan.unsupported_image_fallback,
            &mut self.report.warnings,
            &mut self.report.targets,
        )?;
        // Refused rather than drawn as nothing: the samples would have to be
        // removed or masked as well, and only the page's own images are.
        let images = neutralize_image_operations(
            &mut operations,
            self.targets,
            self.page_transform,
            &xobjects,
            form_ctm,
        )?;
        if images.meets_an_image() {
            return Err(PdfError::Unsupported(
                "Image XObjects intersecting redaction targets inside Form XObjects are not \
                 supported safely"
                    .to_string(),
            ));
        }
        if operations == parsed.operations {
            return Ok(None);
        }

        // The copy is another object, so what drew nothing in the original
        // because it was being drawn already would draw all of it in the
        // copy. ISO 32000-1 8.10.1 does not allow such a Form.
        if self.draws_itself(form_ref, &parsed.operations, &xobjects) {
            return Err(PdfError::Unsupported(
                "a Form XObject that draws itself intersects a redaction target".to_string(),
            ));
        }

        let new_resources =
            (!copies.is_empty()).then(|| with_xobjects(self.file, resources, copies));
        self.report.text_glyphs_removed += count_removed_glyphs(&removals.removals);
        self.report.path_paints_removed += paths_removed;
        let mut dict = original.dict;
        for key in ["Length", "Filter", "DecodeParms"] {
            dict.remove(key);
        }
        if let Some(resources) = new_resources {
            dict.insert("Resources".to_string(), PdfValue::Dictionary(resources));
        }
        let serialized = serialize_operations(&operations)?;
        let data = match pdf_objects::flate_encode(&serialized) {
            Ok(compressed) => {
                dict.insert("Filter".to_string(), PdfValue::Name("FlateDecode".into()));
                compressed
            }
            Err(_) => serialized,
        };
        let copy_ref = self.file.allocate_object_ref();
        let data = data.into();
        let stream = PdfObject::Stream(PdfStream { dict, data });
        self.file.insert_object(copy_ref, stream);
        self.removed.push(FormRemovals {
            original_ref: form_ref,
            copy_ref,
            stream: removals,
        });
        self.originals.push(DisplacedOriginal {
            page_index: self.page_index,
            names: self.page_name.clone(),
            original_ref: form_ref,
            kind: if self.path.len() == 1 {
                DisplacedKind::Form
            } else {
                DisplacedKind::NestedForm
            },
            copy_ref: Some(copy_ref),
        });
        Ok(Some(copy_ref))
    }
}

/// `name` with a number behind it that makes it one `is_used` does not know.
/// `number` is the last one given to this name, 0 at first: a page can draw
/// one Form thousands of times.
pub(crate) fn unused_name(
    name: &str,
    number: &mut usize,
    is_used: impl Fn(&str) -> bool,
) -> String {
    loop {
        *number += 1;
        let candidate = format!("{name}-{number}");
        if !is_used(&candidate) {
            return candidate;
        }
    }
}

/// A copy of `resources` whose `/XObject` dictionary is a direct one and has
/// `entries` in it, so that nobody else who uses the dictionary sees them.
pub(crate) fn with_xobjects(
    file: &PdfFile,
    resources: &PdfDictionary,
    entries: BTreeMap<String, ObjectRef>,
) -> PdfDictionary {
    let mut xobjects = xobject_entries(file, resources)
        .ok()
        .flatten()
        .cloned()
        .unwrap_or_default();
    for (name, object_ref) in entries {
        xobjects.insert(name, PdfValue::Reference(object_ref));
    }
    let mut resources = resources.clone();
    resources.insert("XObject".to_string(), PdfValue::Dictionary(xobjects));
    resources
}

/// Splits the glyphs by the content stream their operation index and byte
/// location refer to: the page's own, or a Form at one of its placements.
pub(crate) fn partition_glyphs(
    glyphs: Vec<Glyph>,
) -> (Vec<Glyph>, BTreeMap<InvocationPath, Vec<Glyph>>) {
    let mut page_glyphs = Vec::with_capacity(glyphs.len());
    let mut form_glyphs: BTreeMap<InvocationPath, Vec<Glyph>> = BTreeMap::new();
    for glyph in glyphs {
        if glyph.invocation.is_empty() {
            page_glyphs.push(glyph);
        } else {
            form_glyphs
                .entry(glyph.invocation.clone())
                .or_default()
                .push(glyph);
        }
    }
    (page_glyphs, form_glyphs)
}

/// The Form step of one page: writes the redacted copies, names them in the
/// page's resources and points the page's `Do` operations at them.
///
/// `operations` is a slice because the glyph removals still index it:
/// operations can be edited, not added, dropped or reordered.
#[allow(clippy::too_many_arguments)]
pub(crate) fn redact_page_forms(
    file: &mut PdfFile,
    pages: &mut [PageInfo],
    page_index: usize,
    operations: &mut [Operation],
    targets: &[&NormalizedPageTarget],
    page_transform: Matrix,
    xobjects: &BTreeMap<String, XObjectKind>,
    form_glyphs: &BTreeMap<InvocationPath, Vec<Glyph>>,
    plan: &NormalizedRedactionPlan,
    report: &mut ApplyReport,
    displaced: &mut Displaced,
    removed_in_forms: &mut FormStep,
) -> PdfResult<()> {
    let page = &mut pages[page_index];
    // Here because nothing on the page is changed yet.
    refuse_text_behind_paint(file, page, operations, targets, plan.min_glyph_overlap)?;
    removed_in_forms.last_object_before = file.max_object_number;

    let copies = FormPass {
        file: &mut *file,
        page_index,
        targets,
        page_transform,
        plan,
        glyphs: form_glyphs,
        report: &mut *report,
        originals: &mut displaced.originals,
        removed: removed_in_forms,
        path: Vec::new(),
        drawing: Vec::new(),
        page_name: String::new(),
        draws_itself: Vec::new(),
    }
    .redact_drawn_forms(
        operations,
        &[&page.resources],
        xobjects,
        PaintState::on_page(page),
    )?;
    report.form_xobjects_rewritten += copies.len();
    if !copies.is_empty() {
        page.resources = with_xobjects(file, &page.resources, copies).into();
        write_page_resources_inline(file, page.page_ref, PdfDictionary::clone(&page.resources))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{FormPass, MAX_FORM_REDACTION_DEPTH, unused_name};
    use crate::redact::ApplyReport;
    use crate::vector::PaintState;
    use pdf_graphics::{Color, Matrix};
    use pdf_objects::{ObjectRef, PdfDictionary, PdfFile, XrefForm};
    use pdf_targets::{NormalizedRedactionPlan, RedactionMode, UnsupportedImageFallback};

    #[test]
    fn form_redaction_depth_limit_fails_instead_of_leaving_content_untouched() {
        let mut file = PdfFile {
            version: "1.7".to_string(),
            objects: Default::default(),
            trailer: BTreeMap::new(),
            max_object_number: 0,
            xref_form: XrefForm::Classic,
        };
        let mut report = ApplyReport::default();
        let mut originals = Vec::new();
        let plan = NormalizedRedactionPlan {
            targets: Vec::new(),
            mode: RedactionMode::Redact,
            fill_color: Color::BLACK,
            overlay_text: None,
            remove_intersecting_annotations: true,
            strip_metadata: false,
            strip_attachments: false,
            sanitize_hidden_ocgs: false,
            unsupported_image_fallback: UnsupportedImageFallback::Error,
            allow_invalidating_signatures: false,
            min_glyph_overlap: 0.0,
            strip_navigation: false,
        };
        let error = FormPass {
            file: &mut file,
            page_index: 0,
            targets: &[],
            page_transform: Matrix::identity(),
            plan: &plan,
            glyphs: &BTreeMap::new(),
            report: &mut report,
            originals: &mut originals,
            removed: &mut Vec::new(),
            path: vec![0; MAX_FORM_REDACTION_DEPTH + 1],
            drawing: Vec::new(),
            page_name: String::new(),
            draws_itself: Vec::new(),
        }
        .redact_form(
            ObjectRef::new(1, 0),
            PaintState::new(Matrix::identity()),
            &[&PdfDictionary::new()],
            &BTreeMap::new(),
        )
        .expect_err("over-depth Form content must never pass through");

        assert!(error.to_string().contains("supported recursion depth"));
        assert!(
            originals.is_empty(),
            "a Form refused at the depth limit displaced nothing"
        );
        assert!(
            report.warnings.is_empty(),
            "a hard failure should not be a warning"
        );
    }

    #[test]
    fn a_new_name_collides_with_none_in_use() {
        let mut number = 0;
        let is_used = |name: &str| name == "Fm1-2";
        assert_eq!(unused_name("Fm1", &mut number, is_used), "Fm1-1");
        assert_eq!(unused_name("Fm1", &mut number, is_used), "Fm1-3");
    }
}
