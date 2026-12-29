//! The engine's check of its own output, run before an apply returns.
//!
//! Seven questions, each about a way in which a rewrite can go wrong that the
//! rewrite itself would not notice:
//!
//! 1. *ledger*: are the codes a page shows those it showed before, without
//!    exactly the removed ones? No geometry is involved. And are the paths and
//!    images beside the targets all there, where they were?
//! 2. *stillness*: is every code that stays where it was?
//! 3. *emptiness*: does a code, an edge of a path, an image or an annotation
//!    that stays reach into a target?
//! 4. *mark*: is the mark painted on every target, and last?
//! 5. *references*: does a reference lead nowhere that led somewhere? Can the
//!    pages be read again, with what they are drawn with?
//! 6. *residue*: does the document say removed text in another place, or
//!    does the file still hold what was replaced?
//!
//! 7. *layers*: is content that a hidden layer covered gone where the plan asks
//!    for it, and does nothing name such a layer any more?
//!
//! The page before and after goes through a state walker of its own
//! (`walk.rs`). What it cannot find is a wrong advance width: the font says
//! the same wrong thing on both sides.
//!
//! No message has any content in it. The type of
//! `PdfError::VerificationFailed` sees to that.

mod annotation;
mod drawing;
mod layers;
mod paint;
mod residue;
mod walk;

use std::cmp::Ordering;
use std::collections::BTreeSet;

use crate::needles::{Needles, Prose};
use crate::objects::catalog_ref;
use crate::ocg::{Layers, Stripped};
use crate::overlay_label::encode_overlay_label;
use crate::redact::{ApplyReport, group_targets};
use crate::removed::{PageRemovals, RemovedContent};
use crate::text_ops::GlyphRemovalMap;
use paint::{Drawn, Places, is_masked, is_reached, path_meets, smaller, targets_near};
use pdf_graphics::{Matrix, Point, Quad, Rect, set_of};
use pdf_objects::document::{page_refs, pages_below};
use pdf_objects::limits::{Limit, charge, for_step, page_scope};
use pdf_objects::{
    ObjectRef, PageInfo, PdfDictionary, PdfError, PdfFile, PdfObject, PdfResult, PdfValue,
};
use pdf_targets::{
    NormalizedPageTarget, NormalizedRedactionPlan, RedactionMode, targets_select_glyph,
};
use walk::{Event, HiddenLayers, PageView, Path, Text};

/// How far a code may move, in points.
const TOLERANCE: f64 = 0.05;

/// The least extent of the area in which a target finds a code, as in
/// extraction: text without a size draws nothing and can still be copied.
const LEAST_EXTENT: f64 = 0.1;

const LEDGER: &str = "ledger";
const STILLNESS: &str = "stillness";
const EMPTINESS: &str = "emptiness";
const MARK: &str = "mark";
const REFERENCES: &str = "references";
const RESIDUE: &str = "residue";
const LAYERS: &str = "layers";

/// A document, before the apply or after it.
#[derive(Clone, Copy)]
pub(crate) struct Document<'a> {
    pub(crate) file: &'a PdfFile,
    pub(crate) pages: &'a [PageInfo],
}

