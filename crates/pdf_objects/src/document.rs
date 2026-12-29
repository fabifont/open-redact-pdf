use std::collections::{BTreeMap, BTreeSet};

use pdf_graphics::{PageBox, Rect};

use crate::error::{PdfError, PdfResult};
use crate::limits::{
    ELEMENT_COST, OBJECT_COST, ResourceLimits, charge_values, dictionary_cost, whole_cost, within,
};
use crate::types::{ObjectRef, PdfDictionary, PdfFile, PdfObject, PdfValue, SharedDictionary};

#[derive(Debug, Clone)]
pub struct DocumentCatalog {
    pub catalog_ref: ObjectRef,
    pub pages_ref: ObjectRef,
}

#[derive(Debug, Clone)]
pub struct PageInfo {
    pub page_ref: ObjectRef,
    /// Shared by the pages that inherit or name the same dictionary.
    pub resources: SharedDictionary,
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

impl ParsedDocument {
    /// The memory the document takes, as [`Limit::Memory`] counts it. What
    /// works on the document holds this much before it begins.
    pub fn memory(&self) -> usize {
        let value = |value: &PdfValue| ELEMENT_COST + whole_cost(value);
        let objects = self.file.objects.values().map(|object| match object {
            PdfObject::Value(object) => OBJECT_COST + value(object),
            PdfObject::Stream(stream) => {
                OBJECT_COST
                    + dictionary_cost(&stream.dict)
                    + stream.data.len() / size_of::<PdfValue>()
            }
        });
        let mut resources = BTreeSet::new();
        let pages = self.pages.iter().map(|page| {
            let is_new = resources.insert(std::ptr::from_ref(&*page.resources));
            let shared = if is_new {
                dictionary_cost(&page.resources)
            } else {
                0
            };
            PAGE_COST + shared
        });
        (objects.sum::<usize>() + pages.sum::<usize>()) * size_of::<PdfValue>()
    }
}

pub fn build_document(file: PdfFile) -> PdfResult<ParsedDocument> {
    within(&ResourceLimits::default(), || build_within(file))
}

fn build_within(mut file: PdfFile) -> PdfResult<ParsedDocument> {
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

    let (mut pages, tree) = pages_below(&file, pages_ref)?;

    // An apply takes annotations out of the file, so what the document is made
    // of is none, whatever a page lists.
    let mut parts = tree.clone();
    parts.insert(root_ref);
    let mut add = |value: &PdfValue| {
        if let PdfValue::Reference(part) = value {
            parts.insert(*part);
        }
    };
    let catalog_entries = file.get_dictionary(root_ref)?;
    let named = CATALOG_PARTS.iter();
    named
        .filter_map(|key| catalog_entries.get(*key))
        .for_each(&mut add);
    for node in &tree {
        let entries = file.get_dictionary(*node)?;
        let keys = ["Resources", "Contents"].iter();
        keys.filter_map(|key| entries.get(*key)).for_each(&mut add);
    }
    for page in &mut pages {
        page.annotation_refs = annotation_refs(&mut file, page.page_ref)?;
        page.annotation_refs.retain(|entry| !parts.contains(entry));
    }

    Ok(ParsedDocument {
        file,
        catalog,
        pages,
    })
}

/// What the catalog is made of (ISO 32000-2 table 29). A program can name a
/// widget under a key of its own there, and that one is still an annotation.
const CATALOG_PARTS: &[&str] = &[
    "Pages",
    "PageLabels",
    "Names",
    "Dests",
    "ViewerPreferences",
    "Outlines",
    "Threads",
    "OpenAction",
    "AA",
    "URI",
    "AcroForm",
    "Metadata",
    "StructTreeRoot",
    "MarkInfo",
    "SpiderInfo",
    "OutputIntents",
    "PieceInfo",
    "OCProperties",
    "Perms",
    "Legal",
    "Requirements",
    "Collection",
    "DSS",
    "AF",
    "DPartRoot",
    "Extensions",
];

/// The pages below a node of the page tree, without their annotations, and all
/// nodes of the tree. This is how a document is opened, so whatever fails here
/// cannot be opened again.
pub fn pages_below(
    file: &PdfFile,
    pages_ref: ObjectRef,
) -> PdfResult<(Vec<PageInfo>, BTreeSet<ObjectRef>)> {
    let mut pages = Vec::new();
    let mut visited = BTreeSet::new();
    collect_pages(
        file,
        pages_ref,
        &mut pages,
        InheritedAttributes::default(),
        0,
        &mut visited,
        &mut Copies::default(),
    )?;
    Ok((pages, visited))
}

const MAX_PAGE_TREE_DEPTH: usize = 64;

/// A [`PageInfo`] in its list, which doubles as it grows, and the number of
/// its page in the set of those visited, in sizes of a value.
const PAGE_COST: usize = 16;

/// What the pages copy out of the file, paid for as the file's own values
/// are. Each page
/// has lists of its own, also where thousands of pages share one array, so
/// the size of the lists is that array's times the number of pages. Resources
/// are copied once for all the pages that share them: a generator that gives
/// every page one dictionary with all the images of the document would
/// otherwise make the size of the copies grow with the square of the pages.
#[derive(Default)]
struct Copies {
    /// The copies, by the address of the dictionary in the file. The file is
    /// borrowed while the pages are collected, so nothing there moves.
    resources: BTreeMap<*const PdfDictionary, SharedDictionary>,
}

impl Copies {
    fn resources(&mut self, dictionary: &PdfDictionary) -> PdfResult<SharedDictionary> {
        if let Some(copy) = self.resources.get(&std::ptr::from_ref(dictionary)) {
            return Ok(copy.clone());
        }
        charge_values(dictionary_cost(dictionary))?;
        let copy = SharedDictionary::from(dictionary.clone());
        self.resources
            .insert(std::ptr::from_ref(dictionary), copy.clone());
        Ok(copy)
    }
}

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
    copies: &mut Copies,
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
                collect_pages(file, kid_ref, output, inherited, depth + 1, visited, copies)?;
            }
        }
        Some("Page") => {
            let attributes = inherited.overridden_by(file, dictionary)?;
            let resources = attributes
                .resources
                .ok_or_else(|| PdfError::Corrupt("page is missing Resources".to_string()))?;
            let resources = copies.resources(resources)?;
            charge_values(PAGE_COST)?;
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

/// The pages of the page tree in their order. What is no page and no node of
/// the tree counts for nothing here.
pub fn page_refs(file: &PdfFile) -> Vec<ObjectRef> {
    let root = file.trailer.get("Root");
    let catalog = root.and_then(|root| file.resolve_dict(root).ok());
    let mut queue: Vec<&PdfValue> = catalog
        .and_then(|entries| entries.get("Pages"))
        .into_iter()
        .collect();
    let mut visited = BTreeSet::new();
    let mut pages = Vec::new();
    while let Some(node) = queue.pop() {
        let PdfValue::Reference(node_ref) = node else {
            continue;
        };
        let Ok(entries) = file.get_dictionary(*node_ref) else {
            continue;
        };
        if !visited.insert(*node_ref) {
            continue;
        }
        match entries.get("Type").and_then(PdfValue::as_name) {
            Some("Page") => pages.push(*node_ref),
            _ => {
                let kids = entries.get("Kids").and_then(|kids| file.resolve(kids).ok());
                queue.extend(
                    kids.and_then(PdfValue::as_array)
                        .into_iter()
                        .flatten()
                        .rev(),
                );
            }
        }
    }
    pages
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
    let (array_ref, entries) = match file.get_dictionary(page_ref)?.get("Annots") {
        Some(PdfValue::Array(entries)) => (None, entries),
        Some(PdfValue::Reference(array_ref)) => match file.get_value(*array_ref) {
            Ok(PdfValue::Array(entries)) => (Some(*array_ref), entries),
            _ => return Ok(Vec::new()),
        },
        _ => return Ok(Vec::new()),
    };
    charge_values(entries.len())?;
    let mut entries = entries.clone();

    let mut refs = Vec::with_capacity(entries.len());
    let mut moved = false;
    for entry in &mut entries {
        match entry {
            PdfValue::Reference(object_ref) => {
                let entries = match file.objects.get(object_ref) {
                    Some(PdfObject::Value(PdfValue::Dictionary(entries))) => entries,
                    Some(PdfObject::Stream(stream)) => &stream.dict,
                    _ => continue,
                };
                if is_annotation(entries) {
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

/// Whether a dictionary that `/Annots` lists is an annotation, or could be one
/// to some viewer. Without a place or a kind it is none: a wrong number there
/// can name the font or the resources of another page, which an apply must not
/// take out of the file.
pub fn is_annotation(entries: &PdfDictionary) -> bool {
    let name = |key: &str| entries.get(key).and_then(PdfValue::as_name);
    // An XObject has a kind as well.
    let is_drawn = matches!(name("Subtype"), None | Some("Form" | "Image"));
    let is_typed = matches!(name("Type"), None | Some("Annot"));
    entries.contains_key("Rect")
        || (entries.contains_key("Subtype") && is_typed && (!is_drawn || name("Type").is_some()))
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
        Some(PdfValue::Array(entries)) => {
            charge_values(entries.len())?;
            entries
                .iter()
                .map(|entry| match entry {
                    PdfValue::Reference(object_ref) => Ok(*object_ref),
                    _ => Err(PdfError::Unsupported(
                        "direct content streams are not supported".to_string(),
                    )),
                })
                .collect()
        }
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

#[cfg(test)]
mod tests {
    use super::{Copies, InheritedAttributes, PAGE_COST, collect_pages};
    use crate::limits::{ResourceLimits, within};
    use crate::parser::parse_pdf;
    use crate::types::PdfValue;

    /// Two pages that share one `/Resources` share one copy of it.
    #[test]
    fn what_pages_copy_is_paid_for() {
        let mut bytes = b"%PDF-1.4\n".to_vec();
        let mut rows = String::from("0 1\n0000000000 65535 f \n");
        for (number, body) in [
            (1, "<< /Type /Catalog /Pages 2 0 R >>"),
            (
                2,
                "<< /Type /Pages /Count 2 /Kids [3 0 R 4 0 R] /MediaBox [0 0 9 9] /Resources << /A 1 /B [2 3] >> >>",
            ),
            (3, "<< /Type /Page /Parent 2 0 R >>"),
            (
                4,
                "<< /Type /Page /Parent 2 0 R /Contents [1 0 R 1 0 R 1 0 R] >>",
            ),
        ] {
            rows.push_str(&format!("{number} 1\n{:010} 00000 n \n", bytes.len()));
            bytes.extend_from_slice(format!("{number} 0 obj\n{body}\nendobj\n").as_bytes());
        }
        let start = bytes.len();
        bytes.extend_from_slice(
            format!("xref\n{rows}trailer\n<< /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n")
                .as_bytes(),
        );
        let document = parse_pdf(&bytes).expect("parses");
        // The first key with a node of the tree and its value, the second key
        // with an array and two numbers in it, the three streams of the
        // second page, and the pages themselves.
        let pages = 2 * PAGE_COST;
        let cost = pages + (20 + 1 + 1) + (1 + 1 + 2 * (1 + 1)) + 3;
        for (left, accepted) in [(cost, true), (cost - 1, false)] {
            let limits = ResourceLimits {
                memory: (left * size_of::<PdfValue>()) as u64,
                ..ResourceLimits::default()
            };
            let result = within(&limits, || {
                collect_pages(
                    &document.file,
                    document.catalog.pages_ref,
                    &mut Vec::new(),
                    InheritedAttributes::default(),
                    0,
                    &mut Default::default(),
                    &mut Copies::default(),
                )
            });
            assert_eq!(result.is_ok(), accepted, "{left}");
        }
    }
}
