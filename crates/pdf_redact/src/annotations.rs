//! Annotations that meet a redaction target, and the form fields they show.

use std::collections::{BTreeMap, BTreeSet};

use crate::needles::Needles;
use crate::objects::{DictLocation, Displaced, catalog_ref, dict_at_mut};
use crate::redact::TargetReport;
use crate::target_report::credit;
use pdf_graphics::{Matrix, Point, Rect, set_of};
use pdf_objects::{
    ObjectRef, PageInfo, PdfDictionary, PdfError, PdfFile, PdfObject, PdfResult, PdfValue,
};
use pdf_targets::NormalizedPageTarget;

/// Annotation flag bit 5 (ISO 32000-1 12.5.3).
const NO_ROTATE: i64 = 1 << 4;

/// Takes off the page the annotations that meet a target, and every file
/// attachment. A popup goes with the annotation whose text it shows, and an
/// annotation with its popup when that one is open under a target.
///
/// So does an annotation that no viewer shows, when it or its form field says
/// something of `needles`: nobody could know where to put a target for it.
///
/// Returns how many went, and whether one of them is such a hidden one.
///
/// The objects are only named in `displaced`: another page can list the same
/// annotation, and a form field or a structure element can hold on to it.
pub(crate) fn remove_annotations(
    file: &mut PdfFile,
    page: &PageInfo,
    targets: &[&NormalizedPageTarget],
    page_transform: Matrix,
    needles: &Needles,
    displaced: &mut Displaced,
    reports: &mut [TargetReport],
) -> PdfResult<(usize, bool)> {
    let mut removed: BTreeSet<ObjectRef> = BTreeSet::new();
    // The targets that touch each of them.
    let mut touched: BTreeMap<ObjectRef, BTreeSet<usize>> = BTreeMap::new();
    // Either of the two can be the only one that names the other.
    let mut popups: BTreeSet<ObjectRef> = BTreeSet::new();
    let mut pairs: Vec<(ObjectRef, ObjectRef)> = Vec::new();
    let mut open_under_target: BTreeSet<ObjectRef> = BTreeSet::new();
    let mut took_hidden = false;
    for annotation_ref in &page.annotation_refs {
        let dict = match file.get_dictionary(*annotation_ref) {
            Ok(dict) => dict,
            // Null, so there is no annotation (ISO 32000-1 7.3.10).
            Err(PdfError::MissingObject(_)) => continue,
            Err(other) => return Err(other),
        };
        let subtype = entry(file, dict, "Subtype")
            .and_then(PdfValue::as_name)
            .unwrap_or("");
        let intersects = match entry(file, dict, "Rect") {
            Some(rect) => {
                let rect = parse_rect(file, rect)?;
                let plain = page_transform.transform_rect(rect);
                let upright = upright_rect(file, dict, page, rect, page_transform);
                let by = targets.iter().filter(|target| {
                    target.intersects_rect(&plain)
                        || upright.is_some_and(|rect| target.intersects_rect(&rect))
                });
                let by = set_of(by.map(|target| target.plan_index));
                let intersects = !by.is_empty();
                touched.insert(*annotation_ref, by);
                intersects
            }
            // Annotations without a Rect are conservatively treated as intersecting
            // unless they are known-harmless subtypes (Link navigation only).
            None => subtype != "Link",
        };
        let says_unseen = !intersects
            && is_never_seen(file, dict, page)
            && needles.are_in_annotation(file, dict).is_some();
        took_hidden |= says_unseen;
        if intersects || says_unseen || subtype == "FileAttachment" {
            removed.insert(*annotation_ref);
            displaced.form_values |= subtype == "Widget";
        }
        if subtype == "Popup" {
            popups.insert(*annotation_ref);
            if let Some(PdfValue::Reference(note)) = dict.get("Parent") {
                pairs.push((*annotation_ref, *note));
            }
            let is_open = entry(file, dict, "Open").and_then(PdfValue::as_bool);
            if intersects && is_open == Some(true) {
                open_under_target.insert(*annotation_ref);
            }
        } else if let Some(PdfValue::Reference(popup)) = dict.get("Popup") {
            pairs.push((*popup, *annotation_ref));
        }
    }
    let listed = set_of(page.annotation_refs.iter().copied());
    for (popup, note) in &pairs {
        if open_under_target.contains(popup) && listed.contains(note) {
            removed.insert(*note);
            let by = touched.get(popup).cloned().unwrap_or_default();
            touched.entry(*note).or_default().extend(by);
        }
    }
    for (popup, note) in pairs {
        if popups.contains(&popup) && removed.contains(&note) {
            removed.insert(popup);
            let by = touched.get(&note).cloned().unwrap_or_default();
            touched.entry(popup).or_default().extend(by);
        }
    }
    for annotation in &removed {
        let by = touched.get(annotation).cloned().unwrap_or_default();
        credit(reports, by, |report| &mut report.annotations_removed);
    }

    if !removed.is_empty() {
        unlist_annotations(file, page, &removed)?;
    }
    let count = removed.len();
    displaced.annotations.extend(
        removed
            .into_iter()
            .map(|annotation| (page.page_ref, annotation)),
    );
    Ok((count, took_hidden))
}