/// Called once, after the last page is rewritten and the displaced objects
/// are swept, so it sees the document exactly as it would be saved.
pub(crate) fn verify_output(
    before: Document<'_>,
    after: Document<'_>,
    plan: &NormalizedRedactionPlan,
    removed: &RemovedContent,
    stripped: &Stripped,
    report: &mut ApplyReport,
) -> PdfResult<()> {
    let layers = if plan.sanitize_hidden_ocgs {
        Layers::hidden_in(before.file)
    } else {
        Layers::default()
    };
    // First, because whatever draws a lost object draws nothing.
    check_objects(before.file, after)?;
    for_step(|| check_pages(before, after, plan))?;
    if layers.hide_something() {
        for_step(|| layers::are_forgotten(before, after, &layers))?;
    }
    let nothing = PageRemovals::default();
    let page_targets = group_targets(plan);
    let mut touched = Vec::new();
    let mut all_needles = Needles::default();
    for (index, (old, new)) in before.pages.iter().zip(after.pages).enumerate() {
        let targets = page_targets.get(&index).map_or(&[][..], Vec::as_slice);
        let has_layer = layers.are_reached_from_page(old);
        if targets.is_empty() && !has_layer {
            continue;
        }
        let check = PageCheck {
            page_index: index,
            plan,
            targets,
            removed: removed.get(&index).unwrap_or(&nothing),
            hidden: has_layer.then_some(HiddenLayers {
                layers: &layers,
                stripped,
                page: old.page_ref,
            }),
        };
        // What is known of the page before is held while it is read again.
        let _scope = page_scope();
        let view = PageView::new(before.file, old)?;
        let expected = match check.expected(&view) {
            // Nothing says that a page without a target can be read.
            Err(_) if targets.is_empty() => {
                report.warnings.push(format!(
                    "page {index}: this page names a hidden layer, and what is left of the page \
                     could not be checked, because its text cannot be read"
                ));
                continue;
            }
            expected => expected?,
        };
        charge(Limit::Memory, expected.memory())?;
        let words = expected.needles.by_word();
        let found = check.compare(after.file, new, &expected, &words)?;
        if found.says_a_word {
            report.warnings.push(residue::description_warning(index));
        }
        if found.a_form_says_it {
            report.warnings.push(format!(
                "page {index}: removed text is still said by the description or a property of \
                 marked content in a Form XObject that no target touches"
            ));
        }
        if plan.remove_intersecting_annotations {
            if let Some((reason, area)) = annotation::left_under(after.file, new, targets) {
                return Err(at(area, failure(Some(index), EMPTINESS, reason)));
            }
        } else {
            let needles = &expected.needles;
            let kept = annotation::kept_under(after.file, new, targets, needles);
            if let Some(area) = kept.says_removed_text {
                let reason = "removed text is still shown by an annotation on a target, which the \
                              plan keeps";
                return Err(at(area, failure(Some(index), RESIDUE, reason)));
            }
            if kept.count > 0 {
                report.warnings.push(format!(
                    "page {index}: {} annotation(s) that the plan keeps lie on a target and are \
                     shown above the mark",
                    kept.count
                ));
            }
        }
        all_needles.add(&expected.needles);
        touched.push(TouchedPage {
            index,
            page: new,
            needles: expected.needles,
            words,
            drawn: found.forms,
        });
        if !targets.is_empty() {
            check_originals(after.file, old, &check, &expected.images, report)?;
        }
    }
    let left = residue::on_pages(after.file, &touched, &mut report.warnings);
    if let Some((index, reason, area)) = left {
        return Err(at(area, failure(Some(index), RESIDUE, reason)));
    }
    if !all_needles.is_empty() && residue::has_xfa(after.file) {
        report.warnings.push(
            "the XFA description of the form stays in the file and was not searched for removed \
             text"
                .to_string(),
        );
    }
    let originals = removed.values().flat_map(|page| page.forms.iter());
    let originals = set_of(originals.map(|form| form.original_ref));
    for_step(|| {
        let warnings = &mut report.warnings;
        residue::beside_the_pages(after.file, &touched, &originals, &all_needles, warnings)
    })?;
    let names_more = residue::names_scripts_or_files(after.file);
    // The report has already said so about these.
    let is_known = |kind: &str| {
        let (said, what) = match kind {
            "titles of the outline" => ("removed text is still quoted", "outline titles"),
            "prefixes of page labels" => ("removed text is still quoted", "page labels"),
            // Nobody has said that of a script or a file.
            "names of destinations, scripts and files" if !names_more => {
                ("removed text is still quoted", "destination names")
            }
            "replacement text" => ("replacement text of removed content is still", ""),
            _ => return false,
        };
        let mut warnings = report.warnings.iter();
        warnings.any(|warning| warning.starts_with(said) && warning.contains(what))
    };
    let mut kinds = for_step(|| residue::anywhere(after.file, after.pages, &all_needles))?;
    kinds.retain(|kind| !is_known(kind));
    if !kinds.is_empty() {
        report.warnings.push(format!(
            "removed text is still said elsewhere in the document, in the {}",
            kinds.join(", the ")
        ));
    }
    Ok(())
}

fn failure(page_index: Option<usize>, check: &'static str, reason: &'static str) -> PdfError {
    PdfError::VerificationFailed {
        check,
        page_index,
        reason,
        area: None,
    }
}

/// The failure with the place of the annotation it is about.
fn at(place: Option<Rect>, mut failure: PdfError) -> PdfError {
    if let (PdfError::VerificationFailed { area, .. }, Some(place)) = (&mut failure, place) {
        *area = Some(rounded(place));
    }
    failure
}

fn rounded(place: Rect) -> [i32; 4] {
    [
        place.x.floor() as i32,
        place.y.floor() as i32,
        place.max_x().ceil() as i32,
        place.max_y().ceil() as i32,
    ]
}

