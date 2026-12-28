//! Whether an annotation that the output still has lies under a target.
//!
//! Where it is comes from the file and not from what the step that removes
//! annotations found out.

use super::paint::smaller;
use pdf_graphics::{Point, Quad, Rect};
use pdf_objects::{PageInfo, PdfDictionary, PdfFile, PdfValue};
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
    let is_annotation = |entries: &&PdfDictionary| {
        let kind = entries.get("Type").and_then(PdfValue::as_name);
        !matches!(kind, Some("Page" | "Pages" | "Catalog"))
    };
    let listed = listed.iter();
    let listed = listed.filter_map(|item| file.resolve_dict(item).ok());
    listed.filter(is_annotation)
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
