use pdf_graphics::{PageBox, Rect};

use crate::error::{PdfError, PdfResult};
use crate::types::{ObjectRef, PdfDictionary, PdfFile, PdfObject, PdfValue};

#[derive(Debug, Clone)]
pub struct DocumentCatalog {
    pub catalog_ref: ObjectRef,
    pub pages_ref: ObjectRef,
}

#[derive(Debug, Clone)]
pub struct PageInfo {
    pub page_ref: ObjectRef,
    pub resources: PdfDictionary,
    pub page_box: PageBox,
    pub content_refs: Vec<ObjectRef>,
    pub annotation_refs: Vec<ObjectRef>,
}

#[derive(Debug, Clone)]
pub struct ParsedDocument {
    pub file: PdfFile,
    pub catalog: DocumentCatalog,
    pub pages: Vec<PageInfo>,
}

pub fn build_document(mut file: PdfFile) -> PdfResult<ParsedDocument> {
    // Encrypted PDFs are decrypted in-place earlier in the pipeline
    // (parser::decrypt_document_if_encrypted removes the /Encrypt entry from
    // the trailer on success). A trailer that still contains /Encrypt by the
    // time we get here means the Standard Security Handler code path was
    // skipped entirely — an unsupported scheme, for example.
    if file.trailer.contains_key("Encrypt") {
        return Err(PdfError::Unsupported(
            "encrypted PDFs are not supported".to_string(),
        ));
    }

    let root = file
        .trailer
        .get("Root")
        .ok_or_else(|| PdfError::Corrupt("trailer is missing Root".to_string()))?;
    let root_ref = match root {
        PdfValue::Reference(object_ref) => *object_ref,
        _ => return Err(PdfError::Corrupt("Root is not a reference".to_string())),
    };
    let root_dict = file.get_dictionary(root_ref)?;
    if root_dict.get("Type").and_then(PdfValue::as_name) != Some("Catalog") {
        return Err(PdfError::Corrupt("Root catalog has wrong type".to_string()));
    }

    let pages_ref = match root_dict.get("Pages") {
        Some(PdfValue::Reference(object_ref)) => *object_ref,
        _ => return Err(PdfError::Corrupt("Catalog is missing Pages".to_string())),
    };
    let catalog = DocumentCatalog {
        catalog_ref: root_ref,
        pages_ref,
    };

    let mut pages = Vec::new();
    let mut visited = std::collections::BTreeSet::new();
    collect_pages(
        &file,
        pages_ref,
        &mut pages,
        InheritedAttributes::default(),
        0,
        &mut visited,
    )?;

    for page in &mut pages {
        page.annotation_refs = annotation_refs(&mut file, page.page_ref)?;
    }

    Ok(ParsedDocument {
        file,
        catalog,
        pages,
    })
}

const MAX_PAGE_TREE_DEPTH: usize = 64;

/// The page attributes a `/Pages` node hands down (ISO 32000-1 7.7.3.4),
/// each from the nearest ancestor that has it.
#[derive(Clone, Copy, Default)]
struct InheritedAttributes<'a> {
    resources: Option<&'a PdfDictionary>,
    media_box: Option<Rect>,
    crop_box: Option<&'a PdfValue>,
    rotate: Option<i32>,
}

impl<'a> InheritedAttributes<'a> {
    /// These attributes as `node`, a `/Pages` node or a page, overrides them.
    fn overridden_by(self, file: &'a PdfFile, node: &'a PdfDictionary) -> PdfResult<Self> {
        Ok(Self {
            resources: node
                .get("Resources")
                .map(|value| file.resolve_dict(value))
                .transpose()?
                .or(self.resources),
            media_box: present(file, node, "MediaBox")?
                .map(|value| parse_rect(file, value))
                .transpose()?
                .or(self.media_box),
            crop_box: present(file, node, "CropBox")?.or(self.crop_box),
            rotate: present(file, node, "Rotate")?
                .map(parse_rotation)
                .transpose()?
                .or(self.rotate),
        })
    }
}

