//! Text that reaches the page through a paint and not through a
//! text-showing operator of a stream the engine rewrites: in the cell of a
//! tiling pattern (ISO 32000-1 8.7.3) or in the group of a soft mask
//! (11.6.5.3). Such text cannot be edited here, so it is refused.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use crate::borrowed_names::{BorrowedNames, Named, is_form};
use crate::content::matrix_from_operands;
use crate::objects::{Displaced, DisplacedKind, DisplacedOriginal, write_page_resources_inline};
use crate::removed::FormStep;
use pdf_content::{Operation, parse_content_stream, parse_page_contents};
use pdf_graphics::{Matrix, PageBox, Point, Quad, Rect, StateStack};
use pdf_objects::limits::{Limit, charge, dictionary_memory, for_step, memory_of, spend};
use pdf_objects::{
    ObjectRef, PageInfo, PdfDictionary, PdfError, PdfFile, PdfObject, PdfResult, PdfStream,
    PdfValue, SharedDictionary, decode_stream,
};
use pdf_targets::{NormalizedPageTarget, UnsupportedImageFallback, targets_select_glyph};
use pdf_text::{Glyph, InvocationPath, analyze_page_text};

const MAX_DEPTH: usize = 16;

/// What setting a mask inside a mask costs before its content is looked at.
const GROUP_STEPS: usize = 32;

/// What the cell of a pattern or the group of a mask has in it that a target
/// can be about.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct Contents {
    pub(crate) text: bool,
    /// An image, or a drawing that is more than rectangles and single lines:
    /// those are how a page is ruled and hatched, and say nothing.
    pub(crate) picture: bool,
}

/// What the cell of the tiling pattern `name` has in it, nested Forms,
/// patterns and soft masks included. Text and any error both mean the caller
/// must refuse.
///
/// A shading pattern and a reference to nothing have nothing. A name that
/// `resources` does not define is an error, because some renderers find it in
/// the resources of a caller. [`refuse_text_behind_paint`] knows the callers.
pub(crate) fn look_into_pattern(
    file: &PdfFile,
    resources: &PdfDictionary,
    name: &str,
) -> PdfResult<Contents> {
    let scopes = [resources];
    let answer = match entry(file, &scopes, "Pattern", name) {
        Ok(Some(value)) => match stream_at(file, value) {
            Some(cell) => look_into(file, cell, &scopes, &mut BTreeSet::new(), 0),
            None => Ok(Contents::default()),
        },
        Ok(None) => Err(PdfError::Unsupported("no such resource".to_string())),
        Err(error) => Err(error),
    };
    answer.map_err(|error| {
        PdfError::Unsupported(format!(
            "tiling pattern /{name} intersects a redaction target and cannot be checked for \
             text: {error}"
        ))
    })
}

/// Refuses a page when a target meets text it cannot take out: a path, a
/// letter or a stencil painted with a pattern whose cell shows text, or text
/// in a soft mask. The text of a mask is placed where the mask puts it,
/// whether or not anything is painted through it there: poppler extracts it
/// either way.
///
/// `operations` are the page's own, before any step changed them. Every Form
/// is followed from the place it is drawn at, with the colours that are
/// current there (ISO 32000-1 8.10.1) and with the resources of its callers
/// behind its own, as extraction does.
pub(crate) fn refuse_text_behind_paint(
    file: &PdfFile,
    page: &PageInfo,
    operations: &[Operation],
    targets: &[&NormalizedPageTarget],
    min_glyph_overlap: f64,
) -> PdfResult<()> {
    if !names_a_paint_stream(file, &page.resources) {
        return Ok(());
    }
    let mut walk = PaintWalk {
        file,
        page,
        targets,
        min_glyph_overlap,
        page_transform: page.page_box.normalized_transform(),
        scopes: vec![&page.resources],
        drawing: Vec::new(),
        path: Vec::new(),
        in_mask: false,
        read: BTreeMap::new(),
        streams: Vec::new(),
        removed: None,
        painted: None,
    };
    walk.run(operations, State::new(Matrix::identity()))
}

/// The cells of patterns and the groups of soft masks a page paints with.
#[derive(Default)]
struct Painted {
    /// With the number of paints that use each.
    cells: BTreeMap<ObjectRef, usize>,
    masks: BTreeMap<ObjectRef, usize>,
    /// The masks with a picture under a target, by the name of the graphics
    /// state.
    pictures: BTreeMap<ObjectRef, String>,
    /// The masks through which something was painted that the apply changed, or
    /// that lies under a target on the page itself.
    changed: BTreeSet<ObjectRef>,
    /// The largest object number before the apply: a Form with a larger one is
    /// a redacted copy.
    last_object_before: u32,
    /// The mask being walked.
    mask: Option<(ObjectRef, String)>,
    /// The groups met inside masks. One that is met in the same way again
    /// shows the same again.
    met: BTreeSet<Meeting>,
}

/// How a mask inside a mask is met: the group, the matrix, the resources in
/// reach, and what is being drawn around it, the outer mask first. None of
/// that is drawn a second time inside itself.
type Meeting = (
    ObjectRef,
    [u64; 6],
    Vec<*const PdfDictionary>,
    Vec<ObjectRef>,
);

impl Painted {
    fn by(
        file: &PdfFile,
        page: &PageInfo,
        operations: &[Operation],
        targets: &[&NormalizedPageTarget],
        last_object_before: u32,
    ) -> PdfResult<Self> {
        let mut walk = PaintWalk {
            file,
            page,
            targets,
            min_glyph_overlap: 0.0,
            page_transform: page.page_box.normalized_transform(),
            scopes: vec![&page.resources],
            drawing: Vec::new(),
            path: Vec::new(),
            in_mask: false,
            read: BTreeMap::new(),
            streams: Vec::new(),
            removed: None,
            painted: Some(Self {
                last_object_before,
                ..Self::default()
            }),
        };
        walk.run(operations, State::new(Matrix::identity()))?;
        Ok(walk.painted.unwrap_or_default())
    }

