//! Annotations that meet a redaction target, and the form fields they show.

use std::collections::BTreeSet;

use crate::objects::{DictLocation, Displaced, catalog_ref, dict_at_mut};
use pdf_graphics::{Matrix, Point, Rect};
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
/// The objects are only named in `displaced`: another page can list the same
/// annotation, and a form field or a structure element can hold on to it.
pub(crate) fn remove_annotations(
    file: &mut PdfFile,
    page: &PageInfo,
    targets: &[&NormalizedPageTarget],
    page_transform: Matrix,
    displaced: &mut Displaced,
) -> PdfResult<usize> {
    let mut removed: BTreeSet<ObjectRef> = BTreeSet::new();
    let mut popups: Vec<(ObjectRef, ObjectRef)> = Vec::new();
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
        let is_touched = |rect: &Rect| targets.iter().any(|target| target.intersects_rect(rect));
        let intersects = match entry(file, dict, "Rect") {
            Some(rect) => {
                let rect = parse_rect(file, rect)?;
                is_touched(&page_transform.transform_rect(rect))
                    || upright_rect(file, dict, page, rect, page_transform)
                        .is_some_and(|rect| is_touched(&rect))
            }
            // Annotations without a Rect are conservatively treated as intersecting
            // unless they are known-harmless subtypes (Link navigation only).
            None => subtype != "Link",
        };
        if intersects || subtype == "FileAttachment" {
            removed.insert(*annotation_ref);
            displaced.form_values |= subtype == "Widget";
        }
        if let ("Popup", Some(PdfValue::Reference(parent))) = (subtype, dict.get("Parent")) {
            popups.push((*annotation_ref, *parent));
            let is_open = entry(file, dict, "Open").and_then(PdfValue::as_bool);
            if intersects && is_open == Some(true) && page.annotation_refs.contains(parent) {
                removed.insert(*parent);
            }
        }
    }
    for (popup, parent) in popups {
        if removed.contains(&parent) {
            removed.insert(popup);
        }
    }

    if !removed.is_empty() {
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
    }
    let count = removed.len();
    displaced.annotations.extend(
        removed
            .into_iter()
            .map(|annotation| (page.page_ref, annotation)),
    );
    Ok(count)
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
    let mut keeps_value = false;
    for widget in widgets {
        let mut child = widget;
        while let Ok(dict) = file.get_dictionary(child) {
            let is_field = dict.contains_key("T");
            let Some(PdfValue::Reference(parent)) = dict.get("Parent") else {
                break;
            };
            let Ok(parent_dict) = file.get_dictionary(*parent) else {
                break;
            };
            let has_other_kids = entry(file, parent_dict, "Kids")
                .and_then(PdfValue::as_array)
                .into_iter()
                .flatten()
                .any(|kid| match kid {
                    PdfValue::Reference(kid) => {
                        !dead.contains(kid) && file.objects.contains_key(kid)
                    }
                    _ => false,
                });
            if has_other_kids {
                keeps_value |= !is_field;
                break;
            }
            if is_widget(file, *parent) || !dead.insert(*parent) {
                break;
            }
            child = *parent;
        }
    }
    if keeps_value {
        warnings.push(
            "a form field keeps its value, because other widgets of it were not redacted"
                .to_string(),
        );
    }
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