/// The resolved value of `key`. Null means the entry is absent (ISO 32000-1
/// 7.3.7), and so does a reference to an object that is not there (7.3.10).
fn present<'a>(
    file: &'a PdfFile,
    dictionary: &'a PdfDictionary,
    key: &str,
) -> PdfResult<Option<&'a PdfValue>> {
    match dictionary.get(key).map(|value| file.resolve(value)) {
        None | Some(Ok(PdfValue::Null) | Err(PdfError::MissingObject(_))) => Ok(None),
        Some(value) => value.map(Some),
    }
}

fn collect_pages(
    file: &PdfFile,
    node_ref: ObjectRef,
    output: &mut Vec<PageInfo>,
    inherited: InheritedAttributes<'_>,
    depth: usize,
    visited: &mut std::collections::BTreeSet<ObjectRef>,
) -> PdfResult<()> {
    if depth > MAX_PAGE_TREE_DEPTH {
        return Err(PdfError::Corrupt(
            "page tree exceeds maximum depth".to_string(),
        ));
    }
    if !visited.insert(node_ref) {
        return Err(PdfError::Corrupt("cycle detected in page tree".to_string()));
    }
    let dictionary = file.get_dictionary(node_ref)?;
    match dictionary.get("Type").and_then(PdfValue::as_name) {
        Some("Pages") => {
            let inherited = inherited.overridden_by(file, dictionary)?;
            let kids = dictionary
                .get("Kids")
                .and_then(PdfValue::as_array)
                .ok_or_else(|| PdfError::Corrupt("Pages node is missing Kids".to_string()))?;
            for kid in kids {
                let kid_ref = match kid {
                    PdfValue::Reference(object_ref) => *object_ref,
                    _ => {
                        return Err(PdfError::Corrupt(
                            "Pages Kids entry is not an object reference".to_string(),
                        ));
                    }
                };
                collect_pages(file, kid_ref, output, inherited, depth + 1, visited)?;
            }
        }
        Some("Page") => {
            let attributes = inherited.overridden_by(file, dictionary)?;
            let resources = attributes
                .resources
                .cloned()
                .ok_or_else(|| PdfError::Corrupt("page is missing Resources".to_string()))?;
            let media_box = attributes
                .media_box
                .ok_or_else(|| PdfError::Corrupt("page is missing MediaBox".to_string()))?;
            // A crop box that cannot be read counts as none, which is how
            // pdf.js and poppler display the page.
            let crop_box = attributes
                .crop_box
                .and_then(|value| parse_rect(file, value).ok());
            let user_unit = present(file, dictionary, "UserUnit")?
                .and_then(PdfValue::as_number)
                .filter(|unit| unit.is_finite() && *unit > 0.0)
                .unwrap_or(1.0);
            let content_refs = parse_contents_refs(file, dictionary)?;
            output.push(PageInfo {
                page_ref: node_ref,
                resources,
                page_box: PageBox {
                    media_box,
                    crop_box: PageBox::visible_area(media_box, crop_box),
                    rotate: attributes.rotate.unwrap_or(0),
                    user_unit,
                },
                content_refs,
                annotation_refs: Vec::new(),
            });
        }
        other => {
            return Err(PdfError::Corrupt(format!(
                "unexpected page tree node type: {other:?}"
            )));
        }
    }
    Ok(())
}

fn parse_rotation(value: &PdfValue) -> PdfResult<i32> {
    value
        .as_integer()
        .map(|value| (value % 360) as i32)
        .ok_or_else(|| PdfError::Corrupt("Rotate is not an integer".to_string()))
}