    /// Counts one paint in the current colours, through the current mask. It is
    /// in `form`, or on the page itself, and `is_met` by a target.
    fn count(
        &mut self,
        state: &State<'_>,
        [fills, strokes]: [bool; 2],
        form: Option<&ObjectRef>,
        is_met: bool,
    ) {
        if self.mask.is_some() {
            return;
        }
        let fill = state.fill.as_ref().filter(|_| fills);
        let stroke = state.stroke.as_ref().filter(|_| strokes);
        for tiles in fill.into_iter().chain(stroke) {
            *self.cells.entry(tiles.cell.0).or_default() += 1;
        }
        if let Some(mask) = state.mask {
            *self.masks.entry(mask).or_default() += 1;
            // A Form that lost nothing has no copy.
            if form.map_or(is_met, |form| form.object_number > self.last_object_before) {
                self.changed.insert(mask);
            }
        }
    }

    fn found_picture(&mut self) {
        if let Some((mask, name)) = &self.mask {
            self.pictures.entry(*mask).or_insert_with(|| name.clone());
        }
    }
}

/// Lets go of the patterns and soft masks whose paint the steps before have
/// taken off the page. The operator that sets one is still in the content, and
/// with it the cell or group would stay in the file, with a photograph or a
/// signature that nobody sees any more. The page and the redacted copies of its
/// Forms get an empty one under the same name, in resources that only they have.
///
/// A name that content without resources of its own borrows keeps its meaning:
/// a stamp beside the target is drawn with it. The report says then that the
/// picture stays.
///
/// A mask that is still in use and has a picture under a target cannot be cut.
/// When something under a target was painted through it, it refuses the apply,
/// or, when the plan says that images may go as a whole, becomes one that lets
/// nothing through. Otherwise nothing of the picture was to be seen there: it
/// stays as it is, and the report says so.
#[allow(clippy::too_many_arguments)]
pub(crate) fn settle_paint_sources(
    file: &mut PdfFile,
    page_before: &PageInfo,
    page: &mut PageInfo,
    page_index: usize,
    operations_before: &[Operation],
    targets: &[&NormalizedPageTarget],
    fallback: UnsupportedImageFallback,
    forms: &FormStep,
    borrowed: &BorrowedNames,
    displaced: &mut Displaced,
    warnings: &mut Vec<String>,
) -> PdfResult<()> {
    if !names_a_paint_stream(file, &page_before.resources) {
        return Ok(());
    }
    let last_before = forms.last_object_before;
    let before = Painted::by(file, page_before, operations_before, targets, last_before)?;
    let operations = parse_page_contents(file, page)?.operations;
    let after = Painted::by(file, page, &operations, targets, last_before)?;

    let mut emptied: BTreeSet<ObjectRef> = BTreeSet::new();
    // The masks that have to change although something is still painted
    // through them.
    let mut closed: BTreeSet<ObjectRef> = BTreeSet::new();
    for (mask, name) in &after.pictures {
        let Some(uses) = after.masks.get(mask) else {
            continue;
        };
        let is_changed = before.changed.contains(mask)
            || after.changed.contains(mask)
            || before.masks.get(mask) != Some(uses);
        if !is_changed {
            warnings.push(format!(
                "page {page_index}: a picture in the soft mask of graphics state /{name} lies \
                 under a redaction target and is not removed from the file; nothing that a target \
                 touches is painted through the mask"
            ));
            continue;
        }
        if fallback == UnsupportedImageFallback::Error {
            return Err(PdfError::Unsupported(format!(
                "page {page_index}: a picture in the soft mask of graphics state /{name} lies \
                 under a redaction target and cannot be cut; set unsupportedImageFallback to \
                 \"remove\" to let go of what is painted through the mask"
            )));
        }
        emptied.insert(*mask);
        closed.insert(*mask);
        warnings.push(format!(
            "page {page_index}: what is painted through the soft mask of graphics state /{name} \
             is not shown any more, because a picture in the mask lies under a redaction target"
        ));
    }
    for (kind, before, after) in [
        ("tiling pattern", &before.cells, &after.cells),
        ("soft mask", &before.masks, &after.masks),
    ] {
        for (source, uses) in before {
            let left = after.get(source).copied().unwrap_or(0);
            if left == 0 {
                emptied.insert(*source);
            }
            // What stays for another place is reported after the sweep.
            if (left < *uses || closed.contains(source)) && has_picture(file, *source, page_before)
            {
                displaced.originals.push(DisplacedOriginal {
                    page_index,
                    names: kind.to_string(),
                    original_ref: *source,
                    kind: DisplacedKind::PaintSource,
                    copy_ref: None,
                });
            }
        }
    }
    if emptied.is_empty() {
        return Ok(());
    }

    let mut empty_copies: BTreeMap<ObjectRef, ObjectRef> = BTreeMap::new();
    for source in emptied {
        if let Some(PdfObject::Stream(stream)) = file.objects.get(&source) {
            charge(Limit::Memory, dictionary_memory(&stream.dict))?;
            let copy = PdfObject::Stream(empty_copy(stream));
            let copy_ref = file.allocate_object_ref();
            file.insert_object(copy_ref, copy);
            empty_copies.insert(source, copy_ref);
        }
    }
    let page_resources = page.resources.clone();
    if let Some(resources) = with_empty_sources(file, &page_resources, &empty_copies, borrowed)? {
        page.resources = resources.clone().into();
        write_page_resources_inline(file, page.page_ref, resources)?;
    }
    for form in forms.iter() {
        let Some(PdfObject::Stream(stream)) = file.objects.get(&form.copy_ref) else {
            continue;
        };
        let Some(own) = own_resources(file, stream)? else {
            continue;
        };
        charge(Limit::Memory, dictionary_memory(own))?;
        let own = own.clone();
        let new = with_empty_sources(file, &own, &empty_copies, borrowed)?;
        if let (Some(new), PdfObject::Stream(stream)) = (new, file.get_object_mut(form.copy_ref)?) {
            let new = PdfValue::Dictionary(new);
            stream.dict.insert("Resources".to_string(), new);
        }
    }
    // The mask can also be set where it was not replaced.
    if !closed.is_empty() {
        let operations = parse_page_contents(file, page)?.operations;
        let left = Painted::by(file, page, &operations, targets, last_before)?;
        let mut pictures = left.pictures.iter();
        let is_open = |mask| closed.contains(mask) && left.masks.contains_key(mask);
        if let Some((_, name)) = pictures.find(|(mask, _)| is_open(*mask)) {
            return Err(PdfError::Unsupported(format!(
                "page {page_index}: a picture in the soft mask of graphics state /{name} lies \
                 under a redaction target, and the mask cannot be let go of, because other \
                 content is drawn with it as well, or may be; move the target off the picture, or \
                 over all that is painted through the mask"
            )));
        }
    }
    Ok(())
}

