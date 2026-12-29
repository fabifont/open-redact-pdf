//! The state walker of the check: where a page shows each code, and what
//! else it paints.
//!
//! It shares the tokenizer and the code tables of the fonts with the steps
//! it checks, and nothing that keeps state. Extraction, the vector step and
//! the image step each have a walker of their own, and a fault in one of
//! them must not be a fault here.

use std::collections::BTreeSet;
use std::rc::Rc;

use crate::ocg::{Layers, Stripped};
use pdf_content::{Operation, parse_content_stream, parse_page_contents};
use pdf_graphics::{Matrix, Point, Quad, Rect};
use pdf_objects::limits::{Limit, charge, for_page};
use pdf_objects::{
    ObjectRef, PageInfo, PdfDictionary, PdfError, PdfFile, PdfObject, PdfResult, PdfValue,
    decode_stream,
};
use pdf_text::{CodeTable, ShownCode, form_matrix};

/// As deep as extraction follows Forms.
const MAX_DEPTH: usize = 16;

/// Something a page does, in the order it does it.
pub(super) enum Event<'e> {
    Text(Text<'e>),
    Path(Path<'e>),
    Image(Image<'e>),
    /// The property list of a mark or point, with the Form it is in. A layer is
    /// none. One that has a name comes once for each Form that uses it.
    List(&'e PdfDictionary, Option<ObjectRef>),
    /// A Form that is about to be drawn.
    Form(ObjectRef),
}

pub(super) struct Text<'e> {
    /// The `Do` operations that lead to the stream, outermost first.
    pub(super) path: &'e [usize],
    /// The how manieth Form is being drawn, 0 for the page itself.
    pub(super) placement: u32,
    pub(super) operation: usize,
    /// The element of a `TJ` array.
    pub(super) element: Option<usize>,
    pub(super) code: &'e ShownCode,
    pub(super) bytes: &'e [u8],
    /// `Tr`.
    pub(super) mode: i64,
    /// From em, with the origin of the glyph at 0, to the page.
    pub(super) frame: Matrix,
    /// The same for viewers in which `Q` does not take the pen back inside
    /// a text object, when that is another place.
    pub(super) other_frame: Option<Matrix>,
}

pub(super) struct Path<'e> {
    pub(super) subpaths: &'e [Subpath],
    pub(super) operator: &'e str,
    /// `W` or `W*` waits for this paint.
    pub(super) clips: bool,
    pub(super) pen: Pen,
    pub(super) to_page: Matrix,
    pub(super) look: Look,
    pub(super) scene: Scene<'e>,
    /// Of a layer that the document hides.
    pub(super) hidden: bool,
}

pub(super) struct Image<'e> {
    /// `None` for an inline image.
    pub(super) object: Option<ObjectRef>,
    pub(super) to_page: Matrix,
    pub(super) scene: Scene<'e>,
    pub(super) hidden: bool,
}

/// The layers a document hid before they were taken out, for the walk through
/// the original.
#[derive(Clone, Copy)]
pub(super) struct HiddenLayers<'h> {
    pub(super) layers: &'h Layers,
    /// Where the operations that are left were in the original. Nothing is
    /// known from it about what had to go.
    pub(super) stripped: &'h Stripped,
    pub(super) page: ObjectRef,
}

/// Where in the page a paint is.
#[derive(Clone, Copy)]
pub(super) struct Scene<'e> {
    pub(super) in_form: bool,
    /// The boxes of the Forms around it, on the page.
    pub(super) boxes: &'e [Quad],
    /// Marked content of the page is open.
    pub(super) in_mark: bool,
}

impl<'e> Scene<'e> {
    fn of(drawing: &[ObjectRef], boxes: &'e [Quad], marks: &[bool]) -> Self {
        Self {
            in_form: !drawing.is_empty(),
            boxes,
            in_mark: !marks.is_empty(),
        }
    }
}

pub(super) struct Subpath {
    pub(super) start: Point,
    /// Curves with their control points. In a line these are its ends.
    pub(super) segments: Vec<[Point; 4]>,
    pub(super) closed: bool,
}