/// Writes the `/Annots` of a page without `removed`.
pub(crate) fn unlist_annotations(
    file: &mut PdfFile,
    page: &PageInfo,
    removed: &BTreeSet<ObjectRef>,
) -> PdfResult<()> {
    let retained: Vec<PdfValue> = page
        .annotation_refs
        .iter()
        .filter(|annotation| !removed.contains(annotation))
        .map(|annotation| PdfValue::Reference(*annotation))
        .collect();
    if let PdfObject::Value(PdfValue::Dictionary(dictionary)) =
        file.get_object_mut(page.page_ref)?
    {
        if retained.is_empty() {
            dictionary.remove("Annots");
        } else {
            dictionary.insert("Annots".to_string(), PdfValue::Array(retained));
        }
    }
    Ok(())
}

/// Whether no viewer shows an annotation, on the screen or on paper: it is
/// hidden, without an extent, or beside the visible page.
fn is_never_seen(file: &PdfFile, dict: &PdfDictionary, page: &PageInfo) -> bool {
    /// Flag bits 2, 3 and 6 (ISO 32000-1 12.5.3).
    const HIDDEN: i64 = 1 << 1;
    const PRINT: i64 = 1 << 2;
    const NO_VIEW: i64 = 1 << 5;
    let flags = entry(file, dict, "F").and_then(PdfValue::as_integer);
    let flags = flags.unwrap_or(0);
    if flags & HIDDEN != 0 || flags & (NO_VIEW | PRINT) == NO_VIEW {
        return true;
    }
    let Some(Ok(rect)) = entry(file, dict, "Rect").map(|rect| parse_rect(file, rect)) else {
        return false;
    };
    // A note without a size still has its icon.
    let is_note = entry(file, dict, "Subtype").and_then(PdfValue::as_name) == Some("Text");
    let is_empty = rect.width == 0.0 || rect.height == 0.0;
    (is_empty && !is_note) || !rect.intersects(&page.page_box.crop_box.normalize())
}

/// Adds to `dead` the form fields that lose their last widget with it. A
/// field without a widget is seen by nobody and still holds the value the
/// widget showed (`/V`, ISO 32000-1 12.7.3).
pub(crate) fn fields_without_widgets(
    file: &mut PdfFile,
    dead: &mut BTreeSet<ObjectRef>,
    warnings: &mut Vec<String>,
) {
    let is_widget = |file: &PdfFile, object_ref: ObjectRef| {
        file.get_dictionary(object_ref).is_ok_and(|dict| {
            entry(file, dict, "Subtype").and_then(PdfValue::as_name) == Some("Widget")
        })
    };
    let widgets: Vec<ObjectRef> = dead
        .iter()
        .copied()
        .filter(|object_ref| is_widget(file, *object_ref))
        .collect();
    if widgets.is_empty() {
        return;
    }
    let listed = fields_by_kid(file);
    let mut keeps_value = false;
    let mut children = widgets;
    while let Some(child) = children.pop() {
        let Ok(dict) = file.get_dictionary(child) else {
            continue;
        };
        let is_field = dict.contains_key("T");
        let from = listed.partition_point(|(kid, _)| *kid < child);
        let mut parents: Vec<ObjectRef> = listed[from..]
            .iter()
            .take_while(|(kid, _)| *kid == child)
            .map(|(_, field)| *field)
            .collect();
        if let Some(PdfValue::Reference(parent)) = dict.get("Parent") {
            parents.push(*parent);
        }
        for parent in parents {
            if dead.contains(&parent) {
                continue;
            }
            let Ok(parent_dict) = file.get_dictionary(parent) else {
                continue;
            };
            if !is_field_of(file, parent_dict, child) {
                continue;
            }
            let has_other_kids = kids(file, parent_dict)
                .any(|kid| !dead.contains(&kid) && file.objects.contains_key(&kid));
            if has_other_kids {
                keeps_value |= !is_field;
            } else if !is_widget(file, parent) {
                dead.insert(parent);
                children.push(parent);
            }
        }
    }
    if keeps_value {
        warnings.push(
            "a form field keeps its value, because other widgets of it were not redacted"
                .to_string(),
        );
    }
}