fn has_picture(file: &PdfFile, source: ObjectRef, page: &PageInfo) -> bool {
    let Some(PdfObject::Stream(stream)) = file.objects.get(&source) else {
        return false;
    };
    let scopes = [&*page.resources];
    let contents = look_into(file, (source, stream), &scopes, &mut BTreeSet::new(), 0);
    contents.map_or(true, |contents| contents.text || contents.picture)
}

/// The cell or group without its content.
fn empty_copy(stream: &PdfStream) -> PdfStream {
    const KEPT: &[&str] = &[
        "Type",
        "Subtype",
        "BBox",
        "Matrix",
        "Group",
        "FormType",
        // Of a pattern.
        "PatternType",
        "PaintType",
        "TilingType",
        "XStep",
        "YStep",
    ];
    let mut dict = stream.dict.clone();
    dict.retain(|key, _| KEPT.contains(&key.as_str()));
    let none = PdfValue::Dictionary(PdfDictionary::new());
    dict.insert("Resources".to_string(), none);
    PdfStream {
        dict,
        data: Vec::new().into(),
    }
}

/// `resources` with the empty copies in place of their originals, or `None`
/// when it names none of them but by a borrowed name.
fn with_empty_sources(
    file: &mut PdfFile,
    resources: &PdfDictionary,
    copies: &BTreeMap<ObjectRef, ObjectRef>,
    borrowed: &BorrowedNames,
) -> PdfResult<Option<PdfDictionary>> {
    let mut new: Option<PdfDictionary> = None;
    for (category, kind) in [("Pattern", Named::Pattern), ("ExtGState", Named::ExtGState)] {
        let entries = resources.get(category);
        let Some(entries) = entries.and_then(|entries| file.resolve_dict(entries).ok()) else {
            continue;
        };
        charge(Limit::Steps, entries.len())?;
        // The names, with the copy each gets.
        let mut found: Vec<(String, ObjectRef)> = Vec::new();
        for (name, value) in entries {
            let source = match (kind, value) {
                (Named::Pattern, PdfValue::Reference(cell)) => Some(*cell),
                (Named::Pattern, _) => None,
                _ => soft_mask_group(file, value).map(|(group, _)| group),
            };
            let copy = source.and_then(|source| copies.get(&source));
            if let Some(copy) = copy.filter(|_| !borrowed.has(file, kind, name)) {
                found.push((name.clone(), *copy));
            }
        }
        if found.is_empty() {
            continue;
        }
        charge(Limit::Memory, dictionary_memory(entries))?;
        let mut entries = entries.clone();
        // Any number of names can stand for one graphics state.
        let mut states: BTreeMap<ObjectRef, ObjectRef> = BTreeMap::new();
        for (name, copy) in found {
            let value = match entries.get(&name) {
                Some(PdfValue::Reference(state)) if kind == Named::ExtGState => {
                    let known = states.get(state).copied();
                    let state_ref = match known {
                        Some(known) => known,
                        None => {
                            let (state, state_ref) =
                                (masked_by(file, &entries[&name], copy)?, *state);
                            let new = file.allocate_object_ref();
                            file.insert_object(new, PdfObject::Value(state));
                            states.insert(state_ref, new);
                            new
                        }
                    };
                    PdfValue::Reference(state_ref)
                }
                Some(state) if kind == Named::ExtGState => masked_by(file, state, copy)?,
                _ => PdfValue::Reference(copy),
            };
            entries.insert(name, value);
        }
        if new.is_none() {
            charge(Limit::Memory, dictionary_memory(resources))?;
        }
        let new = new.get_or_insert_with(|| resources.clone());
        new.insert(category.to_string(), PdfValue::Dictionary(entries));
    }
    Ok(new)
}

/// The graphics state `state` with the empty `group` as its mask. Nothing is
/// opaque in there. By its luminosity it could be, through a backdrop or a
/// transfer function.
fn masked_by(file: &PdfFile, state: &PdfValue, group: ObjectRef) -> PdfResult<PdfValue> {
    let state = file.resolve_dict(state)?;
    charge(Limit::Memory, dictionary_memory(state))?;
    let mask = PdfDictionary::from([
        ("S".to_string(), PdfValue::Name("Alpha".to_string())),
        ("G".to_string(), PdfValue::Reference(group)),
    ]);
    let mut state = state.clone();
    state.insert("SMask".to_string(), PdfValue::Dictionary(mask));
    Ok(PdfValue::Dictionary(state))
}

/// Whether a pattern cell or a soft mask can be reached from `resources` at
/// all. Most pages have none, and need no walk.
fn names_a_paint_stream(file: &PdfFile, resources: &PdfDictionary) -> bool {
    let mut seen = BTreeSet::new();
    // Thousands of Forms can share one dictionary, which lists them all.
    let mut gone_through: BTreeSet<*const PdfDictionary> = BTreeSet::new();
    let mut queue = vec![resources];
    while let Some(resources) = queue.pop() {
        if !gone_through.insert(std::ptr::from_ref(resources)) {
            continue;
        }
        let values = |category| {
            let entries = resources.get(category);
            let entries = entries.and_then(|entries| file.resolve_dict(entries).ok());
            entries.into_iter().flat_map(|entries| entries.values())
        };
        if values("Pattern").any(|value| stream_at(file, value).is_some())
            || values("ExtGState").any(|value| soft_mask_group(file, value).is_some())
        {
            return true;
        }
        for (form_ref, form) in values("XObject").filter_map(|value| stream_at(file, value)) {
            if seen.insert(form_ref) {
                let own = form.dict.get("Resources");
                queue.extend(own.and_then(|own| file.resolve_dict(own).ok()));
            }
        }
    }
    false
}