#[derive(Clone, Copy)]
pub(super) struct Pen {
    pub(super) width: f64,
    pub(super) cap: f64,
    pub(super) join: f64,
}

/// What decides how a fill looks.
#[derive(Clone, Copy)]
pub(super) struct Look {
    /// `None` for anything but a colour set by `rg`.
    pub(super) fill: Option<[f64; 3]>,
    /// Something was clipped, or a graphics state dictionary applied.
    pub(super) altered: bool,
}

/// The pen of a text object, twice for the two ways `Q` works there.
#[derive(Clone, Copy)]
struct Place {
    matrix: Matrix,
    /// Start of the line, before `matrix`.
    line: Point,
    /// Where the next glyph goes, after `matrix`.
    pen: Point,
}

impl Place {
    fn at(matrix: Matrix) -> Self {
        Self {
            matrix,
            line: Point::new(0.0, 0.0),
            pen: Point::new(matrix.e, matrix.f),
        }
    }

    fn next_line(&mut self, x: f64, y: f64) {
        self.line = Point::new(self.line.x + x, self.line.y + y);
        self.pen = self.matrix.transform_point(self.line);
    }

    fn advance(&mut self, x: f64) {
        self.pen.x += x * self.matrix.a;
        self.pen.y += x * self.matrix.b;
    }

    fn text_matrix(&self) -> Matrix {
        Matrix {
            e: self.pen.x,
            f: self.pen.y,
            ..self.matrix
        }
    }

    fn is_near(&self, other: &Self) -> bool {
        let near = |a: f64, b: f64| (a - b).abs() <= 1e-6 * b.abs().max(1.0);
        near(self.pen.x, other.pen.x) && near(self.pen.y, other.pen.y)
    }
}

type Font = Rc<PdfResult<CodeTable>>;

#[derive(Clone)]
struct State {
    ctm: Matrix,
    place: Place,
    other_place: Place,
    font: Option<Font>,
    size: f64,
    character_spacing: f64,
    word_spacing: f64,
    scaling: f64,
    leading: f64,
    rise: f64,
    mode: i64,
    pen: Pen,
    look: Look,
}

/// What to call for each event. For text it says whether the code moves the
/// pen, which one that strip mode took out does not.
type Visit<'v> = &'v mut dyn FnMut(Event<'_>) -> PdfResult<bool>;

/// A page of a document as the file has it, whatever the engine remembers.
pub(super) struct PageView<'a> {
    file: &'a PdfFile,
    page: PageInfo,
    resources: &'a PdfDictionary,
}

impl<'a> PageView<'a> {
    pub(super) fn new(file: &'a PdfFile, page: &PageInfo) -> PdfResult<Self> {
        let mut page = page.clone();
        page.content_refs = match file.get_dictionary(page.page_ref)?.get("Contents") {
            Some(PdfValue::Reference(content)) => match file.get_object(*content)? {
                PdfObject::Value(PdfValue::Array(parts)) => references(parts),
                _ => vec![*content],
            },
            Some(PdfValue::Array(parts)) => references(parts),
            _ => Vec::new(),
        };
        let mut node = page.page_ref;
        let mut resources = None;
        for _ in 0..64 {
            let entries = file.get_dictionary(node)?;
            resources = entries.get("Resources");
            match entries.get("Parent") {
                Some(PdfValue::Reference(parent)) if resources.is_none() => node = *parent,
                _ => break,
            }
        }
        let missing = || PdfError::Corrupt("page is missing Resources".to_string());
        Ok(Self {
            file,
            resources: file.resolve_dict(resources.ok_or_else(missing)?)?,
            page,
        })
    }

