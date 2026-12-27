//! Text that reaches the page through a paint and not through a
//! text-showing operator of a stream the engine rewrites: in the cell of a
//! tiling pattern (ISO 32000-1 8.7.3) or in the group of a soft mask
//! (11.6.5.3). Such text cannot be edited here, so it is refused.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use crate::content::matrix_from_operands;
use pdf_content::{Operation, parse_content_stream};
use pdf_graphics::{Matrix, PageBox, Point, Quad, Rect, StateStack};
use pdf_objects::{
    ObjectRef, PageInfo, PdfDictionary, PdfError, PdfFile, PdfObject, PdfResult, PdfStream,
    PdfValue, decode_stream,
};
use pdf_targets::{NormalizedPageTarget, targets_select_glyph};
use pdf_text::{InvocationPath, analyze_page_text};

const MAX_DEPTH: usize = 16;

/// A paint whose appearance comes from a content stream of its own.
#[derive(Debug, Clone, Copy)]
#[allow(dead_code)] // For the vector step.
pub(crate) enum PaintSource<'a> {
    /// A tiling pattern, by its name in `/Resources /Pattern`.
    TilingPattern(&'a str),
    /// The soft mask of a graphics state, by its name in
    /// `/Resources /ExtGState`.
    SoftMask(&'a str),
}

/// Whether the content stream behind `source` shows text, following nested
/// Forms, patterns and soft masks. `Ok(true)` and any error both mean the
/// caller must refuse; only `Ok(false)` allows it to cut or drop the paint.
///
/// A shading pattern, a graphics state without a soft mask and a reference
/// to nothing show no text. A name that `resources` does not define is an
/// error, because some renderers find it in the resources of a caller.
/// [`refuse_text_behind_paint`] knows the callers.
#[allow(dead_code)] // For the vector step.
pub(crate) fn paint_source_contains_text(
    file: &PdfFile,
    resources: &PdfDictionary,
    source: PaintSource<'_>,
) -> PdfResult<bool> {
    let scopes = [resources];
    let (what, category, name) = match source {
        PaintSource::TilingPattern(name) => ("tiling pattern", "Pattern", name),
        PaintSource::SoftMask(name) => ("soft mask of graphics state", "ExtGState", name),
    };
    let answer = (|| {
        let Some(value) = entry(file, &scopes, category, name)? else {
            return Err(PdfError::Unsupported("no such resource".to_string()));
        };
        let stream = match source {
            PaintSource::TilingPattern(_) => stream_at(file, value),
            PaintSource::SoftMask(_) => soft_mask_group(file, value),
        };
        match stream {
            Some(stream) => shows_text(file, stream, &scopes, &mut BTreeSet::new(), 0),
            None => Ok(false),
        }
    })();
    answer.map_err(|error| {
        PdfError::Unsupported(format!(
            "{what} /{name} intersects a redaction target and cannot be checked for text: {error}"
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
    };
    walk.run(operations, State::new(Matrix::identity()))
}

/// Whether a pattern cell or a soft mask can be reached from `resources` at
/// all. Most pages have none, and need no walk.
fn names_a_paint_stream(file: &PdfFile, resources: &PdfDictionary) -> bool {
    let mut seen = BTreeSet::new();
    let mut queue = vec![resources];
    while let Some(resources) = queue.pop() {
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
    shows_text: PdfResult<bool>,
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
}

impl<'a> PaintWalk<'a, '_> {
    fn run(&mut self, operations: &[Operation], mut state: State<'a>) -> PdfResult<()> {
        let mut saved = StateStack::new();
        let mut path: Option<Rect> = None;
        for (index, operation) in operations.iter().enumerate() {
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
                    if let Some(group) = soft_mask_group(self.file, value) {
                        self.mask(group, name, state.ctm)?;
                    }
                }
                "m" | "l" | "c" | "v" | "y" | "re" => {
                    let to_page = state.ctm.multiply(self.page_transform);
                    path = with_points(path, &operation.operator, operands, to_page);
                }
                operator @ ("f" | "F" | "f*" | "S" | "s" | "B" | "B*" | "b" | "b*" | "n") => {
                    let Some(area) = path.take() else { continue };
                    if !matches!(operator, "S" | "s" | "n") && self.meets(&state, area) {
                        self.refuse_tiles(state.fill.as_deref())?;
                    }
                    if !matches!(operator, "f" | "F" | "f*" | "n")
                        && self.meets(&state, stroked(area, &state, self.page_transform))
                    {
                        self.refuse_tiles(state.stroke.as_deref())?;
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

    fn refuse_tiles(&mut self, tiles: Option<&Tiles<'a>>) -> PdfResult<()> {
        let Some(tiles) = tiles else { return Ok(()) };
        match self.in_scope(tiles.cell, &tiles.scopes).shows_text.clone() {
            Ok(false) => Ok(()),
            Ok(true) => Err(PdfError::Unsupported(format!(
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
        let index = known.iter().position(same).unwrap_or(known.len());
        if index == known.len() {
            known.push(ReadInScope {
                scopes: scopes
                    .iter()
                    .map(|scope| std::ptr::from_ref(*scope))
                    .collect(),
                shows_text: shows_text(file, stream, scopes, &mut BTreeSet::new(), 0),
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
            let square = Rect {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
            };
            let quad = square
                .to_quad()
                .transform(state.ctm.multiply(self.page_transform));
            let is_stencil = stream
                .dict
                .get("ImageMask")
                .map(|value| self.file.resolve(value));
            if matches!(is_stencil, Some(Ok(PdfValue::Bool(true))))
                && state.in_reach
                && self.meets_quad(&quad)
            {
                self.refuse_tiles(state.fill.as_deref())?;
            }
            return Ok(());
        }
        let mut inner = state.clone();
        inner.ctm = group_matrix(self.file, stream)?.multiply(state.ctm);
        inner.in_reach = state.in_reach
            && box_corners(self.file, stream).is_none_or(|area| {
                let to_page = inner.ctm.multiply(self.page_transform);
                self.meets_quad(&area.to_quad().transform(to_page))
            });
        self.enter((stream_ref, stream), inner)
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
        if !read.shows_text.clone().map_err(refused)? {
            return Ok(());
        }
        let glyphs = match &read.glyphs {
            Some(known) => Rc::clone(known),
            None => {
                let found = Rc::new(glyphs_of(file, group, &scopes).map_err(refused)?);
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
    let values = values.iter().map(|value| file.resolve(value).ok().cloned());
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
        let known = resources.get_mut(category);
        match (known, file.resolve_dict(value)) {
            (Some(PdfValue::Dictionary(known)), Ok(entries)) => known.extend(entries.clone()),
            (_, Ok(entries)) => {
                resources.insert(category.clone(), PdfValue::Dictionary(entries.clone()));
            }
            (_, Err(_)) => {
                resources.insert(category.clone(), value.clone());
            }
        }
    }
    let area = Rect {
        x: 0.0,
        y: 0.0,
        width: 1.0,
        height: 1.0,
    };
    let page = PageInfo {
        page_ref: group_ref,
        resources: resources.into(),
        page_box: PageBox {
            media_box: area,
            crop_box: area,
            rotate: 0,
            user_unit: 1.0,
        },
        content_refs: vec![group_ref],
        annotation_refs: Vec::new(),
    };
    let glyphs = analyze_page_text(file, 0, &page)?.glyphs;
    Ok(glyphs.into_iter().map(|glyph| glyph.selection).collect())
}

fn is_form(file: &PdfFile, stream: &PdfStream) -> bool {
    let subtype = stream.dict.get("Subtype").map(|value| file.resolve(value));
    matches!(subtype, Some(Ok(PdfValue::Name(name))) if name == "Form")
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

fn shows_text<'a>(
    file: &'a PdfFile,
    (stream_ref, stream): StreamAt<'a>,
    callers: &[&'a PdfDictionary],
    seen: &mut BTreeSet<ObjectRef>,
    depth: usize,
) -> PdfResult<bool> {
    if !seen.insert(stream_ref) {
        return Ok(false);
    }
    if depth > MAX_DEPTH {
        return Err(PdfError::Unsupported(format!(
            "content nested more than {MAX_DEPTH} deep"
        )));
    }
    let mut scopes = callers.to_vec();
    scopes.extend(own_resources(file, stream)?);
    for operation in parse_content_stream(&decode_stream(stream)?)?.operations {
        let resource = |category| match operation.operands.last() {
            Some(PdfValue::Name(name)) => entry(file, &scopes, category, name),
            _ => Ok(None),
        };
        let inner = match operation.operator.as_str() {
            "Tj" | "TJ" | "'" | "\"" if operation.operands.iter().any(holds_codes) => {
                return Ok(true);
            }
            "Do" => resource("XObject")?
                .and_then(|value| stream_at(file, value))
                .filter(|(_, stream)| is_form(file, stream)),
            "scn" | "SCN" => resource("Pattern")?.and_then(|value| stream_at(file, value)),
            "gs" => resource("ExtGState")?.and_then(|value| soft_mask_group(file, value)),
            _ => None,
        };
        if let Some(inner) = inner {
            if shows_text(file, inner, &scopes, seen, depth + 1)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn holds_codes(operand: &PdfValue) -> bool {
    match operand {
        PdfValue::String(string) => !string.0.is_empty(),
        PdfValue::Array(items) => items.iter().any(holds_codes),
        _ => false,
    }
}