/// A tiling pattern as the current colour: its cell, and the resources that
/// were in force where it was set.
struct Tiles<'a> {
    name: String,
    cell: StreamAt<'a>,
    scopes: Vec<&'a PdfDictionary>,
}

/// The part of the graphics state that decides what a paint covers.
#[derive(Clone)]
struct State<'a> {
    ctm: Matrix,
    line_width: f64,
    text_mode: i64,
    fill: Option<Rc<Tiles<'a>>>,
    stroke: Option<Rc<Tiles<'a>>>,
    /// The group of the current soft mask.
    mask: Option<ObjectRef>,
    /// False inside a Form whose box no target meets: what it paints there
    /// is clipped away.
    in_reach: bool,
}

impl State<'_> {
    fn new(ctm: Matrix) -> Self {
        Self {
            ctm,
            line_width: 1.0,
            text_mode: 0,
            fill: None,
            stroke: None,
            mask: None,
            in_reach: true,
        }
    }
}

/// What was read of one stream. A page can use the same one thousands of
/// times.
#[derive(Default)]
struct ReadStream {
    operations: Option<Rc<Vec<Operation>>>,
    in_scope: Vec<ReadInScope>,
}

/// What a stream shows depends on the resources its names are looked up in.
struct ReadInScope {
    scopes: Vec<*const PdfDictionary>,
    contents: PdfResult<Contents>,
    /// Of a mask: its glyphs, in its own space.
    glyphs: Option<Rc<Vec<Quad>>>,
}

struct PaintWalk<'a, 'b> {
    file: &'a PdfFile,
    page: &'a PageInfo,
    targets: &'b [&'b NormalizedPageTarget],
    min_glyph_overlap: f64,
    page_transform: Matrix,
    /// Outermost first.
    scopes: Vec<&'a PdfDictionary>,
    /// The Forms and masks being walked. One that draws itself draws nothing
    /// the second time.
    drawing: Vec<ObjectRef>,
    /// The `Do` operations that lead here: the `invocation` of a glyph.
    path: Vec<usize>,
    in_mask: bool,
    /// Positions in `streams`.
    read: BTreeMap<ObjectRef, usize>,
    streams: Vec<ReadStream>,
    /// The text-showing operations a target takes glyphs from.
    removed: Option<Vec<(InvocationPath, usize)>>,
    /// Set to find out what the page paints with, and to refuse nothing.
    painted: Option<Painted>,
}