    pub(super) fn resources(&self) -> &'a PdfDictionary {
        self.resources
    }

    /// Calls `visit` for everything the page draws.
    ///
    /// What belongs to one of the `hidden` layers counts as not shown: its
    /// text only moves the pen, and its paint says that it is hidden. The
    /// operations beside it have the numbers they got when the layers were
    /// taken out.
    ///
    /// Returns whether every `Q`, in the page and its Forms, has a `q`.
    pub(super) fn walk(
        &self,
        hidden: Option<HiddenLayers<'_>>,
        wants_paint: bool,
        visit: Visit<'_>,
    ) -> PdfResult<bool> {
        for_page(|| self.walk_page(hidden, wants_paint, visit))
    }

    fn walk_page(
        &self,
        hidden: Option<HiddenLayers<'_>>,
        wants_paint: bool,
        visit: Visit<'_>,
    ) -> PdfResult<bool> {
        let operations = parse_page_contents(self.file, &self.page)?.operations;
        let identity = Matrix::identity();
        let state = State {
            ctm: identity,
            place: Place::at(identity),
            other_place: Place::at(identity),
            font: None,
            size: 12.0,
            character_spacing: 0.0,
            word_spacing: 0.0,
            scaling: 1.0,
            leading: 0.0,
            rise: 0.0,
            mode: 0,
            pen: Pen {
                width: 1.0,
                cap: 0.0,
                join: 0.0,
            },
            look: Look {
                fill: None,
                altered: false,
            },
        };
        let mut walker = Walker {
            file: self.file,
            to_page: self.page.page_box.normalized_transform(),
            scopes: vec![self.resources],
            fonts: Vec::new(),
            lists: BTreeSet::new(),
            path: Vec::new(),
            placements: 0,
            drawing: Vec::new(),
            boxes: Vec::new(),
            is_balanced: true,
            hidden,
            concealed: false,
            wants_paint,
            visit,
        };
        walker.run(operations, state, 0)?;
        Ok(walker.is_balanced)
    }
}

fn references(values: &[PdfValue]) -> Vec<ObjectRef> {
    let mut found = Vec::new();
    for value in values {
        if let PdfValue::Reference(object_ref) = value {
            found.push(*object_ref);
        }
    }
    found
}

struct Walker<'a, 'v> {
    file: &'a PdfFile,
    to_page: Matrix,
    /// The innermost resources last.
    scopes: Vec<&'a PdfDictionary>,
    /// By where the dictionary is in the file, in that order.
    fonts: Vec<(*const PdfDictionary, Font)>,
    /// The named property lists met, by the same, and the Forms they are in.
    lists: BTreeSet<(*const PdfDictionary, Option<ObjectRef>)>,
    path: Vec<usize>,
    placements: u32,
    drawing: Vec<ObjectRef>,
    boxes: Vec<Quad>,
    is_balanced: bool,
    hidden: Option<HiddenLayers<'v>>,
    /// A hidden Form is being drawn.
    concealed: bool,
    wants_paint: bool,
    visit: Visit<'v>,
}