/// A page that was changed, with the text it lost.
struct TouchedPage<'a> {
    index: usize,
    page: &'a PageInfo,
    needles: Needles,
    /// The same by single words.
    words: Needles,
    /// The Forms it draws.
    drawn: BTreeSet<ObjectRef>,
}

/// Nothing may lead nowhere that led somewhere before, and nothing may be in
/// the file that the document does not lead to: the writer writes every
/// object, and an original nobody refers to can still be read there.
fn check_objects(before: &PdfFile, after: Document<'_>) -> PdfResult<()> {
    let is_lost = |object_ref: &ObjectRef| {
        !after.file.objects.contains_key(object_ref) && before.objects.contains_key(object_ref)
    };
    fn each_reference(value: &PdfValue, found: &mut Vec<ObjectRef>) {
        match value {
            PdfValue::Reference(object_ref) => found.push(*object_ref),
            PdfValue::Array(items) => items.iter().for_each(|item| each_reference(item, found)),
            PdfValue::Dictionary(entries) => {
                entries
                    .values()
                    .for_each(|entry| each_reference(entry, found));
            }
            _ => {}
        }
    }
    let mut queue = Vec::new();
    for entry in after.file.trailer.values() {
        each_reference(entry, &mut queue);
    }
    let mut used = BTreeSet::new();
    while let Some(object_ref) = queue.pop() {
        if !used.insert(object_ref) {
            continue;
        }
        match after.file.objects.get(&object_ref) {
            Some(PdfObject::Value(value)) => each_reference(value, &mut queue),
            Some(PdfObject::Stream(stream)) => {
                for entry in stream.dict.values() {
                    each_reference(entry, &mut queue);
                }
            }
            None if is_lost(&object_ref) => {
                let reason = "the document still refers to an object that was taken out of it";
                return Err(failure(None, REFERENCES, reason));
            }
            None => {}
        }
    }
    for (index, page) in after.pages.iter().enumerate() {
        let mut parts = [page.page_ref].into_iter().chain(
            page.content_refs
                .iter()
                .chain(&page.annotation_refs)
                .copied(),
        );
        if parts.any(|part| is_lost(&part)) {
            let reason = "the page lost an object that it is made of";
            return Err(failure(Some(index), REFERENCES, reason));
        }
        if !used.contains(&page.page_ref) && before.objects.contains_key(&page.page_ref) {
            let reason = "the page is not in the document any more";
            return Err(failure(Some(index), REFERENCES, reason));
        }
    }
    if page_refs(after.file) != page_refs(before) {
        let reason = "the pages of the document are not those it had";
        return Err(failure(None, REFERENCES, reason));
    }
    let mut objects = after.file.objects.keys();
    if objects.any(|object_ref| !used.contains(object_ref)) {
        let reason = "something the document does not use is still in the file";
        return Err(failure(None, RESIDUE, reason));
    }
    Ok(())
}

/// The pages have to be readable in the file as the apply left it, so that it
/// opens again, and a page without a target still has what it is drawn with: a
/// file can name the fonts of one page as the annotation of another.
fn check_pages(
    before: Document<'_>,
    after: Document<'_>,
    plan: &NormalizedRedactionPlan,
) -> PdfResult<()> {
    let unreadable = "the pages cannot be read again";
    let catalog = catalog_ref(after.file).and_then(|catalog| after.file.get_dictionary(catalog));
    let Ok(Some(PdfValue::Reference(root))) = catalog.map(|catalog| catalog.get("Pages")) else {
        return Err(failure(None, REFERENCES, unreadable));
    };
    let Ok((written, _)) = pages_below(after.file, *root) else {
        // Unless it is a limit that ended it.
        charge(Limit::Steps, 0)?;
        return Err(failure(None, REFERENCES, unreadable));
    };
    let targeted = set_of(plan.targets.iter().map(|target| target.page_index));
    // Thousands of pages can share one dictionary.
    let mut same: BTreeSet<[*const PdfDictionary; 2]> = BTreeSet::new();
    let pages = before.pages.iter().zip(after.pages).zip(&written);
    for (index, ((old, new), written)) in pages.enumerate() {
        let address = |page: &PageInfo| std::ptr::from_ref::<PdfDictionary>(&page.resources);
        let is_kept = targeted.contains(&index)
            || !same.insert([address(old), address(written)])
            || !lost_a_resource(before.file, old, after.file, written);
        if !is_kept || written.content_refs != new.content_refs {
            let reason = "the page lost what it is drawn with";
            return Err(failure(Some(index), REFERENCES, reason));
        }
    }
    Ok(())
}