impl<'a> PaintWalk<'a, '_> {
    fn run(&mut self, operations: &[Operation], mut state: State<'a>) -> PdfResult<()> {
        // A stream can be walked for each place that uses it.
        charge(Limit::Steps, operations.len())?;
        let mut saved = StateStack::new();
        let mut path: Option<Rect> = None;
        let mut shape = Shape::default();
        for (index, operation) in operations.iter().enumerate() {
            shape.add(&operation.operator);
            let operands = &operation.operands;
            let last_name = operands.last().and_then(PdfValue::as_name);
            let number = || operands.first().and_then(PdfValue::as_number);
            match operation.operator.as_str() {
                "q" => saved.push(state.clone()),
                "Q" => state = saved.pop().unwrap_or(state),
                "cm" => state.ctm = matrix_from_operands(operands)?.multiply(state.ctm),
                "w" => state.line_width = number().unwrap_or(state.line_width),
                "Tr" => {
                    state.text_mode = operands.first().and_then(PdfValue::as_integer).unwrap_or(0)
                }
                "scn" => state.fill = self.tiles(last_name)?,
                "SCN" => state.stroke = self.tiles(last_name)?,
                "cs" | "sc" | "g" | "rg" | "k" => state.fill = None,
                "CS" | "SC" | "G" | "RG" | "K" => state.stroke = None,
                "gs" => {
                    let name = last_name.unwrap_or_default();
                    // Without a definition anywhere it sets nothing.
                    let Some(value) = entry(self.file, &self.scopes, "ExtGState", name)? else {
                        continue;
                    };
                    let width = self.file.resolve_dict(value).ok();
                    let width =
                        width.and_then(|entries| self.file.resolve(entries.get("LW")?).ok());
                    if let Some(width) = width.and_then(PdfValue::as_number) {
                        state.line_width = width;
                    }
                    let mask = self.file.resolve_dict(value).ok();
                    if mask.is_some_and(|entries| entries.contains_key("SMask")) {
                        state.mask = None;
                    }
                    if let Some(group) = soft_mask_group(self.file, value) {
                        state.mask = Some(group.0);
                        if self.painted.is_some() {
                            self.look_for_pictures(group, name, state.ctm)?;
                        } else {
                            self.mask(group, name, state.ctm)?;
                        }
                    }
                }
                "m" | "l" | "c" | "v" | "y" | "re" => {
                    let to_page = state.ctm.multiply(self.page_transform);
                    path = with_points(path, &operation.operator, operands, to_page);
                }
                operator @ ("f" | "F" | "f*" | "S" | "s" | "B" | "B*" | "b" | "b*" | "n") => {
                    let is_drawing = std::mem::take(&mut shape).is_drawing;
                    let Some(area) = path.take() else { continue };
                    if self.painted.is_some() {
                        // What the apply took the paint of uses nothing.
                        if operator == "n" {
                            continue;
                        }
                        let fills = !matches!(operator, "S" | "s");
                        let strokes = !matches!(operator, "f" | "F" | "f*");
                        let is_picture =
                            is_drawing || self.paints_a_picture(&state, fills, strokes);
                        let is_met = (is_picture || state.mask.is_some())
                            && self.meets(&state, stroked(area, &state, self.page_transform));
                        let form = self.drawing.last();
                        if let Some(painted) = &mut self.painted {
                            painted.count(&state, [fills, strokes], form, is_met);
                            if is_picture && is_met {
                                painted.found_picture();
                            }
                        }
                        continue;
                    }
                    if !matches!(operator, "S" | "s" | "n") && self.meets(&state, area) {
                        self.refuse_tiles(state.fill.as_deref())?;
                    }
                    if !matches!(operator, "f" | "F" | "f*" | "n")
                        && self.meets(&state, stroked(area, &state, self.page_transform))
                    {
                        self.refuse_tiles(state.stroke.as_deref())?;
                    }
                }
                "Tj" | "TJ" | "'" | "\"" if self.painted.is_some() => {
                    if operands.iter().any(holds_codes) {
                        // Where its letters are is not worked out here.
                        let is_met = state.in_reach && self.paints_a_picture(&state, true, true);
                        let form = self.drawing.last();
                        if let Some(painted) = &mut self.painted {
                            painted.count(&state, [true, true], form, true);
                            if is_met {
                                painted.found_picture();
                            }
                        }
                    }
                }
                "BI" | "sh" => {
                    let square = UNIT_SQUARE.to_quad();
                    let to_page = state.ctm.multiply(self.page_transform);
                    let is_image = operation.operator == "BI";
                    let is_met = state.in_reach
                        && (!is_image || self.meets_quad(&square.transform(to_page)));
                    // No step cuts a shading, so in a Form too it goes by the
                    // place.
                    let form = self.drawing.last().filter(|_| is_image);
                    if let Some(painted) = &mut self.painted {
                        painted.count(&state, [true, false], form, is_met);
                        if is_image && is_met {
                            painted.found_picture();
                        }
                    }
                }
                "Tj" | "TJ" | "'" | "\"" => {
                    let fill = state.fill.as_deref();
                    let fill = fill.filter(|_| matches!(state.text_mode, 0 | 2 | 4 | 6));
                    let stroke = state.stroke.as_deref();
                    let stroke = stroke.filter(|_| matches!(state.text_mode, 1 | 2 | 5 | 6));
                    // The glyphs of a mask under a target are refused anyway.
                    if fill.or(stroke).is_some() && !self.in_mask && self.loses_glyphs(index)? {
                        self.refuse_tiles(fill)?;
                        self.refuse_tiles(stroke)?;
                    }
                }
                "Do" => {
                    self.path.push(index);
                    self.draw(last_name.unwrap_or_default(), &state)?;
                    self.path.pop();
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// The pattern `scn` selects. A shading has no content stream, and a
    /// name nobody defines paints nothing.
    fn tiles(&self, name: Option<&str>) -> PdfResult<Option<Rc<Tiles<'a>>>> {
        let Some(name) = name else { return Ok(None) };
        let value = entry(self.file, &self.scopes, "Pattern", name)?;
        let cell = value.and_then(|value| stream_at(self.file, value));
        Ok(cell.map(|cell| {
            Rc::new(Tiles {
                name: name.to_string(),
                cell,
                scopes: self.scopes.clone(),
            })
        }))
    }

    fn meets(&self, state: &State<'_>, area: Rect) -> bool {
        state.in_reach
            && self
                .targets
                .iter()
                .any(|target| target.intersects_rect(&area))
    }

    fn meets_quad(&self, quad: &Quad) -> bool {
        self.targets
            .iter()
            .any(|target| target.intersects_quad(quad))
    }

    /// Whether what is painted in a soft mask shows a picture that is in the
    /// cell of a pattern. One that cannot be read may have any.
    fn paints_a_picture(&mut self, state: &State<'a>, fills: bool, strokes: bool) -> bool {
        if self
            .painted
            .as_ref()
            .is_none_or(|painted| painted.mask.is_none())
        {
            return false;
        }
        let fill = state.fill.as_deref().filter(|_| fills);
        let stroke = state.stroke.as_deref().filter(|_| strokes);
        fill.into_iter().chain(stroke).any(|tiles| {
            let contents = &self.in_scope(tiles.cell, &tiles.scopes).contents;
            contents.as_ref().map_or(true, |contents| contents.picture)
        })
    }

    fn refuse_tiles(&mut self, tiles: Option<&Tiles<'a>>) -> PdfResult<()> {
        let Some(tiles) = tiles else { return Ok(()) };
        match self.in_scope(tiles.cell, &tiles.scopes).contents.clone() {
            Ok(Contents { text: false, .. }) => Ok(()),
            Ok(_) => Err(PdfError::Unsupported(format!(
                "text in tiling pattern /{} is painted under a redaction target and cannot be \
                 removed",
                tiles.name
            ))),
            Err(error) => Err(refusal("tiling pattern", &tiles.name, &error)),
        }
    }

    fn read(&mut self, stream_ref: ObjectRef) -> &mut ReadStream {
        let index = *self.read.entry(stream_ref).or_insert(self.streams.len());
        if index == self.streams.len() {
            self.streams.push(ReadStream::default());
        }
        &mut self.streams[index]
    }

    fn in_scope(&mut self, stream: StreamAt<'a>, scopes: &[&'a PdfDictionary]) -> &mut ReadInScope {
        let file = self.file;
        let known = &mut self.read(stream.0).in_scope;
        let same = |read: &ReadInScope| {
            let pairs = read.scopes.iter().zip(scopes);
            read.scopes.len() == scopes.len()
                && pairs.into_iter().all(|(a, b)| std::ptr::eq(*a, *b))
        };
        let _ = spend(known.len() / 4);
        let index = known.iter().position(same).unwrap_or(known.len());
        if index == known.len() {
            known.push(ReadInScope {
                scopes: scopes
                    .iter()
                    .map(|scope| std::ptr::from_ref(*scope))
                    .collect(),
                contents: look_into(file, stream, scopes, &mut BTreeSet::new(), 0),
                glyphs: None,
            });
        }
        &mut known[index]
    }

    /// Whether a target takes a glyph out of the operation `index` of the
    /// stream being walked.
    fn loses_glyphs(&mut self, index: usize) -> PdfResult<bool> {
        if self.removed.is_none() {
            let glyphs = analyze_page_text(self.file, 0, self.page)?.glyphs;
            let removed = glyphs.into_iter().filter(|glyph| {
                targets_select_glyph(
                    self.targets,
                    &glyph.selection,
                    glyph.ink_fills_selection(),
                    self.min_glyph_overlap,
                )
            });
            let places = removed.map(|glyph| (glyph.invocation, glyph.operation_index));
            self.removed = Some(places.collect());
        }
        let is_here = |(path, operation): &(InvocationPath, usize)| {
            *operation == index && **path == *self.path
        };
        charge(
            Limit::Steps,
            self.removed.as_ref().map_or(0, |places| places.len()) / 8,
        )?;
        Ok(self
            .removed
            .as_ref()
            .is_some_and(|places| places.iter().any(is_here)))
    }

    /// `Do`: a Form, or a stencil, which is painted in the current colour.
    fn draw(&mut self, name: &str, state: &State<'a>) -> PdfResult<()> {
        let value = entry(self.file, &self.scopes, "XObject", name)?;
        let Some((stream_ref, stream)) = value.and_then(|value| stream_at(self.file, value)) else {
            return Ok(());
        };
        if !is_form(self.file, stream) {
            let to_page = state.ctm.multiply(self.page_transform);
            let quad = UNIT_SQUARE.to_quad().transform(to_page);
            let is_met = state.in_reach && self.meets_quad(&quad);
            let is_stencil = stream.dict.get("ImageMask");
            let is_stencil = is_stencil.map(|value| self.file.resolve(value));
            let is_stencil = matches!(is_stencil, Some(Ok(PdfValue::Bool(true))));
            let form = self.drawing.last();
            if let Some(painted) = &mut self.painted {
                painted.count(state, [is_stencil, false], form, is_met);
                if is_met {
                    painted.found_picture();
                }
                return Ok(());
            }
            if is_stencil && is_met {
                self.refuse_tiles(state.fill.as_deref())?;
            }
            return Ok(());
        }
        let mut inner = state.clone();
        inner.ctm = group_matrix(self.file, stream)?.multiply(state.ctm);
        inner.in_reach = state.in_reach && self.is_in_reach(stream, inner.ctm);
        self.enter((stream_ref, stream), inner)
    }

    /// Whether a target meets the box of a Form or a group.
    fn is_in_reach(&self, stream: &PdfStream, ctm: Matrix) -> bool {
        box_corners(self.file, stream).is_none_or(|area| {
            let to_page = ctm.multiply(self.page_transform);
            self.meets_quad(&area.to_quad().transform(to_page))
        })
    }

    /// Walks the content of a Form or of a mask.
    fn enter(&mut self, (stream_ref, stream): StreamAt<'a>, state: State<'a>) -> PdfResult<()> {
        if self.drawing.contains(&stream_ref) {
            return Ok(());
        }
        if self.drawing.len() >= MAX_DEPTH {
            return Err(PdfError::Unsupported(format!(
                "Form XObjects nested more than {MAX_DEPTH} deep"
            )));
        }
        let operations = match &self.read(stream_ref).operations {
            Some(known) => Rc::clone(known),
            None => {
                let parsed = Rc::new(parse_content_stream(&decode_stream(stream)?)?.operations);
                self.read(stream_ref).operations = Some(Rc::clone(&parsed));
                parsed
            }
        };
        let own = own_resources(self.file, stream)?;
        self.scopes.extend(own);
        self.drawing.push(stream_ref);
        let result = self.run(&operations, state);
        self.drawing.pop();
        if own.is_some() {
            self.scopes.pop();
        }
        result
    }

    /// `gs` with a soft mask. `ctm` places the mask: the matrix that is
    /// current where the graphics state is set (11.6.5.1).
    fn mask(&mut self, group: StreamAt<'a>, name: &str, ctm: Matrix) -> PdfResult<()> {
        let refused = |error| refusal("the soft mask of graphics state", name, &error);
        let scopes = self.scopes.clone();
        if self.drawing.contains(&group.0) {
            return Ok(());
        }
        let file = self.file;
        let read = self.in_scope(group, &scopes);
        if !read.contents.clone().map_err(refused)?.text {
            return Ok(());
        }
        let glyphs = match &read.glyphs {
            Some(known) => Rc::clone(known),
            None => {
                let found = for_step(|| glyphs_of(file, group, &scopes));
                let found = Rc::new(found.map_err(refused)?);
                read.glyphs = Some(Rc::clone(&found));
                found
            }
        };
        let ctm = group_matrix(self.file, group.1)
            .map_err(refused)?
            .multiply(ctm);
        let to_page = ctm.multiply(self.page_transform);
        if glyphs
            .iter()
            .any(|quad| targets_select_glyph(self.targets, &quad.transform(to_page), false, 0.0))
        {
            return Err(PdfError::Unsupported(format!(
                "text in the soft mask of graphics state /{name} lies under a redaction target \
                 and cannot be removed"
            )));
        }
        // What it paints with patterns and masks of its own.
        let own = own_resources(self.file, group.1)?;
        if own.is_none_or(|own| names_a_paint_stream(self.file, own)) {
            let was_in_mask = std::mem::replace(&mut self.in_mask, true);
            let result = self.enter(group, State::new(ctm));
            self.in_mask = was_in_mask;
            result?;
        }
        Ok(())
    }
}

impl<'a> PaintWalk<'a, '_> {
    /// Looks for pictures under a target in a soft mask, with the content of
    /// the mask placed as in [`PaintWalk::mask`]. A mask inside a mask counts
    /// as a part of the outer one.
    fn look_for_pictures(&mut self, group: StreamAt<'a>, name: &str, ctm: Matrix) -> PdfResult<()> {
        let is_known = |painted: &Painted| match &painted.mask {
            Some((outer, _)) => painted.pictures.contains_key(outer),
            None => painted.pictures.contains_key(&group.0),
        };
        if self.painted.as_ref().is_none_or(is_known) || self.targets.is_empty() {
            return Ok(());
        }
        let scopes = self.scopes.clone();
        let contents = self.in_scope(group, &scopes).contents.clone();
        if !contents.is_ok_and(|contents| contents.picture) {
            return Ok(());
        }
        let outer = self.painted.as_ref().and_then(|p| p.mask.clone());
        if let Some(painted) = self.painted.as_mut().filter(|_| outer.is_some()) {
            charge(Limit::Steps, GROUP_STEPS + self.targets.len())?;
            let Matrix { a, b, c, d, e, f } = ctm;
            let place = [a, b, c, d, e, f].map(f64::to_bits);
            let addresses = scopes.iter().map(|scope| std::ptr::from_ref(*scope));
            let meeting: Meeting = (group.0, place, addresses.collect(), self.drawing.clone());
            let memory = size_of::<Meeting>() + 8 * (meeting.2.len() + meeting.3.len());
            charge(Limit::Memory, memory)?;
            if !painted.met.insert(meeting) {
                return Ok(());
            }
        }
        if let Some(painted) = &mut self.painted {
            let mask = || (group.0, name.to_string());
            painted.mask = Some(outer.clone().unwrap_or_else(mask));
        }
        let mut state = State::new(group_matrix(self.file, group.1)?.multiply(ctm));
        state.in_reach = self.is_in_reach(group.1, state.ctm);
        let result = self.enter(group, state);
        if let Some(painted) = &mut self.painted {
            painted.mask = outer;
        }
        result
    }
}