impl<'a> Walker<'a, '_> {
    /// The entry of a resource, from the innermost scope that has one with
    /// something behind it.
    fn resource(&self, category: &str, name: &str) -> Option<&'a PdfValue> {
        let file = self.file;
        self.scopes.iter().rev().find_map(|scope| {
            let value = file.resolve_dict(scope.get(category)?).ok()?.get(name)?;
            let is_there = match value {
                PdfValue::Null => false,
                PdfValue::Reference(target) => !matches!(
                    file.objects.get(target),
                    None | Some(PdfObject::Value(PdfValue::Null))
                ),
                _ => true,
            };
            is_there.then_some(value)
        })
    }

    /// The number an operation of the stream being drawn has in the content
    /// without its hidden layers.
    fn number(&self, index: usize) -> usize {
        let stripped = self.hidden.and_then(|hidden| {
            let stream = self.drawing.last().unwrap_or(&hidden.page);
            hidden.stripped.origins.get(stream)
        });
        let Some(origins) = stripped else {
            return index;
        };
        let at = u32::try_from(index).ok();
        let at = at.and_then(|index| origins.binary_search(&index).ok());
        at.unwrap_or(usize::MAX)
    }

    fn is_hidden(&self, layer: Option<&PdfValue>) -> bool {
        self.hidden
            .zip(layer)
            .is_some_and(|(hidden, layer)| hidden.layers.hide(self.file, layer))
    }

    fn font(&mut self, value: Option<&'a PdfValue>) -> Option<Font> {
        let file = self.file;
        let dict = file.resolve_dict(value?).ok()?;
        let key = std::ptr::from_ref(dict);
        let at = match self.fonts.binary_search_by_key(&key, |(key, _)| *key) {
            Ok(at) => at,
            Err(at) => {
                let font = Rc::new(CodeTable::load(file, dict));
                self.fonts.insert(at, (key, font));
                at
            }
        };
        Some(self.fonts[at].1.clone())
    }

    /// Consumes the operations, because a page can be so large that they are
    /// not to be kept longer than needed.
    fn run(
        &mut self,
        operations: Vec<Operation>,
        mut state: State,
        placement: u32,
    ) -> PdfResult<()> {
        let mut saved: Vec<State> = Vec::new();
        let mut subpaths: Vec<Subpath> = Vec::new();
        let mut clips = false;
        // Whether each open mark belongs to a hidden layer.
        let mut marks: Vec<bool> = Vec::new();
        // How many of them do.
        let mut hidden_marks = 0usize;
        for (index, operation) in operations.into_iter().enumerate() {
            let operands = operation.operands.as_slice();
            let number = |at: usize| number(operands, at);
            let name = |at: usize| operands.get(at).and_then(PdfValue::as_name);
            let was_hidden = self.concealed || hidden_marks > 0;
            match operation.operator.as_str() {
                "q" => saved.push(state.clone()),
                "Q" => match saved.pop() {
                    Some(before) => {
                        let Place { line, pen, .. } = state.other_place;
                        state = before;
                        state.other_place = Place {
                            line,
                            pen,
                            ..state.other_place
                        };
                    }
                    None => self.is_balanced = false,
                },
                "cm" => state.ctm = matrix(operands)?.multiply(state.ctm),
                "w" => state.pen.width = number(0)?,
                "J" => state.pen.cap = number(0)?,
                "j" => state.pen.join = number(0)?,
                "gs" => {
                    state.look.altered = true;
                    let entries = name(0).and_then(|name| self.resource("ExtGState", name));
                    let entries = entries.and_then(|value| self.file.resolve_dict(value).ok());
                    if let Some(entries) = entries {
                        self.graphics_state(entries, &mut state);
                    }
                }
                "rg" => state.look.fill = Some([number(0)?, number(1)?, number(2)?]),
                "g" | "k" | "cs" | "sc" | "scn" => state.look.fill = None,

                "BT" => {
                    state.place = Place::at(Matrix::identity());
                    state.other_place = state.place;
                }
                "Tm" => {
                    state.place = Place::at(matrix(operands)?);
                    state.other_place = state.place;
                }
                "Tf" => {
                    let named = name(0).and_then(|name| self.resource("Font", name));
                    state.font = self.font(named);
                    state.size = number(1)?;
                }
                "Tc" => state.character_spacing = number(0)?,
                "Tw" => state.word_spacing = number(0)?,
                "Tz" => state.scaling = number(0)? / 100.0,
                "TL" => state.leading = number(0)?,
                "Ts" => state.rise = number(0)?,
                "Tr" => state.mode = operands.first().and_then(PdfValue::as_integer).unwrap_or(0),
                "Td" => state.next_line(number(0)?, number(1)?),
                "TD" => {
                    state.leading = -number(1)?;
                    state.next_line(number(0)?, number(1)?);
                }
                "T*" => state.next_line(0.0, -state.leading),
                // Its text object ends with it.
                "Tj" | "TJ" | "'" | "\"" if self.concealed => {}
                operator @ ("Tj" | "TJ" | "'" | "\"") => {
                    if operator == "\"" {
                        state.word_spacing = number(0)?;
                        state.character_spacing = number(1)?;
                    }
                    if matches!(operator, "'" | "\"") {
                        state.next_line(0.0, -state.leading);
                    }
                    let at = if was_hidden {
                        None
                    } else {
                        Some((placement, self.number(index)))
                    };
                    self.show(operands.last(), at, &mut state)?;
                }

                "m" | "l" | "c" | "v" | "y" | "re" | "h" if self.wants_paint => {
                    build(&mut subpaths, &operation)?;
                }
                "W" | "W*" => clips = true,
                "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" | "n" => {
                    if self.wants_paint {
                        (self.visit)(Event::Path(Path {
                            subpaths: &subpaths,
                            operator: &operation.operator,
                            clips,
                            pen: state.pen,
                            to_page: state.ctm.multiply(self.to_page),
                            look: state.look,
                            scene: Scene::of(&self.drawing, &self.boxes, &marks),
                            hidden: was_hidden,
                        }))?;
                    }
                    state.look.altered |= clips;
                    clips = false;
                    subpaths.clear();
                }
                "BI" if self.wants_paint => {
                    (self.visit)(Event::Image(Image {
                        object: None,
                        to_page: state.ctm.multiply(self.to_page),
                        scene: Scene::of(&self.drawing, &self.boxes, &marks),
                        hidden: was_hidden,
                    }))?;
                }
                // Hidden Forms and images matter for their paint only.
                "Do" if !was_hidden || self.wants_paint => {
                    let drawn = name(0).and_then(|name| self.resource("XObject", name));
                    if let Some(PdfValue::Reference(drawn)) = drawn {
                        let concealed = std::mem::replace(&mut self.concealed, was_hidden);
                        self.draw(*drawn, index, &state, &marks)?;
                        self.concealed = concealed;
                    }
                }

                "BMC" => marks.push(false),
                "BDC" | "DP" => {
                    let list = operands.get(1);
                    let named = name(1).and_then(|name| self.resource("Properties", name));
                    if operation.operator == "BDC" {
                        let hides = name(0) == Some("OC") && self.is_hidden(named);
                        marks.push(hides);
                        hidden_marks += usize::from(hides);
                    }
                    let list = named.or(list).map(|list| self.file.resolve(list));
                    let is_layer = named.is_some() && name(0) == Some("OC");
                    if let Some(Ok(PdfValue::Dictionary(list))) = list
                        && !is_layer
                    {
                        let form = self.drawing.last().copied();
                        // Any number of marks can name one list.
                        let address = std::ptr::from_ref(list);
                        if named.is_none() || self.lists.insert((address, form)) {
                            (self.visit)(Event::List(list, form))?;
                        }
                    }
                }
                "EMC" => hidden_marks -= usize::from(marks.pop() == Some(true)),
                _ => {}
            }
        }
        Ok(())
    }

    fn graphics_state(&mut self, entries: &'a PdfDictionary, state: &mut State) {
        let file = self.file;
        let entry = |key: &str| file.resolve(entries.get(key)?).ok();
        let number = |key: &str| entry(key).and_then(PdfValue::as_number);
        state.pen.width = number("LW").unwrap_or(state.pen.width);
        state.pen.cap = number("LC").unwrap_or(state.pen.cap);
        state.pen.join = number("LJ").unwrap_or(state.pen.join);
        if let Some([font, size]) = entry("Font").and_then(PdfValue::as_array) {
            state.font = self.font(Some(font));
            let size = file.resolve(size).ok().and_then(PdfValue::as_number);
            state.size = size.unwrap_or(0.0);
        }
    }

    /// Shows a string or the array of a `TJ`. `at` is the placement and the
    /// operation, or `None` for hidden text, which only moves the pen.
    fn show(
        &mut self,
        shown: Option<&PdfValue>,
        at: Option<(u32, usize)>,
        state: &mut State,
    ) -> PdfResult<()> {
        let alone;
        let (elements, in_array) = match shown {
            Some(PdfValue::Array(elements)) => (elements.as_slice(), true),
            Some(value) => {
                alone = [value.clone()];
                (&alone[..], false)
            }
            None => (&[][..], false),
        };
        for (element, value) in elements.iter().enumerate() {
            let string = match value {
                PdfValue::String(string) if string.0.is_empty() => continue,
                PdfValue::String(string) => &string.0,
                other => {
                    let adjustment = other.as_number().ok_or_else(|| {
                        PdfError::Corrupt("text is shown that is no string".to_string())
                    })?;
                    state.advance(-adjustment / 1000.0 * state.size * state.scaling);
                    continue;
                }
            };
            let font = state.font.clone();
            let codes = match font.as_deref() {
                Some(Ok(table)) => table.read(string)?,
                Some(Err(error)) => return Err(error.clone()),
                None => {
                    return Err(PdfError::Unsupported("text is shown without a font".into()));
                }
            };
            for code in &codes {
                let mut moves = true;
                if let Some((placement, operation)) = at {
                    let to_page = |place: &Place| {
                        Matrix {
                            a: state.size * state.scaling,
                            b: 0.0,
                            c: 0.0,
                            d: state.size,
                            e: 0.0,
                            f: state.rise,
                        }
                        .multiply(place.text_matrix())
                        .multiply(state.ctm)
                        .multiply(self.to_page)
                    };
                    let is_elsewhere = !state.other_place.is_near(&state.place);
                    moves = (self.visit)(Event::Text(Text {
                        path: &self.path,
                        placement,
                        operation,
                        element: in_array.then_some(element),
                        code,
                        bytes: &string[code.byte_start..code.byte_end],
                        mode: state.mode,
                        frame: to_page(&state.place),
                        other_frame: is_elsewhere.then(|| to_page(&state.other_place)),
                    }))?;
                }
                if moves {
                    let mut advance =
                        code.width_units / 1000.0 * state.size + state.character_spacing;
                    if code.applies_word_spacing {
                        advance += state.word_spacing;
                    }
                    state.advance(advance * state.scaling);
                }
            }
        }
        Ok(())
    }

    /// `Do`: an image, or a Form with all it draws.
    fn draw(
        &mut self,
        object_ref: ObjectRef,
        index: usize,
        state: &State,
        marks: &[bool],
    ) -> PdfResult<()> {
        let file = self.file;
        let PdfObject::Stream(stream) = file.get_object(object_ref)? else {
            return Ok(());
        };
        self.concealed |= self.is_hidden(stream.dict.get("OC"));
        let entry = |key: &str| file.resolve(stream.dict.get(key)?).ok();
        if entry("Subtype").and_then(PdfValue::as_name) != Some("Form") {
            if self.wants_paint {
                (self.visit)(Event::Image(Image {
                    object: Some(object_ref),
                    to_page: state.ctm.multiply(self.to_page),
                    scene: Scene::of(&self.drawing, &self.boxes, marks),
                    hidden: self.concealed,
                }))?;
            }
            return Ok(());
        }
        // A Form that draws itself draws nothing the second time.
        if self.drawing.contains(&object_ref) {
            return Ok(());
        }
        if self.drawing.len() == MAX_DEPTH {
            return Err(PdfError::Unsupported("Forms are nested too deep".into()));
        }
        charge(Limit::FormDraws, 1)?;
        (self.visit)(Event::Form(object_ref))?;
        let mut state = state.clone();
        state.ctm = form_matrix(file, &stream.dict)?.multiply(state.ctm);
        let operations = parse_content_stream(&decode_stream(stream)?)?.operations;
        let own = entry("Resources").and_then(PdfValue::as_dictionary);
        let corners = entry("BBox").and_then(PdfValue::as_array);
        let corners = corners.map(|corners| corners.iter().map(|corner| file.resolve(corner)));
        let corners: Option<Vec<f64>> = corners.and_then(|corners| {
            let numbers = corners.map(|corner| corner.ok()?.as_number());
            numbers.collect()
        });
        let area = match corners.as_deref() {
            Some([x, y, right, top]) => Some(Rect {
                x: *x,
                y: *y,
                width: right - x,
                height: top - y,
            }),
            _ => None,
        };

        // A hidden one is not among those of the output.
        self.placements += u32::from(!self.concealed);
        let placement = self.placements;
        self.path.push(self.number(index));
        self.drawing.push(object_ref);
        self.scopes.extend(own);
        if let Some(area) = area {
            let to_page = state.ctm.multiply(self.to_page);
            self.boxes.push(area.to_quad().transform(to_page));
        }
        let outcome = self.run(operations, state, placement);
        if area.is_some() {
            self.boxes.pop();
        }
        if own.is_some() {
            self.scopes.pop();
        }
        self.drawing.pop();
        self.path.pop();
        outcome
    }
}