/// Whether a font, a colour space or a shading is gone from a page. No step
/// takes one out. What else a file writes into the resources, such as metadata,
/// can be what the plan asks to be stripped.
fn lost_a_resource(old_file: &PdfFile, old: &PageInfo, file: &PdfFile, new: &PageInfo) -> bool {
    ["Font", "ColorSpace", "Shading"].iter().any(|category| {
        let entries = |file, page: &PageInfo| -> Option<usize> {
            let entries = PdfFile::resolve_dict(file, page.resources.get(*category)?).ok()?;
            let names = entries.keys();
            Some(
                names
                    .filter(|name| !matches!(&***name, "Metadata" | "AF"))
                    .count(),
            )
        };
        entries(old_file, old) > entries(file, new)
    })
}

/// The page may not keep a picture or a private copy of how it was.
///
/// What it was drawn with before, its content, the Forms with removed
/// text and the images under a target, can only stay for another place that
/// draws it, and then the report says so.
fn check_originals(
    file: &PdfFile,
    old: &PageInfo,
    check: &PageCheck<'_>,
    images: &BTreeSet<ObjectRef>,
    report: &ApplyReport,
) -> PdfResult<()> {
    let page = file.get_dictionary(old.page_ref)?;
    if page.contains_key("Thumb") || page.contains_key("PieceInfo") {
        let reason = "the page still has its thumbnail or private data";
        return check.fail(RESIDUE, reason);
    }
    let stays_untold = |object_ref: &ObjectRef, told: &str| {
        file.objects.contains_key(object_ref)
            && !report.warnings.iter().any(|warning| warning.contains(told))
    };
    let mut forms = check.removed.forms.iter().map(|form| &form.original_ref);
    if old
        .content_refs
        .iter()
        .any(|content| stays_untold(content, "original content of a redacted page"))
        || forms.any(|form| {
            stays_untold(form, "original Form object") && stays_untold(form, "nested Form original")
        })
        || images
            .iter()
            .any(|image| stays_untold(image, "original image object"))
    {
        return check.fail(
            RESIDUE,
            "the original of redacted content is still in the file",
        );
    }
    Ok(())
}

/// A code as the checks compare it: small, because a page can show millions.
struct Seen {
    placement: u32,
    code: u32,
    width: f32,
    mode: i8,
    /// On the page: the origin, one em along the line and one em up.
    points: [f32; 6],
}

impl Seen {
    fn new(text: &Text<'_>) -> Self {
        let code = text.bytes.iter().take(4);
        let code = code.fold(0, |code, byte| code << 8 | u32::from(*byte));
        let Matrix { a, b, c, d, e, f } = text.frame;
        Self {
            placement: text.placement,
            code,
            width: text.code.width_units as f32,
            mode: text.mode.clamp(0, 8) as i8,
            points: [e, f, e + a, f + b, e + c, f + d].map(|value| value as f32),
        }
    }

    fn is_same_code(&self, other: &Self) -> bool {
        (self.placement, self.code, self.width, self.mode)
            == (other.placement, other.code, other.width, other.mode)
    }

    fn is_in_place_of(&self, other: &Self) -> bool {
        self.points.iter().zip(&other.points).all(|(a, b)| {
            let (a, b) = (f64::from(*a), f64::from(*b));
            // Far from the origin the numbers are kept less exactly.
            (a - b).abs() <= TOLERANCE + 1e-6 * b.abs() || (!a.is_finite() && !b.is_finite())
        })
    }
}

fn add_to(prose: &mut Prose, text: &Text<'_>) {
    let Matrix { c, d, e, f, .. } = text.frame;
    let advance = Point::new(text.code.width_units / 1000.0, 0.0);
    let end = text.frame.transform_point(advance);
    prose.push(&text.code.text, Point::new(e, f), end, c.hypot(d));
}

/// What a page has to show after the apply.
struct Expected {
    codes: Vec<Seen>,
    /// The paths and images that no target comes near.
    drawn: Vec<Drawn>,
    /// What a hidden layer painted, at places where nothing else does.
    hidden: Places,
    /// The images under targets, as the document had them.
    images: BTreeSet<ObjectRef>,
    needles: Needles,
}

impl Expected {
    /// In bytes, with room for the lists of removed and remaining text.
    fn memory(&self) -> usize {
        self.codes.len() * (size_of::<Seen>() + 16) + self.drawn.len() * size_of::<Drawn>()
    }
}