const UNIT_SQUARE: Rect = Rect {
    x: 0.0,
    y: 0.0,
    width: 1.0,
    height: 1.0,
};

/// Whether a path is a drawing, see [`Contents::picture`].
#[derive(Default)]
struct Shape {
    lines: usize,
    is_drawing: bool,
}

impl Shape {
    fn add(&mut self, operator: &str) {
        match operator {
            "m" | "re" => self.lines = 0,
            "l" => {
                self.lines += 1;
                self.is_drawing |= self.lines > 1;
            }
            "c" | "v" | "y" => self.is_drawing = true,
            _ => {}
        }
    }
}

/// The box of `path` grown by the points a path operator adds.
fn with_points(
    path: Option<Rect>,
    operator: &str,
    operands: &[PdfValue],
    to_page: Matrix,
) -> Option<Rect> {
    let numbers: Vec<f64> = operands.iter().filter_map(PdfValue::as_number).collect();
    let corners = match (operator, numbers.as_slice()) {
        ("re", [x, y, width, height]) => {
            let (right, top) = (x + width, y + height);
            vec![(*x, *y), (right, *y), (right, top), (*x, top)]
        }
        _ => numbers
            .chunks_exact(2)
            .map(|pair| (pair[0], pair[1]))
            .collect(),
    };
    corners.into_iter().fold(path, |path, (x, y)| {
        let at = to_page.transform_point(Point::new(x, y));
        let spot = Rect {
            x: at.x,
            y: at.y,
            width: 0.0,
            height: 0.0,
        };
        Some(path.map_or(spot, |path| path.union(&spot)))
    })
}