impl State {
    fn next_line(&mut self, x: f64, y: f64) {
        self.place.next_line(x, y);
        self.other_place.next_line(x, y);
    }

    fn advance(&mut self, x: f64) {
        self.place.advance(x);
        self.other_place.advance(x);
    }
}

#[inline(never)]
fn number(operands: &[PdfValue], at: usize) -> PdfResult<f64> {
    let value = operands.get(at).and_then(PdfValue::as_number);
    value.ok_or_else(|| PdfError::Corrupt("operand is not a number".to_string()))
}

fn matrix(operands: &[PdfValue]) -> PdfResult<Matrix> {
    let numbers: Vec<f64> = operands.iter().filter_map(PdfValue::as_number).collect();
    let [a, b, c, d, e, f] = numbers[..] else {
        return Err(PdfError::Corrupt("operands are no matrix".to_string()));
    };
    Ok(Matrix { a, b, c, d, e, f })
}

/// Takes one construction operator into the path.
fn build(subpaths: &mut Vec<Subpath>, operation: &Operation) -> PdfResult<()> {
    let numbers: Vec<f64> = operation
        .operands
        .iter()
        .filter_map(PdfValue::as_number)
        .collect();
    let line = |from: Point, to: Point| [from, from, to, to];
    let new = |start: Point| Subpath {
        start,
        segments: Vec::new(),
        closed: false,
    };
    if operation.operator == "h" {
        if let Some(last) = subpaths.last_mut() {
            last.closed = true;
        }
        return Ok(());
    }
    if operation.operator == "re" {
        let [.., x, y, width, height] = numbers[..] else {
            return Err(PdfError::Corrupt("operands are no rectangle".to_string()));
        };
        let corners = [
            Point::new(x, y),
            Point::new(x + width, y),
            Point::new(x + width, y + height),
            Point::new(x, y + height),
        ];
        let mut rectangle = new(corners[0]);
        rectangle.closed = true;
        for side in corners.windows(2) {
            rectangle.segments.push(line(side[0], side[1]));
        }
        subpaths.push(rectangle);
        return Ok(());
    }
    let count = match operation.operator.as_str() {
        "m" | "l" => 1,
        "c" => 3,
        _ => 2,
    };
    let from = numbers.len().checked_sub(2 * count);
    let numbers = from.map(|from| &numbers[from..]);
    let numbers = numbers.ok_or_else(|| PdfError::Corrupt("operands are no point".into()))?;
    let mut points = numbers.chunks(2).map(|pair| Point::new(pair[0], pair[1]));
    let first = points.next().unwrap_or(Point::new(0.0, 0.0));
    if operation.operator == "m" {
        subpaths.push(new(first));
        return Ok(());
    }
    let current = subpaths.last().map_or(first, |last| {
        let end = last.segments.last().filter(|_| !last.closed);
        end.map_or(last.start, |segment| segment[3])
    });
    if subpaths.last().is_none_or(|last| last.closed) {
        subpaths.push(new(current));
    }
    let second = points.next().unwrap_or(first);
    let segment = match operation.operator.as_str() {
        "l" => line(current, first),
        "v" => [current, current, first, second],
        "y" => [current, first, second, second],
        _ => [current, first, second, points.next().unwrap_or(second)],
    };
    if let Some(last) = subpaths.last_mut() {
        last.segments.push(segment);
    }
    Ok(())
}