/// What the walk through the page after the apply found out beside the checks.
#[derive(Default)]
struct Compared {
    /// The replacement text of a mark has a word of the removed text.
    says_a_word: bool,
    /// A mark in a Form that is not a redacted copy says removed text.
    a_form_says_it: bool,
    /// The Forms the page draws.
    forms: BTreeSet<ObjectRef>,
}

struct PageCheck<'a> {
    page_index: usize,
    plan: &'a NormalizedRedactionPlan,
    targets: &'a [&'a NormalizedPageTarget],
    removed: &'a PageRemovals,
    /// Set on a page that a hidden layer covers something of.
    hidden: Option<HiddenLayers<'a>>,
}

impl PageCheck<'_> {
    fn fail<T>(&self, check: &'static str, reason: &'static str) -> PdfResult<T> {
        Err(failure(Some(self.page_index), check, reason))
    }

    /// Walks the page as it was, without the codes the apply says it
    /// removed. Fails when a target meets one of the others.
    fn expected(&self, page: &PageView<'_>) -> PdfResult<Expected> {
        let ledger = Ledger::of(self.removed);
        let strips = self.plan.mode == RedactionMode::Strip;
        let mut codes = Vec::new();
        let (mut gone, mut left) = (Prose::default(), Prose::default());
        // What each target took by itself, with the code it took last.
        let mut by_target: Vec<(Prose, usize)> = Vec::new();
        if self.targets.len() > 1 {
            by_target.resize_with(self.targets.len(), Default::default);
        }
        let quads = self.targets.iter().flat_map(|target| &target.quads);
        let targets: Vec<Quad> = quads.map(smaller).collect();
        let (mut drawn, mut images) = (Vec::new(), BTreeSet::new());
        let (mut hidden, mut shown_beside) = (Vec::new(), Vec::new());
        let mut shown = 0;
        let mut found = 0;
        // Strip mode closes the gaps, which the second walk does as well. A
        // target means what was under it before that.
        for closes_gaps in [false, true] {
            if closes_gaps && !strips {
                break;
            }
            codes.clear();
            let wants_paint = !closes_gaps && self.wants_paint();
            page.walk(self.hidden, wants_paint, &mut |event| {
                let text = match event {
                    Event::Text(text) => text,
                    Event::Path(path) if path.hidden => {
                        hidden.extend(Drawn::path(&path));
                        return Ok(true);
                    }
                    Event::Path(path) => {
                        let place = Drawn::path(&path);
                        shown_beside.extend(place.filter(|_| self.hidden.is_some()));
                        drawn.extend(place.filter(|path| path.is_far(&targets)));
                        return Ok(true);
                    }
                    Event::Image(image) => {
                        let place = Drawn::image(image.to_page);
                        if image.hidden {
                            hidden.push(place);
                            return Ok(true);
                        }
                        shown_beside.extend(self.hidden.map(|_| place));
                        if place.is_far(&targets) {
                            drawn.push(place);
                        } else if image.is_under(&targets).next().is_some() {
                            images.extend(image.object);
                        }
                        return Ok(true);
                    }
                    Event::List(..) | Event::Form(_) => return Ok(true),
                };
                let is_removed = ledger.holds(&text);
                if !closes_gaps {
                    if is_removed {
                        if !self.is_selected(&text, 1.002, 0.0) {
                            return self.fail(LEDGER, "text was removed that no target touches");
                        }
                        found += 1;
                        add_to(&mut gone, &text);
                        shown += 1;
                        self.add_by_target(&mut by_target, &text, shown);
                    } else {
                        gone.end_run();
                        shown += 1;
                        add_to(&mut left, &text);
                        if self.is_selected(&text, 0.998, self.plan.min_glyph_overlap) {
                            return self.fail(EMPTINESS, "text under a target was left");
                        }
                    }
                }
                if !is_removed {
                    codes.push(Seen::new(&text));
                }
                Ok(!is_removed || !closes_gaps)
            })?;
        }
        if found != ledger.count() {
            return self.fail(LEDGER, "text was removed that the page does not show");
        }
        let by_target = by_target.iter().map(|(text, _)| text);
        Ok(Expected {
            codes,
            drawn,
            hidden: Places::new(hidden).without(&Places::new(shown_beside)),
            images,
            needles: Needles::new(&gone, by_target, &left),
        })
    }

    /// Whether paths and images matter: under a target, and where a layer may
    /// have left some.
    fn wants_paint(&self) -> bool {
        !self.targets.is_empty() || self.hidden.is_some()
    }

    /// Fails for paint that is not `expected` and that a hidden layer had.
    /// Without a target nothing is cut, so there every other paint is wrong.
    fn is_not_of_a_layer(&self, place: Option<Drawn>, expected: &Expected) -> PdfResult<()> {
        let is_of_one = |place: Drawn| self.targets.is_empty() || expected.hidden.has(&place);
        if self.hidden.is_some() && place.is_some_and(is_of_one) {
            return self.fail(LAYERS, "something a hidden layer painted is still there");
        }
        Ok(())
    }

    /// Gives a removed code, the `shown`th on the page, to each target that
    /// selects it, or to all that touch it when none does so alone.
    fn add_by_target(&self, texts: &mut [(Prose, usize)], text: &Text<'_>, shown: usize) {
        for least in [self.plan.min_glyph_overlap, 0.0] {
            let mut is_given = false;
            for (target, (taken, last)) in self.targets.iter().zip(&mut *texts) {
                if is_selected(&[*target], text, 1.0, least) {
                    if *last + 1 < shown {
                        taken.end_run();
                    }
                    add_to(taken, text);
                    *last = shown;
                    is_given = true;
                }
            }
            if is_given {
                break;
            }
        }
    }

    fn is_selected(&self, text: &Text<'_>, scale: f64, min_glyph_overlap: f64) -> bool {
        is_selected(self.targets, text, scale, min_glyph_overlap)
    }

    /// Walks the page as it is now.
    fn compare(
        &self,
        file: &PdfFile,
        page: &PageInfo,
        expected: &Expected,
        words: &Needles,
    ) -> PdfResult<Compared> {
        let mut found = Compared::default();
        let unreadable = |_| {
            let reason = "the page can no longer be read";
            failure(Some(self.page_index), LEDGER, reason)
        };
        let view = PageView::new(file, page).map_err(unreadable)?;
        let quads = self.targets.iter().flat_map(|target| &target.quads);
        let targets: Vec<Quad> = quads.map(smaller).collect();
        let mut marks = Marks::of(self.targets, self.plan)?;
        let mut codes = expected.codes.iter();
        let mut drawn = expected.drawn.iter().peekable();
        // The copies that are drawn under targets, with what each target covers
        // on their unit square.
        let mut images: Vec<(ObjectRef, Quad)> = Vec::new();
        let mut failed = None;
        let walked = view.walk(None, self.wants_paint(), &mut |event| {
            let outcome = match event {
                Event::Text(text) => match codes.next() {
                    Some(code) => {
                        let new = Seen::new(&text);
                        if !new.is_same_code(code) {
                            self.fail(LEDGER, "the text that is left is not what was to be left")
                        } else if !new.is_in_place_of(code) {
                            self.fail(STILLNESS, "text that was to stay moved")
                        } else if marks.are_begun() {
                            self.fail(MARK, "the page is painted over the mark")
                        } else {
                            Ok(())
                        }
                    }
                    None if marks.take_label(&text) => Ok(()),
                    None => self.fail(LEDGER, "the page shows text it did not show"),
                },
                Event::Path(path) => {
                    // The pieces of a path that was cut come in between.
                    let place = Drawn::path(&path);
                    let known = drawn.next_if(|next| place.is_some_and(|p| p.is_same(next)));
                    let known =
                        known.map_or_else(|| self.is_not_of_a_layer(place, expected), |_| Ok(()));
                    let meets =
                        |target: &Quad| is_reached(target, path.scene) && path_meets(&path, target);
                    let mark = marks.take_quad(&path);
                    if mark == Some(false) {
                        self.fail(MARK, "the mark cannot be seen as it should")
                    } else if mark.is_some() {
                        Ok(())
                    } else if targets_near(&path, &targets).into_iter().any(meets) {
                        self.fail(EMPTINESS, "a drawn path under a target was left")
                    } else if marks.are_begun() && path.operator != "n" {
                        self.fail(MARK, "the page is painted over the mark")
                    } else {
                        known
                    }
                }
                Event::Image(image) => {
                    let place = Drawn::image(image.to_page);
                    let known = drawn
                        .next_if(|next| place.is_same(next))
                        .map_or_else(|| self.is_not_of_a_layer(Some(place), expected), |_| Ok(()));
                    let met: Vec<&Quad> = image.is_under(&targets).collect();
                    if marks.are_begun() {
                        self.fail(MARK, "the page is painted over the mark")
                    } else if met.is_empty() {
                        known
                    } else {
                        // Only a copy the apply made can be masked.
                        let copy = image.object.filter(|_| !image.scene.in_form);
                        match (copy, image.to_page.inverse()) {
                            (Some(copy), Some(inverse)) if self.is_new(copy) => {
                                for quad in met {
                                    let part = (copy, quad.transform(inverse));
                                    if images.last() != Some(&part) {
                                        images.push(part);
                                    }
                                }
                                Ok(())
                            }
                            _ => self.fail(EMPTINESS, "an image under a target was left"),
                        }
                    }
                }
                Event::Form(form) => {
                    found.forms.insert(form);
                    Ok(())
                }
                Event::List(list, form) => {
                    // A Form that is not one of the copies is not the apply's
                    // to change: what is in it stays, and the report says so.
                    let is_untouched = form.is_some_and(|form| !self.is_new(form));
                    if !expected.needles.are_in_mark(file, list) {
                        found.says_a_word = found.says_a_word || words.are_in_list(file, list);
                        Ok(())
                    } else if is_untouched {
                        found.a_form_says_it = true;
                        Ok(())
                    } else {
                        let reason = "removed text is still in the property list of a mark";
                        self.fail(RESIDUE, reason)
                    }
                }
            };
            outcome.map(|()| true).inspect_err(|error| {
                failed = Some(error.clone());
            })
        });
        if let Some(error) = failed {
            return Err(error);
        }
        let is_balanced = walked.map_err(unreadable)?;
        if codes.next().is_some() {
            return self.fail(LEDGER, "text that was to stay is gone");
        }
        if drawn.next().is_some() {
            let reason = "a path or an image that no target touches is gone or moved";
            return self.fail(LEDGER, reason);
        }
        if !marks.are_complete() {
            return self.fail(MARK, "the mark is not painted on every target");
        }
        if !is_balanced && !marks.quads.is_empty() {
            let reason = "a Q without a q can move the mark in some viewers";
            return self.fail(MARK, reason);
        }
        // Each copy with its parts together, and each part once.
        let corners = |(_, part): &(ObjectRef, Quad)| part.points.map(|p| [p.x, p.y]);
        images.sort_unstable_by(|a, b| {
            let (first, second) = (corners(a), corners(b));
            let pairs = first.as_flattened().iter().zip(second.as_flattened());
            let by_place = pairs.map(|(a, b)| a.total_cmp(b));
            let by_place = by_place.fold(Ordering::Equal, Ordering::then);
            a.0.cmp(&b.0).then(by_place)
        });
        images.dedup();
        for draws in images.chunk_by(|a, b| a.0 == b.0) {
            if !is_masked(file, view.resources(), draws).map_err(unreadable)? {
                return self.fail(EMPTINESS, "an image is not masked under a target");
            }
        }
        Ok(found)
    }

    /// Whether the apply made this object. The numbers go on where those of
    /// the document end.
    fn is_new(&self, object_ref: ObjectRef) -> bool {
        object_ref.object_number > self.removed.forms.last_object_before
    }
}