/// `area` with half the line width around it, in page space. A matrix that
/// scales unevenly counts with its larger scale.
fn stroked(area: Rect, state: &State<'_>, page_transform: Matrix) -> Rect {
    let Matrix { a, b, c, d, .. } = state.ctm.multiply(page_transform);
    let (squares, area_scale) = (a * a + b * b + c * c + d * d, a * d - b * c);
    let spread = (squares * squares - 4.0 * area_scale * area_scale).max(0.0);
    let scale = ((squares + spread.sqrt()) / 2.0).sqrt();
    let half = state.line_width.abs() * scale / 2.0;
    Rect {
        x: area.x - half,
        y: area.y - half,
        width: area.width + 2.0 * half,
        height: area.height + 2.0 * half,
    }
}

/// The `/Resources` of a Form, a cell or a group. Null and a reference to
/// nothing are the same as none (7.3.7, 7.3.10).
fn own_resources<'a>(
    file: &'a PdfFile,
    stream: &'a PdfStream,
) -> PdfResult<Option<&'a PdfDictionary>> {
    let Some(own) = stream.dict.get("Resources") else {
        return Ok(None);
    };
    match file.resolve(own) {
        Ok(PdfValue::Null) | Err(PdfError::MissingObject(_)) => Ok(None),
        _ => file.resolve_dict(own).map(Some),
    }
}

/// The `/Matrix` of a Form or a group.
fn group_matrix(file: &PdfFile, stream: &PdfStream) -> PdfResult<Matrix> {
    match numbers(file, stream, "Matrix") {
        Some(values) => matrix_from_operands(&values),
        None => Ok(Matrix::identity()),
    }
}

/// The `/BBox` of a Form, or `None` when it cannot be read.
fn box_corners(file: &PdfFile, stream: &PdfStream) -> Option<Rect> {
    let corners = numbers(file, stream, "BBox")?;
    let corners: Vec<f64> = corners.iter().filter_map(PdfValue::as_number).collect();
    let [x, y, right, top] = corners[..] else {
        return None;
    };
    Some(Rect {
        x,
        y,
        width: right - x,
        height: top - y,
    })
}

fn numbers(file: &PdfFile, stream: &PdfStream, key: &str) -> Option<Vec<PdfValue>> {
    let values = file.resolve(stream.dict.get(key)?).ok()?.as_array()?;
    // A longer array is no box and no matrix, and could be any size.
    let values = values.iter().take(7);
    let values = values.map(|value| file.resolve(value).ok()?.as_number().map(PdfValue::Number));
    values.collect()
}

/// The glyphs of the mask `group`, nested Forms included, in its own space.
fn glyphs_of(
    file: &PdfFile,
    (group_ref, group): StreamAt<'_>,
    callers: &[&PdfDictionary],
) -> PdfResult<Vec<Quad>> {
    let own = own_resources(file, group)?;
    // Extraction starts from one dictionary.
    let mut resources = PdfDictionary::new();
    for (category, value) in callers.iter().copied().chain(own).flatten() {
        let entries = file.resolve_dict(value);
        let memory = entries.as_ref();
        let memory = memory.map_or_else(|_| memory_of(value), |entries| dictionary_memory(entries));
        charge(Limit::Steps, memory / 32)?;
        charge(Limit::Memory, memory)?;
        let known = resources.get_mut(category);
        match (known, entries) {
            (Some(PdfValue::Dictionary(known)), Ok(entries)) => known.extend(entries.clone()),
            (_, Ok(entries)) => {
                resources.insert(category.clone(), PdfValue::Dictionary(entries.clone()));
            }
            (_, Err(_)) => {
                resources.insert(category.clone(), value.clone());
            }
        }
    }
    let glyphs = glyphs_of_stream(file, group_ref, resources)?;
    Ok(glyphs.into_iter().map(|glyph| glyph.selection).collect())
}