fn parse_rect(file: &PdfFile, value: &PdfValue) -> PdfResult<Rect> {
    let array = value
        .as_array()
        .ok_or_else(|| PdfError::Corrupt("expected box array".to_string()))?;
    if array.len() != 4 {
        return Err(PdfError::Corrupt(
            "box array must contain four numbers".to_string(),
        ));
    }
    let mut numbers = [0.0; 4];
    for (slot, entry) in numbers.iter_mut().zip(array) {
        *slot = file
            .resolve(entry)?
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("invalid box value".to_string()))?;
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

/// The annotations of a page. `/Annots` may be a reference to its array, and
/// an entry may be the annotation dictionary itself (ISO 32000-1 7.3.10,
/// 12.5.2). Such a dictionary is moved into an object of its own, because
/// everything downstream names an annotation by reference.
///
/// Null entries, references to null or to nothing (7.3.10), and plain values
/// of another type are passed over: no viewer shows an annotation for them.
fn annotation_refs(file: &mut PdfFile, page_ref: ObjectRef) -> PdfResult<Vec<ObjectRef>> {
    let (array_ref, mut entries) = match file.get_dictionary(page_ref)?.get("Annots") {
        Some(PdfValue::Array(entries)) => (None, entries.clone()),
        Some(PdfValue::Reference(array_ref)) => match file.get_value(*array_ref) {
            Ok(PdfValue::Array(entries)) => (Some(*array_ref), entries.clone()),
            _ => return Ok(Vec::new()),
        },
        _ => return Ok(Vec::new()),
    };

    let mut refs = Vec::with_capacity(entries.len());
    let mut moved = false;
    for entry in &mut entries {
        match entry {
            PdfValue::Reference(object_ref) => {
                if let Some(PdfObject::Value(PdfValue::Dictionary(_)) | PdfObject::Stream(_)) =
                    file.objects.get(object_ref)
                {
                    refs.push(*object_ref);
                }
            }
            PdfValue::Dictionary(_) => {
                let object_ref = file.allocate_object_ref();
                let annotation = std::mem::replace(entry, PdfValue::Reference(object_ref));
                file.insert_object(object_ref, PdfObject::Value(annotation));
                refs.push(object_ref);
                moved = true;
            }
            _ => {}
        }
    }
    if moved {
        let entries = PdfValue::Array(entries);
        match (
            array_ref,
            file.get_object_mut(array_ref.unwrap_or(page_ref))?,
        ) {
            (Some(_), PdfObject::Value(array)) => *array = entries,
            (None, PdfObject::Value(PdfValue::Dictionary(page))) => {
                page.insert("Annots".to_string(), entries);
            }
            _ => {}
        }
    }
    Ok(refs)
}

/// The content streams of a page, whose `/Contents` may also be a reference
/// to an array of them.
fn parse_contents_refs(file: &PdfFile, page: &PdfDictionary) -> PdfResult<Vec<ObjectRef>> {
    let contents = match page.get("Contents") {
        Some(PdfValue::Reference(array_ref)) => match file.objects.get(array_ref) {
            Some(PdfObject::Value(array @ PdfValue::Array(_))) => Some(array),
            _ => return Ok(vec![*array_ref]),
        },
        contents => contents,
    };
    match contents {
        Some(PdfValue::Reference(object_ref)) => Ok(vec![*object_ref]),
        Some(PdfValue::Array(entries)) => entries
            .iter()
            .map(|entry| match entry {
                PdfValue::Reference(object_ref) => Ok(*object_ref),
                _ => Err(PdfError::Unsupported(
                    "direct content streams are not supported".to_string(),
                )),
            })
            .collect(),
        Some(PdfValue::Dictionary(_)) => Err(PdfError::Unsupported(
            "direct content streams are not supported".to_string(),
        )),
        Some(_) => Err(PdfError::Corrupt(
            "page Contents entry is not a reference or array".to_string(),
        )),
        None => Ok(Vec::new()),
    }
}

pub fn get_stream(file: &PdfFile, object_ref: ObjectRef) -> PdfResult<&crate::types::PdfStream> {
    match file.get_object(object_ref)? {
        PdfObject::Stream(stream) => Ok(stream),
        PdfObject::Value(_) => Err(PdfError::Corrupt(format!(
            "expected stream object at {} {}",
            object_ref.object_number, object_ref.generation
        ))),
    }
}