/// Whether the targets select the code when the area in which they find it is
/// taken `scale` times as large. A little less or more than 1 keeps rounding
/// out of the answer.
fn is_selected(
    targets: &[&NormalizedPageTarget],
    text: &Text<'_>,
    scale: f64,
    min_glyph_overlap: f64,
) -> bool {
    let [left, bottom, right, top] = text.code.selection;
    let corners = [(left, bottom), (right, bottom), (right, top), (left, top)];
    let selected = |frame: Matrix, ink_fills: bool| {
        let mut area = Quad {
            points: corners.map(|(x, y)| frame.transform_point(Point::new(x, y))),
        };
        let mut bounds = area.bounding_rect();
        if bounds.width < LEAST_EXTENT || bounds.height < LEAST_EXTENT {
            let more = |extent: f64| (LEAST_EXTENT - extent).max(0.0);
            let (wider, higher) = (more(bounds.width), more(bounds.height));
            bounds.x -= wider / 2.0;
            bounds.y -= higher / 2.0;
            bounds.width += wider;
            bounds.height += higher;
            area = bounds.to_quad();
        }
        let middle = Point::new(
            area.points.iter().map(|p| p.x).sum::<f64>() / 4.0,
            area.points.iter().map(|p| p.y).sum::<f64>() / 4.0,
        );
        let resize = |p: Point| {
            Point::new(
                middle.x + (p.x - middle.x) * scale,
                middle.y + (p.y - middle.y) * scale,
            )
        };
        let area = Quad {
            points: area.points.map(resize),
        };
        targets_select_glyph(targets, &area, ink_fills, min_glyph_overlap)
    };
    selected(text.frame, text.code.ink_fills_selection)
        || text.other_frame.is_some_and(|frame| selected(frame, false))
}