/// What a content stream that is not a page shows, where its own space puts
/// it.
pub(crate) fn glyphs_of_stream(
    file: &PdfFile,
    stream_ref: ObjectRef,
    resources: impl Into<SharedDictionary>,
) -> PdfResult<Vec<Glyph>> {
    glyphs_of_content(file, vec![stream_ref], resources)
}

/// The same for content in several parts.
pub(crate) fn glyphs_of_content(
    file: &PdfFile,
    content_refs: Vec<ObjectRef>,
    resources: impl Into<SharedDictionary>,
) -> PdfResult<Vec<Glyph>> {
    let area = Rect {
        x: 0.0,
        y: 0.0,
        width: 1.0,
        height: 1.0,
    };
    let page = PageInfo {
        page_ref: content_refs
            .first()
            .copied()
            .unwrap_or(ObjectRef::new(0, 0)),
        resources: resources.into(),
        page_box: PageBox {
            media_box: area,
            crop_box: area,
            rotate: 0,
            user_unit: 1.0,
        },
        content_refs,
        annotation_refs: Vec::new(),
    };
    Ok(analyze_page_text(file, 0, &page)?.glyphs)
}

fn refusal(what: &str, name: &str, error: &PdfError) -> PdfError {
    PdfError::Unsupported(format!(
        "{what} /{name} cannot be checked for text under a redaction target: {error}"
    ))
}

type StreamAt<'a> = (ObjectRef, &'a PdfStream);

/// The resource `name`, innermost scope first. A null, or a reference to
/// nothing, gives way to a definition further out, and is returned when there
/// is none: it is a definition, of nothing.
fn entry<'a>(
    file: &'a PdfFile,
    scopes: &[&'a PdfDictionary],
    category: &str,
    name: &str,
) -> PdfResult<Option<&'a PdfValue>> {
    let mut empty = None;
    for scope in scopes.iter().rev() {
        let Some(entries) = scope.get(category) else {
            continue;
        };
        let entries = match file.resolve(entries) {
            Ok(PdfValue::Null) | Err(PdfError::MissingObject(_)) => continue,
            _ => file.resolve_dict(entries)?,
        };
        match entries.get(name) {
            None => {}
            Some(PdfValue::Null) => empty = Some(&PdfValue::Null),
            Some(PdfValue::Reference(object_ref)) if !file.objects.contains_key(object_ref) => {
                empty = Some(&PdfValue::Null);
            }
            found => return Ok(found),
        }
    }
    Ok(empty)
}

fn stream_at<'a>(file: &'a PdfFile, value: &PdfValue) -> Option<StreamAt<'a>> {
    match value {
        PdfValue::Reference(object_ref) => match file.objects.get(object_ref) {
            Some(PdfObject::Stream(stream)) => Some((*object_ref, stream)),
            _ => None,
        },
        _ => None,
    }
}

/// The group of the soft mask the graphics state `value` sets, if any.
fn soft_mask_group<'a>(file: &'a PdfFile, value: &'a PdfValue) -> Option<StreamAt<'a>> {
    let mask = file.resolve_dict(value).ok()?.get("SMask")?;
    stream_at(file, file.resolve_dict(mask).ok()?.get("G")?)
}

/// It ends at the first text: that is refused whatever else there is.
fn look_into<'a>(
    file: &'a PdfFile,
    (stream_ref, stream): StreamAt<'a>,
    callers: &[&'a PdfDictionary],
    seen: &mut BTreeSet<ObjectRef>,
    depth: usize,
) -> PdfResult<Contents> {
    let mut found = Contents::default();
    if !seen.insert(stream_ref) {
        return Ok(found);
    }
    if depth > MAX_DEPTH {
        return Err(PdfError::Unsupported(format!(
            "content nested more than {MAX_DEPTH} deep"
        )));
    }
    let mut scopes = callers.to_vec();
    scopes.extend(own_resources(file, stream)?);
    let mut shape = Shape::default();
    for operation in parse_content_stream(&decode_stream(stream)?)?.operations {
        let resource = |category| match operation.operands.last() {
            Some(PdfValue::Name(name)) => entry(file, &scopes, category, name),
            _ => Ok(None),
        };
        shape.add(&operation.operator);
        let inner = match operation.operator.as_str() {
            "Tj" | "TJ" | "'" | "\"" if operation.operands.iter().any(holds_codes) => {
                found.text = true;
                return Ok(found);
            }
            "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" => {
                found.picture |= std::mem::take(&mut shape).is_drawing;
                None
            }
            "n" => {
                shape = Shape::default();
                None
            }
            "BI" => {
                found.picture = true;
                None
            }
            "Do" => {
                let drawn = resource("XObject")?.and_then(|value| stream_at(file, value));
                let form = drawn.filter(|(_, stream)| is_form(file, stream));
                found.picture |= drawn.is_some() && form.is_none();
                form
            }
            "scn" | "SCN" => resource("Pattern")?.and_then(|value| stream_at(file, value)),
            "gs" => resource("ExtGState")?.and_then(|value| soft_mask_group(file, value)),
            _ => None,
        };
        if let Some(inner) = inner {
            let inner = look_into(file, inner, &scopes, seen, depth + 1)?;
            found.picture |= inner.picture;
            if inner.text {
                found.text = true;
                return Ok(found);
            }
        }
    }
    Ok(found)
}

fn holds_codes(operand: &PdfValue) -> bool {
    match operand {
        PdfValue::String(string) => !string.0.is_empty(),
        PdfValue::Array(items) => items.iter().any(holds_codes),
        _ => false,
    }
}
