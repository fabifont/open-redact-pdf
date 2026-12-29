//! Whether an annotation that the output still has lies under a target.
//!
//! Where it is comes from the file and not from what the step that removes
//! annotations found out.

use std::collections::{BTreeMap, BTreeSet};

use super::paint::smaller;
use crate::needles::Needles;
use crate::other_text::glyphs_of_stream;
use pdf_graphics::{Point, Quad, Rect};
use pdf_objects::document::is_annotation;
use pdf_objects::limits::{dictionary_memory, spend};
use pdf_objects::{ObjectRef, PageInfo, PdfDictionary, PdfFile, PdfObject, PdfValue};
use pdf_targets::NormalizedPageTarget;

/// ISO 32000-1 12.5.3: the annotation stays upright when the page is turned.
const NO_ROTATE: i64 = 1 << 4;

/// The annotations the page object lists.
pub(super) fn of_page<'a>(
    file: &'a PdfFile,
    page: &PageInfo,
) -> impl Iterator<Item = &'a PdfDictionary> {
    let listed = file.get_dictionary(page.page_ref).ok();
    let listed = listed.and_then(|page| file.resolve(page.get("Annots")?).ok());
    let listed = listed.and_then(PdfValue::as_array).unwrap_or(&[]);
    // A page can list anything. What the document is made of is no annotation,
    // and opening it does not count it as one either.
    let is_one = |entries: &&PdfDictionary| {
        let kind = entries.get("Type").and_then(PdfValue::as_name);
        is_annotation(entries) && !matches!(kind, Some("Page" | "Pages" | "Catalog"))
    };
    let listed = listed.iter();
    let listed = listed.filter_map(|item| file.resolve_dict(item).ok());
    listed.filter(is_one)
}

/// The first annotation the apply should have taken off the page, with where
/// it is.
pub(super) fn left_under(
    file: &PdfFile,
    page: &PageInfo,
    targets: &[&NormalizedPageTarget],
) -> Option<(&'static str, Option<Rect>)> {
    if targets.is_empty() {
        return None;
    }
    let targets: Vec<Quad> = targets
        .iter()
        .flat_map(|target| &target.quads)
        .map(smaller)
        .collect();
    of_page(file, page).find_map(|annotation| {
        let name = |key: &str| file.resolve(annotation.get(key)?).ok()?.as_name();
        let reason = "an annotation under a target was left";
        if name("Subtype") == Some("FileAttachment") {
            return Some(("an attached file was left", None));
        }
        let Some(places) = places(file, page, annotation) else {
            // It could be anywhere. A link has nothing to show.
            return (name("Subtype") != Some("Link")).then_some((reason, None));
        };
        let is_met = |place: &Quad| targets.iter().any(|target| target.intersects_quad(place));
        let met = places.iter().find(|place| is_met(place));
        met.map(|place| (reason, Some(place.bounding_rect())))
    })
}

/// The annotations on targets of a plan that keeps annotations. Viewers paint
/// them above the page, so above the mark.
#[derive(Default)]
pub(super) struct Kept {
    /// Those with an appearance.
    pub(super) count: usize,
    /// Where the first is whose appearance says removed text.
    pub(super) says_removed_text: Option<Option<Rect>>,
}

pub(super) fn kept_under(
    file: &PdfFile,
    page: &PageInfo,
    targets: &[&NormalizedPageTarget],
    needles: &Needles,
) -> Kept {
    let mut kept = Kept::default();
    // Any number of annotations can share an appearance.
    let mut known: BTreeMap<ObjectRef, bool> = BTreeMap::new();
    let quads = targets.iter().flat_map(|target| &target.quads);
    let targets: Vec<Quad> = quads.map(smaller).collect();
    for annotation in of_page(file, page) {
        let places = places(file, page, annotation);
        let is_met = |place: &Quad| targets.iter().any(|target| target.intersects_quad(place));
        let is_on_one = places
            .as_ref()
            .is_none_or(|places| places.iter().any(is_met));
        let appearance = annotation
            .get("AP")
            .filter(|_| is_on_one && !targets.is_empty());
        let Some(appearance) = appearance else {
            continue;
        };
        kept.count += 1;
        let (mut shown, mut met) = (BTreeSet::new(), BTreeSet::new());
        // The states of a check box are a level further down.
        let mut queue = vec![(appearance, 0)];
        while let Some((value, depth)) = queue.pop() {
            if !spend(1) {
                return kept;
            }
            if let PdfValue::Reference(object_ref) = value {
                if let Some(PdfObject::Stream(_)) = file.objects.get(object_ref) {
                    shown.insert(*object_ref);
                    continue;
                }
                // At another depth, more of it can be in reach.
                if !met.insert((*object_ref, depth)) {
                    continue;
                }
            }
            if let Ok(entries) = file.resolve_dict(value) {
                queue.extend(
                    entries
                        .values()
                        .map(|entry| (entry, depth + 1))
                        .filter(|e| e.1 < 3),
                );
            }
        }
        let mut says = |stream_ref: &ObjectRef| {
            if let Some(answer) = known.get(stream_ref) {
                return *answer;
            }
            let Some(PdfObject::Stream(stream)) = file.objects.get(stream_ref) else {
                return false;
            };
            let resources = stream.dict.get("Resources");
            let resources = resources.and_then(|value| file.resolve_dict(value).ok());
            let resources = resources.map(copied).unwrap_or_default();
            let glyphs = glyphs_of_stream(file, *stream_ref, resources);
            let answer = glyphs.is_ok_and(|glyphs| needles.are_shown_by(&glyphs));
            known.insert(*stream_ref, answer);
            answer
        };
        if kept.says_removed_text.is_none() && shown.iter().any(&mut says) {
            kept.says_removed_text = Some(places.map(|places| places[1].bounding_rect()));
        }
    }
    kept
}

/// A copy of resources that the file may name any number of times.
pub(super) fn copied(resources: &PdfDictionary) -> PdfDictionary {
    if spend(dictionary_memory(resources) / 32) {
        resources.clone()
    } else {
        PdfDictionary::new()
    }
}

/// Where an annotation is on the page. One that stays upright is where the
/// page turns it to as well, because not every viewer goes by the flag.
pub(super) fn places(
    file: &PdfFile,
    page: &PageInfo,
    annotation: &PdfDictionary,
) -> Option<[Quad; 2]> {
    let corners = file.resolve(annotation.get("Rect")?).ok()?.as_array()?;
    let corners: Option<Vec<f64>> = corners
        .iter()
        .map(|corner| file.resolve(corner).ok()?.as_number())
        .collect();
    let [x, y, other_x, other_y] = corners?[..] else {
        return None;
    };
    let (left, right) = (x.min(other_x), x.max(other_x));
    let (lower, upper) = (y.min(other_y), y.max(other_y));
    let to_page = page.page_box.normalized_transform();
    let turned = Quad {
        points: [(left, lower), (right, lower), (right, upper), (left, upper)]
            .map(|(x, y)| to_page.transform_point(Point::new(x, y))),
    };
    let flags = annotation
        .get("F")
        .and_then(|flags| file.resolve(flags).ok());
    let flags = flags.and_then(PdfValue::as_integer).unwrap_or(0);
    if flags & NO_ROTATE == 0 {
        return Some([turned, turned]);
    }
    let unit = page.page_box.user_unit;
    let (width, height) = ((right - left) * unit, (upper - lower) * unit);
    let corner = turned.points[3];
    let upright = Rect {
        x: corner.x,
        y: corner.y - height,
        width,
        height,
    };
    Some([turned, upright.to_quad()])
}