/// The codes the apply says it removed from one page, by the content stream
/// that shows them. The operations are those of the page before any step.
struct Ledger<'a> {
    /// In the order of the paths that lead to them.
    streams: Vec<(&'a [usize], &'a GlyphRemovalMap)>,
}

impl<'a> Ledger<'a> {
    fn of(removed: &'a PageRemovals) -> Self {
        let mut streams = vec![(&[][..], &removed.page.removals)];
        for form in removed.forms.iter() {
            if let Some(glyph) = form.stream.glyphs.first() {
                let path: &[usize] = &glyph.invocation;
                let at = streams.partition_point(|(other, _)| *other < path);
                streams.insert(at, (path, &form.stream.removals));
            }
        }
        Self { streams }
    }

    fn holds(&self, text: &Text<'_>) -> bool {
        let stream = self
            .streams
            .binary_search_by_key(&text.path, |(path, _)| *path);
        let Some(codes) = stream
            .ok()
            .and_then(|at| self.streams[at].1.get(&text.operation))
        else {
            return false;
        };
        let place = (text.element, text.code.byte_start);
        codes
            .binary_search_by_key(&place, |code| (code.element_index, code.byte_start))
            .is_ok()
    }

    /// How many codes it has. One that shows several characters is in the
    /// lists once for each.
    fn count(&self) -> usize {
        let lists = self.streams.iter().flat_map(|(_, stream)| stream.values());
        lists
            .map(|codes| {
                let place = |index: usize| (codes[index].element_index, codes[index].byte_start);
                let is_first = |index: &usize| *index == 0 || place(*index) != place(*index - 1);
                (0..codes.len()).filter(is_first).count()
            })
            .sum()
    }
}