/// Whether the object a widget names as its `/Parent` is a form field. It can
/// be anything in a damaged file: some name the page.
fn is_field_of(file: &PdfFile, parent: &PdfDictionary, child: ObjectRef) -> bool {
    let kind = entry(file, parent, "Type").and_then(PdfValue::as_name);
    let has = |key: &&str| parent.contains_key(*key);
    !matches!(kind, Some("Page" | "Pages" | "Catalog"))
        && (["T", "FT", "V"].iter().any(has) || kids(file, parent).any(|kid| kid == child))
}

fn kids<'a>(file: &'a PdfFile, field: &'a PdfDictionary) -> impl Iterator<Item = ObjectRef> + 'a {
    let kids = entry(file, field, "Kids").and_then(PdfValue::as_array);
    kids.into_iter().flatten().filter_map(|kid| match kid {
        PdfValue::Reference(kid) => Some(*kid),
        _ => None,
    })
}

/// Each kid of a field of the form, with that field, sorted. The way down is
/// the one a viewer starts from (ISO 32000-1 12.7.2); a widget whose
/// `/Parent` is missing or wrong is found by it alone.
fn fields_by_kid(file: &PdfFile) -> Vec<(ObjectRef, ObjectRef)> {
    let mut fields = Vec::new();
    let form = catalog_ref(file)
        .and_then(|catalog| file.get_dictionary(catalog))
        .ok()
        .and_then(|catalog| entry(file, catalog, "AcroForm")?.as_dictionary());
    let listed = form.and_then(|form| entry(file, form, "Fields")?.as_array());
    let mut queue: Vec<ObjectRef> = listed
        .into_iter()
        .flatten()
        .filter_map(|field| match field {
            PdfValue::Reference(field) => Some(*field),
            _ => None,
        })
        .collect();
    let mut seen = BTreeSet::new();
    while let Some(field) = queue.pop() {
        if !seen.insert(field) {
            continue;
        }
        let Ok(dict) = file.get_dictionary(field) else {
            continue;
        };
        for kid in kids(file, dict) {
            fields.push((kid, field));
            queue.push(kid);
        }
    }
    fields.sort_unstable();
    fields
}

/// Removes `/AcroForm /XFA`, which holds the values of all form fields a
/// second time. A viewer without it shows the fields as they are.
pub(crate) fn remove_xfa(file: &mut PdfFile, warnings: &mut Vec<String>) -> PdfResult<()> {
    let catalog = catalog_ref(file)?;
    let form = match file.get_dictionary(catalog)?.get("AcroForm") {
        Some(PdfValue::Reference(form)) => DictLocation::Object(*form),
        _ => DictLocation::Inline(catalog, "AcroForm"),
    };
    if dict_at_mut(file, form).is_some_and(|form| form.remove("XFA").is_some()) {
        warnings.push(
            "the XFA description of the form was removed, because it repeats the values of \
             the redacted form fields"
                .to_string(),
        );
    }
    Ok(())
}

/// The resolved entry `key`. Null and a reference to nothing are no entry.
fn entry<'a>(file: &'a PdfFile, dict: &'a PdfDictionary, key: &str) -> Option<&'a PdfValue> {
    file.resolve(dict.get(key)?)
        .ok()
        .filter(|value| !matches!(value, PdfValue::Null))
}

/// Where an annotation with the NoRotate flag is drawn on a turned page:
/// upright, with its upper left corner where the page puts it. Not every
/// viewer does that, so the plain `/Rect` counts as well.
fn upright_rect(
    file: &PdfFile,
    dict: &PdfDictionary,
    page: &PageInfo,
    rect: Rect,
    page_transform: Matrix,
) -> Option<Rect> {
    let flags = entry(file, dict, "F")?.as_integer()?;
    if flags & NO_ROTATE == 0 || page.page_box.rotate % 360 == 0 {
        return None;
    }
    let corner = page_transform.transform_point(Point::new(rect.x, rect.max_y()));
    let scale = page_transform.a.hypot(page_transform.b);
    let (width, height) = (rect.width * scale, rect.height * scale);
    Some(Rect {
        x: corner.x,
        y: corner.y - height,
        width,
        height,
    })
}

fn parse_rect(file: &PdfFile, value: &PdfValue) -> PdfResult<Rect> {
    let array = value
        .as_array()
        .ok_or_else(|| PdfError::Corrupt("annotation Rect is not an array".to_string()))?;
    let mut numbers = [0.0; 4];
    if array.len() != numbers.len() {
        return Err(PdfError::Corrupt(
            "annotation Rect must contain four numbers".to_string(),
        ));
    }
    for (slot, value) in numbers.iter_mut().zip(array) {
        *slot = file
            .resolve(value)
            .ok()
            .and_then(PdfValue::as_number)
            .ok_or_else(|| PdfError::Corrupt("annotation rect is invalid".to_string()))?;
    }
    let [left, bottom, right, top] = numbers;
    Ok(Rect {
        x: left,
        y: bottom,
        width: right - left,
        height: top - bottom,
    }
    .normalize())
}