/// The mark as redact mode has to paint it, ticked off while the page is
/// walked: a fill for every quad, then the labels.
struct Marks {
    quads: Vec<Quad>,
    color: [f64; 3],
    labels: Vec<u8>,
    next_quad: usize,
    next_label: usize,
}

impl Marks {
    fn of(targets: &[&NormalizedPageTarget], plan: &NormalizedRedactionPlan) -> PdfResult<Self> {
        let mut marks = Self {
            quads: Vec::new(),
            color: [plan.fill_color.r, plan.fill_color.g, plan.fill_color.b]
                .map(|value| f64::from(value) / 255.0),
            labels: Vec::new(),
            next_quad: 0,
            next_label: 0,
        };
        if plan.mode == RedactionMode::Redact {
            for target in targets {
                marks.quads.extend(&target.quads);
                let label = target.label.as_deref().or(plan.overlay_text.as_deref());
                if let Some(label) = label {
                    marks.labels.extend(encode_overlay_label(label)?.bytes);
                }
            }
        }
        Ok(marks)
    }

    fn are_begun(&self) -> bool {
        self.next_quad > 0
    }

    fn are_complete(&self) -> bool {
        self.next_quad == self.quads.len() && self.next_label == self.labels.len()
    }

    /// Takes the path when it is the fill that comes next. Then the answer is
    /// whether the page itself paints it as it has to be seen: whole and in
    /// the colour of the plan.
    fn take_quad(&mut self, path: &Path<'_>) -> Option<bool> {
        let quad = self.quads.get(self.next_quad)?;
        let [subpath] = path.subpaths else {
            return None;
        };
        let near = |a: f64, b: f64, tolerance: f64| (a - b).abs() <= tolerance;
        let corners = [subpath.start].into_iter();
        let corners = corners.chain(subpath.segments.iter().map(|segment| segment[3]));
        let corners: Vec<Point> = corners.map(|p| path.to_page.transform_point(p)).collect();
        let is_mark = path.operator == "f"
            && corners.len() == 4
            && corners
                .iter()
                .zip(&quad.points)
                .all(|(a, b)| near(a.x, b.x, TOLERANCE) && near(a.y, b.y, TOLERANCE));
        if !is_mark {
            return None;
        }
        self.next_quad += 1;
        let colors = path.look.fill.map(|fill| fill.into_iter().zip(self.color));
        let has_color = colors.is_some_and(|mut colors| colors.all(|(a, b)| near(a, b, 0.001)));
        let scene = path.scene;
        Some(has_color && !path.look.altered && !path.clips && !scene.in_form && !scene.in_mark)
    }

    fn take_label(&mut self, text: &Text<'_>) -> bool {
        let is_next = self.next_quad == self.quads.len()
            && text.path.is_empty()
            && self.labels.get(self.next_label..=self.next_label) == Some(text.bytes);
        self.next_label += usize::from(is_next);
        is_next
    }
}
