//! Detection of the signature-bearing structures of a document.
//!
//! This is the field-tree counterpart of the page-tree walk in
//! [`crate::document`]: it starts at the catalog, walks `/AcroForm
//! /Fields` down `/Kids` with `/FT` inherited through `/Parent`, and
//! reads the catalog's `/Perms` and `/DSS` on the side. It is read-only
//! and allocates nothing but the result.
//!
//! The scan answers one question the redaction pipeline has to ask
//! before it changes a byte: *does this document carry something a save
//! would invalidate?* A full-file rewrite renumbers objects and moves
//! every offset, so every `/ByteRange` a signature covers stops
//! describing the file it lives in. Detection therefore has to be
//! structural and geometry-independent: a signature with a zero-sized
//! widget, or with no widget at all, protects exactly as much as one
//! that draws a stamp.

use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeMap, BTreeSet};

use pdf_graphics::Rect;
use serde::{Deserialize, Serialize};

use crate::document::PageInfo;
use crate::error::{PdfError, PdfResult};
use crate::limits::{Limit, charge, spend};
use crate::types::{ObjectRef, PdfDictionary, PdfFile, PdfValue};

/// Maximum nesting accepted in the `/AcroForm` field tree, matching the
/// page tree's `MAX_PAGE_TREE_DEPTH`. A deeper tree is refused rather
/// than walked: no real document nests fields sixty-four deep, and the
/// cap bounds the recursion for a hostile one.
pub const MAX_FIELD_TREE_DEPTH: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SignatureKind {
    #[default]
    Approval,
    Certification,
    DocTimeStamp,
    UsageRights,
    /// `/V` present, but its `/ByteRange` or `/Contents` is a
    /// signing-in-progress reservation: nothing is protected.
    ///
    /// This is an affirmative shape, never a fallthrough for "not
    /// signed": it requires a `/Contents` that is absent or all-zero,
    /// so a real signature blob can never be labelled a reservation.
    Placeholder,
    /// `/FT /Sig` field carrying no `/V`.
    Unsigned,
}

/// One signature-bearing structure, with the object refs the strip pass
/// needs. Internal record; the facade projects a stable subset of it.
#[derive(Debug, Clone)]
pub struct SignatureEntry {
    /// `None` for a `/Perms`-only signature.
    pub field_ref: Option<ObjectRef>,
    pub parent_ref: Option<ObjectRef>,
    pub value_ref: Option<ObjectRef>,
    pub widget_refs: Vec<ObjectRef>,
    /// Fully-qualified `/T` chain.
    pub name: Option<String>,
    pub kind: SignatureKind,
    pub signed: bool,
    pub sub_filter: Option<String>,
    /// `/Reference` `/TransformParams` `/P`.
    pub doc_mdp_permissions: Option<i64>,
    pub page_index: Option<usize>,
    /// The widget's `/Rect` in **normalized page space**, the frame
    /// every other geometry this engine exposes uses (`GlyphInfo::bbox`,
    /// match quads, redaction targets), obtained by pushing the raw
    /// `/Rect` through the page's `normalized_transform`.
    ///
    /// `Some` only when `page_index` is `Some`: a widget no page lists
    /// in its `/Annots` has no page box to normalize against, and
    /// reporting its raw rectangle would put two coordinate systems in
    /// one field. Detection never depends on this: a signature with no
    /// widget, or one detached from the page tree, is detected exactly
    /// like a visible one.
    pub bbox: Option<Rect>,
}

#[derive(Debug, Clone, Default)]
pub struct SignatureScan {
    pub entries: Vec<SignatureEntry>,
    pub acroform_ref: Option<ObjectRef>,
    pub sig_flags: Option<i64>,
    pub has_xfa: bool,
    pub perms_doc_mdp: Option<ObjectRef>,
    pub perms_ur3: Option<ObjectRef>,
    pub dss_ref: Option<ObjectRef>,
}

impl SignatureScan {
    /// Entries a save would invalidate.
    pub fn signed_count(&self) -> usize {
        self.entries.iter().filter(|entry| entry.signed).count()
    }

    /// Signature fields that have never been signed. A placeholder is
    /// not counted here: it has a `/V`, it is simply a reservation.
    pub fn unsigned_field_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.kind == SignatureKind::Unsigned)
            .count()
    }

    /// The refusal predicate: at least one entry with `signed == true`.
    pub fn is_signed(&self) -> bool {
        self.entries.iter().any(|entry| entry.signed)
    }
}

/// Walks catalog `/AcroForm /Fields` recursively through `/Kids` with
/// `/FT` inherited from `/Parent`, plus catalog `/Perms` and `/DSS`.
/// Read-only. Depth-capped and cycle-guarded like `collect_pages`.
///
/// Leniency here deliberately differs from the optional-content gate,
/// which returns `Ok` on a catalog it cannot read. For signatures that
/// would be dangerous: a malformed form must never read as "no
/// signatures". So a `/Fields` that is not an array, a `/Kids` entry
/// that is not a reference, a cycle, and a tree past
/// [`MAX_FIELD_TREE_DEPTH`] are all [`PdfError::Corrupt`], and a field
/// reference that does not resolve propagates
/// [`PdfError::MissingObject`]. An *absent* `/AcroForm` or `/Fields`, on
/// the other hand, genuinely means there is no field tree, and scans
/// clean.
///
/// The exceptions are the evidence-only entries (`/SigFlags`, `/XFA`,
/// `/DSS`, and a widget's `/Rect`), which are read leniently and left
/// empty when unreadable. None of them can turn a signature into a
/// non-signature, so failing the whole scan on one would trade a real
/// answer for a malformed detail.
pub fn scan_signatures(file: &PdfFile, pages: &[PageInfo]) -> PdfResult<SignatureScan> {
    let mut scan = SignatureScan::default();

    let catalog_ref = match file.trailer.get("Root") {
        Some(PdfValue::Reference(object_ref)) => *object_ref,
        Some(_) => return Err(PdfError::Corrupt("Root is not a reference".to_string())),
        None => return Err(PdfError::Corrupt("trailer is missing Root".to_string())),
    };
    let catalog = file.get_dictionary(catalog_ref)?;

    // /Perms is read before the field walk because a signature named
    // there is what makes a field's /V a certification rather than an
    // approval, and because the entries it produces are only the ones
    // no field already covers.
    let permissions = read_permissions(file, catalog)?;
    scan.perms_doc_mdp = permissions.doc_mdp_ref;
    scan.perms_ur3 = permissions.ur3_ref;

    if let Some(acroform_value) = catalog.get("AcroForm") {
        if let PdfValue::Reference(object_ref) = acroform_value {
            scan.acroform_ref = Some(*object_ref);
        }
        let acroform = file.resolve_dict(acroform_value)?;
        scan.sig_flags = acroform
            .get("SigFlags")
            .and_then(|value| file.resolve(value).ok())
            .and_then(PdfValue::as_integer);
        scan.has_xfa = acroform.contains_key("XFA");

        if let Some(fields_value) = acroform.get("Fields") {
            let fields = file
                .resolve(fields_value)?
                .as_array()
                .ok_or_else(|| PdfError::Corrupt("AcroForm Fields is not an array".to_string()))?;
            let pages = WidgetPages {
                pages,
                page_at: OnceCell::new(),
            };
            let mut visited = BTreeSet::new();
            for field in fields {
                let field_ref = as_reference(field, "AcroForm Fields")?;
                walk_field(
                    file,
                    &pages,
                    &permissions,
                    FieldContext {
                        field_ref,
                        parent_ref: None,
                        inherited_ft: None,
                        name_prefix: None,
                        depth: 0,
                    },
                    &mut visited,
                    &mut scan.entries,
                )?;
            }
        }
    }

    append_permission_entries(file, &permissions, &mut scan)?;

    // Evidence only, and only recordable as a reference: a direct /DSS
    // dictionary has no ref for the strip pass to unlink and leaves
    // this `None`.
    if let Some(PdfValue::Reference(object_ref)) = catalog.get("DSS") {
        scan.dss_ref = Some(*object_ref);
    }

    Ok(scan)
}

/// What the catalog's `/Perms` names, resolved once.
struct Permissions<'a> {
    doc_mdp_ref: Option<ObjectRef>,
    doc_mdp: Option<&'a PdfDictionary>,
    ur3_ref: Option<ObjectRef>,
    ur3: Option<&'a PdfDictionary>,
    /// What each `/Reference` that is an object of its own says: any number
    /// of signatures can share one.
    transforms: RefCell<BTreeMap<ObjectRef, TransformInfo>>,
}

fn read_permissions<'a>(
    file: &'a PdfFile,
    catalog: &'a PdfDictionary,
) -> PdfResult<Permissions<'a>> {
    let mut permissions = Permissions {
        doc_mdp_ref: None,
        doc_mdp: None,
        ur3_ref: None,
        ur3: None,
        transforms: RefCell::default(),
    };
    let Some(perms_value) = catalog.get("Perms") else {
        return Ok(permissions);
    };
    // A /Perms that is not a dictionary hides whatever it names, so it
    // is corrupt rather than empty.
    let perms = file.resolve_dict(perms_value)?;

    if let Some(value) = perms.get("DocMDP") {
        if let PdfValue::Reference(object_ref) = value {
            permissions.doc_mdp_ref = Some(*object_ref);
        }
        permissions.doc_mdp = Some(file.resolve_dict(value)?);
    }
    if let Some(value) = perms.get("UR3") {
        if let PdfValue::Reference(object_ref) = value {
            permissions.ur3_ref = Some(*object_ref);
        }
        permissions.ur3 = Some(file.resolve_dict(value)?);
    }
    Ok(permissions)
}

/// Adds one entry per `/Perms` signature that no field already reported.
/// A certification signature is normally reachable both ways (the
/// field's `/V` and catalog `/Perms /DocMDP` name the same object), and
/// counting it twice would double every downstream number.
fn append_permission_entries(
    file: &PdfFile,
    permissions: &Permissions<'_>,
    scan: &mut SignatureScan,
) -> PdfResult<()> {
    for (value_ref, dictionary, kind) in [
        (
            permissions.doc_mdp_ref,
            permissions.doc_mdp,
            SignatureKind::Certification,
        ),
        (
            permissions.ur3_ref,
            permissions.ur3,
            SignatureKind::UsageRights,
        ),
    ] {
        let Some(dictionary) = dictionary else {
            continue;
        };
        let already_reported = value_ref.is_some_and(|value_ref| {
            scan.entries
                .iter()
                .any(|entry| entry.value_ref == Some(value_ref))
        });
        if already_reported {
            continue;
        }

        // D3 keys the /Perms half of the predicate on a /ByteRange being
        // present, so unlike a field's /V this path does not require a
        // /Contents: a permissions dictionary that names a range is
        // covering bytes.
        let state = classify_value(file, dictionary, false)?;
        let transform = read_transform(file, dictionary, permissions)?;
        scan.entries.push(SignatureEntry {
            field_ref: None,
            parent_ref: None,
            value_ref,
            widget_refs: Vec::new(),
            name: None,
            kind: if state == ValueState::Reservation {
                SignatureKind::Placeholder
            } else {
                kind
            },
            signed: state == ValueState::Signed,
            sub_filter: sub_filter(file, dictionary),
            doc_mdp_permissions: transform.permissions,
            page_index: None,
            bbox: None,
        });
    }
    Ok(())
}

/// The walk state for one field-tree node, kept in a struct so the
/// recursion stays under the argument-count lint without an allow.
struct FieldContext<'a> {
    field_ref: ObjectRef,
    parent_ref: Option<ObjectRef>,
    inherited_ft: Option<&'a str>,
    name_prefix: Option<&'a str>,
    depth: usize,
}

fn walk_field<'a>(
    file: &'a PdfFile,
    pages: &WidgetPages<'_>,
    permissions: &Permissions<'_>,
    context: FieldContext<'a>,
    visited: &mut BTreeSet<ObjectRef>,
    output: &mut Vec<SignatureEntry>,
) -> PdfResult<()> {
    if context.depth > MAX_FIELD_TREE_DEPTH {
        return Err(PdfError::Corrupt(
            "field tree exceeds maximum depth".to_string(),
        ));
    }
    // Shared with every top-level /Fields entry and never popped, like
    // `collect_pages`'s, so a diamond or a kid also listed flat in
    // /Fields lands here too. The message says so, because a reader
    // debugging one of those is not looking for a cycle.
    if !visited.insert(context.field_ref) {
        return Err(PdfError::Corrupt(
            "cycle detected in field tree: a field is reachable twice".to_string(),
        ));
    }
    charge(Limit::Steps, 1)?;
    let dictionary = file.get_dictionary(context.field_ref)?;

    // ISO 32000-1 § 12.7.3.1: /FT is inheritable, so a terminal
    // signature field may carry none of its own.
    let effective_ft = dictionary
        .get("FT")
        .and_then(|value| file.resolve(value).ok())
        .and_then(PdfValue::as_name)
        .or(context.inherited_ft);

    let own_name = dictionary
        .get("T")
        .and_then(|value| file.resolve(value).ok())
        .and_then(|value| match value {
            PdfValue::String(string) => Some(string),
            _ => None,
        });
    // Every field below has all of it once more. A byte becomes three where
    // it is no UTF-8.
    let length =
        context.name_prefix.map_or(0, str::len) + own_name.map_or(0, |name| 3 * name.0.len());
    charge(Limit::Memory, length)?;
    let own_name = own_name.map(|name| name.to_lossy_string());
    let qualified_name = match (context.name_prefix, own_name) {
        (Some(prefix), Some(own)) => Some([prefix, ".", &own].concat()),
        (None, own @ Some(_)) => own,
        (Some(prefix), None) => Some(prefix.to_string()),
        (None, None) => None,
    };

    // ISO 32000-1 § 12.5.6.19: a kid that is only a widget belongs to
    // this field; a kid that carries its own /T, /FT or /Kids is a
    // field in its own right.
    let mut widget_refs = Vec::new();
    let mut child_fields = Vec::new();
    if let Some(kids_value) = dictionary.get("Kids") {
        let kids = file
            .resolve(kids_value)?
            .as_array()
            .ok_or_else(|| PdfError::Corrupt("field Kids is not an array".to_string()))?;
        charge(Limit::Steps, kids.len())?;
        for kid in kids {
            let kid_ref = as_reference(kid, "field Kids")?;
            if is_widget_only(file, file.get_dictionary(kid_ref)?) {
                widget_refs.push(kid_ref);
            } else {
                child_fields.push(kid_ref);
            }
        }
    }

    for child_ref in &child_fields {
        walk_field(
            file,
            pages,
            permissions,
            FieldContext {
                field_ref: *child_ref,
                parent_ref: Some(context.field_ref),
                inherited_ft: effective_ft,
                name_prefix: qualified_name.as_deref(),
                depth: context.depth + 1,
            },
            visited,
            output,
        )?;
    }

    // An interior node is normally just an inheritance carrier, but one
    // that carries its own /V is a signature the walk would otherwise
    // drop, and dropping it would read as "not signed".
    let is_signature_field =
        effective_ft == Some("Sig") && (child_fields.is_empty() || dictionary.contains_key("V"));
    if !is_signature_field {
        return Ok(());
    }
    if widget_refs.is_empty() && is_own_widget(file, dictionary) {
        widget_refs.push(context.field_ref);
    }

    // A /V of null is the PDF way of writing "no value" (ISO 32000-1
    // § 7.3.9 makes a null-valued entry equivalent to an absent one);
    // anything else that is not a dictionary is a contradiction and
    // fails explicitly.
    let (value_ref, value) = match dictionary.get("V") {
        None => (None, None),
        Some(entry) => {
            let value_ref = match entry {
                PdfValue::Reference(object_ref) => Some(*object_ref),
                _ => None,
            };
            match file.resolve(entry)? {
                PdfValue::Dictionary(value) => (value_ref, Some(value)),
                PdfValue::Null => (None, None),
                _ => {
                    return Err(PdfError::Corrupt(
                        "signature field V is not a dictionary".to_string(),
                    ));
                }
            }
        }
    };

    let (kind, signed, sub_filter, doc_mdp_permissions) = match value {
        None => (SignatureKind::Unsigned, false, None, None),
        Some(value) => {
            let state = classify_value(file, value, true)?;
            let transform = read_transform(file, value, permissions)?;
            let kind = if state == ValueState::Reservation {
                SignatureKind::Placeholder
            } else {
                signature_kind(file, value, value_ref, &transform, permissions)
            };
            (
                kind,
                state == ValueState::Signed,
                sub_filter(file, value),
                transform.permissions,
            )
        }
    };

    let (page_index, bbox) = pages.locate(file, &widget_refs);
    output.push(SignatureEntry {
        field_ref: Some(context.field_ref),
        parent_ref: context.parent_ref,
        value_ref,
        widget_refs,
        name: qualified_name,
        kind,
        signed,
        sub_filter,
        doc_mdp_permissions,
        page_index,
        bbox,
    });
    Ok(())
}

fn is_widget_only(file: &PdfFile, dictionary: &PdfDictionary) -> bool {
    is_widget_subtype(file, dictionary)
        && !dictionary.contains_key("T")
        && !dictionary.contains_key("FT")
        && !dictionary.contains_key("Kids")
}

/// True for the merged shape: the field dictionary is its own widget.
fn is_own_widget(file: &PdfFile, dictionary: &PdfDictionary) -> bool {
    is_widget_subtype(file, dictionary) || dictionary.contains_key("Rect")
}

fn is_widget_subtype(file: &PdfFile, dictionary: &PdfDictionary) -> bool {
    name_entry(file, dictionary, "Subtype") == Some("Widget")
}

/// Reads a name entry through one indirect step, so an indirect
/// `/Subtype` or `/Type` reads the same as a direct one.
fn name_entry<'a>(file: &'a PdfFile, dictionary: &'a PdfDictionary, key: &str) -> Option<&'a str> {
    dictionary
        .get(key)
        .and_then(|value| file.resolve(value).ok())
        .and_then(PdfValue::as_name)
}

fn as_reference(value: &PdfValue, what: &str) -> PdfResult<ObjectRef> {
    match value {
        PdfValue::Reference(object_ref) => Ok(*object_ref),
        _ => Err(PdfError::Corrupt(format!(
            "{what} entry is not an object reference"
        ))),
    }
}

/// The name of the format. Any number of fields can share one that is as long
/// as a name can be, so only its beginning is taken.
fn sub_filter(file: &PdfFile, signature: &PdfDictionary) -> Option<String> {
    signature
        .get("SubFilter")
        .and_then(|value| file.resolve(value).ok())
        .and_then(PdfValue::as_name)
        .map(|name| name.chars().take(100).collect())
}

/// What a signature dictionary's `/Reference` array declares about it.
#[derive(Clone, Copy, Default)]
struct TransformInfo {
    doc_mdp: bool,
    usage_rights: bool,
    /// `/DocMDP` `/TransformParams` `/P`: 1, 2 or 3.
    permissions: Option<i64>,
}

fn read_transform(
    file: &PdfFile,
    signature: &PdfDictionary,
    permissions: &Permissions<'_>,
) -> PdfResult<TransformInfo> {
    let Some(value) = signature.get("Reference") else {
        return Ok(TransformInfo::default());
    };
    let PdfValue::Reference(object_ref) = value else {
        return read_references(file, value);
    };
    let known = permissions.transforms.borrow().get(object_ref).copied();
    if let Some(info) = known {
        return Ok(info);
    }
    let info = read_references(file, value)?;
    permissions
        .transforms
        .borrow_mut()
        .insert(*object_ref, info);
    Ok(info)
}

fn read_references(file: &PdfFile, value: &PdfValue) -> PdfResult<TransformInfo> {
    let mut info = TransformInfo::default();
    let Some(entries) = file.resolve(value)?.as_array() else {
        return Ok(info);
    };
    charge(Limit::Steps, entries.len())?;
    for entry in entries {
        let Ok(entry) = file.resolve_dict(entry) else {
            continue;
        };
        let method = entry
            .get("TransformMethod")
            .and_then(|value| file.resolve(value).ok())
            .and_then(PdfValue::as_name);
        match method {
            Some("DocMDP") => {
                info.doc_mdp = true;
                info.permissions = entry
                    .get("TransformParams")
                    .and_then(|value| file.resolve_dict(value).ok())
                    .and_then(|params| params.get("P"))
                    .and_then(|value| file.resolve(value).ok())
                    .and_then(PdfValue::as_integer);
            }
            Some("UR") | Some("UR3") => info.usage_rights = true,
            _ => {}
        }
    }
    Ok(info)
}

fn signature_kind(
    file: &PdfFile,
    signature: &PdfDictionary,
    value_ref: Option<ObjectRef>,
    transform: &TransformInfo,
    permissions: &Permissions<'_>,
) -> SignatureKind {
    let is_timestamp = name_entry(file, signature, "Type") == Some("DocTimeStamp")
        || name_entry(file, signature, "SubFilter") == Some("ETSI.RFC3161");
    let named_by = |perms_ref: Option<ObjectRef>| {
        value_ref.is_some() && perms_ref.is_some() && perms_ref == value_ref
    };

    if is_timestamp {
        SignatureKind::DocTimeStamp
    } else if transform.doc_mdp || named_by(permissions.doc_mdp_ref) {
        SignatureKind::Certification
    } else if transform.usage_rights || named_by(permissions.ur3_ref) {
        SignatureKind::UsageRights
    } else {
        SignatureKind::Approval
    }
}

/// What a signature dictionary is, once its `/ByteRange` and
/// `/Contents` have been read together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ValueState {
    /// Covers bytes, or claims a signature and contradicts itself.
    /// Either way a save destroys something, so this is what the
    /// refusal predicate counts.
    Signed,
    /// D4's signing-in-progress reservation: no blob and no coverage.
    Reservation,
    /// Neither: a coverage map with no blob under it. Not signed,
    /// because D3 asks a field's `/V` for a present `/Contents`, but
    /// not a reservation either, so it keeps its real kind and reports
    /// `signed: false` rather than hiding as a placeholder.
    Unverifiable,
}

/// D3 and D4 in one place, plus the two shapes neither of them named.
/// `require_contents` is true for a field's `/V`, where the predicate
/// asks for a present, non-zero `/Contents`, and false for a `/Perms`
/// entry, where D3 makes a `/ByteRange` the whole test.
///
/// | `/ByteRange` \ `/Contents` | present, non-zero | all-zero | absent |
/// |---|---|---|---|
/// | malformed | signed | signed | signed |
/// | all-zero | signed | reservation | reservation |
/// | well-formed | signed | reservation | unverifiable / signed |
/// | absent | signed | reservation | reservation |
///
/// The whole first column is signed: a present, non-zero `/Contents` is
/// a real PKCS#7 blob, affirmative evidence of a signature, and a
/// `/ByteRange` that is missing or self-contradicting beside it is the
/// same "claims to be signed and contradicts itself" case D4 already
/// refuses. Only the two right-hand columns can be a reservation, so a
/// blob is never labelled one. The single cell that depends on
/// `require_contents` is well-formed range with no `/Contents`: signed
/// on the `/Perms` path, unverifiable on a field's `/V`.
fn classify_value(
    file: &PdfFile,
    signature: &PdfDictionary,
    require_contents: bool,
) -> PdfResult<ValueState> {
    let range = byte_range_state(file, signature)?;
    let contents = contents_state(file, signature);
    Ok(match (range, contents) {
        (ByteRangeState::Malformed, _) | (_, ContentsState::Present) => ValueState::Signed,
        (ByteRangeState::WellFormed, ContentsState::Absent) => {
            if require_contents {
                ValueState::Unverifiable
            } else {
                ValueState::Signed
            }
        }
        _ => ValueState::Reservation,
    })
}

enum ByteRangeState {
    Absent,
    AllZero,
    WellFormed,
    Malformed,
}

/// Well formed is exactly four non-negative integers with `b > 0` and
/// `c > b`. The obvious fifth check, `c + d <= filesize`, is not
/// implementable here: [`PdfFile`] keeps objects, not the bytes they
/// were parsed from.
fn byte_range_state(file: &PdfFile, signature: &PdfDictionary) -> PdfResult<ByteRangeState> {
    let Some(value) = signature.get("ByteRange") else {
        return Ok(ByteRangeState::Absent);
    };
    let Some(entries) = file.resolve(value)?.as_array() else {
        return Ok(ByteRangeState::Malformed);
    };
    if entries.len() != 4 {
        return Ok(ByteRangeState::Malformed);
    }
    let numbers: Option<Vec<i64>> = entries
        .iter()
        .map(|entry| file.resolve(entry).ok().and_then(PdfValue::as_integer))
        .collect();
    let Some(numbers) = numbers else {
        return Ok(ByteRangeState::Malformed);
    };
    // Checked before the well-formedness test, which an all-zero
    // reservation also fails: the two mean different things.
    if numbers.iter().all(|number| *number == 0) {
        return Ok(ByteRangeState::AllZero);
    }
    if numbers.iter().any(|number| *number < 0) {
        return Ok(ByteRangeState::Malformed);
    }
    if numbers[1] > 0 && numbers[2] > numbers[1] {
        Ok(ByteRangeState::WellFormed)
    } else {
        Ok(ByteRangeState::Malformed)
    }
}

enum ContentsState {
    Absent,
    AllZero,
    Present,
}

/// A `/Contents` that is not a string carries no signature blob, so it
/// reads as absent and the `/ByteRange` decides. An empty string reads
/// as all-zero, since `all` is vacuously true on no bytes and an empty
/// blob protects exactly as much as a zeroed one.
fn contents_state(file: &PdfFile, signature: &PdfDictionary) -> ContentsState {
    match signature
        .get("Contents")
        .and_then(|value| file.resolve(value).ok())
    {
        Some(PdfValue::String(string)) => {
            if string.0.iter().all(|byte| *byte == 0) {
                ContentsState::AllZero
            } else {
                ContentsState::Present
            }
        }
        _ => ContentsState::Absent,
    }
}

/// The pages by the annotations they list, put together when the first
/// signature asks: a form can have as many fields as a page has annotations.
struct WidgetPages<'a> {
    pages: &'a [PageInfo],
    page_at: OnceCell<BTreeMap<ObjectRef, usize>>,
}

impl WidgetPages<'_> {
    /// Matches the field's widgets against the page annotation lists. The
    /// first widget that appears on a page decides both the page and the
    /// box, and its `/Rect` is normalized into that page's space so the
    /// result shares the frame with every other geometry the engine
    /// exposes. A widget no page lists has no page box to normalize
    /// against, so it reports neither (see [`SignatureEntry::bbox`]).
    fn locate(&self, file: &PdfFile, widget_refs: &[ObjectRef]) -> (Option<usize>, Option<Rect>) {
        let page_at = self.page_at.get_or_init(|| {
            let mut page_at = BTreeMap::new();
            for (index, page) in self.pages.iter().enumerate() {
                // The call fails when they are used up, whatever this finds.
                if !spend(page.annotation_refs.len()) {
                    break;
                }
                for annotation in &page.annotation_refs {
                    page_at.entry(*annotation).or_insert(index);
                }
            }
            page_at
        });
        let mut widgets = widget_refs.iter();
        let found = widgets.find_map(|widget| Some((*widget, *page_at.get(widget)?)));
        let Some((widget_ref, index)) = found else {
            return (None, None);
        };
        let to_page = self.pages[index].page_box.normalized_transform();
        let bbox = widget_rect(file, widget_ref).map(|rect| to_page.transform_rect(rect));
        (Some(index), bbox)
    }
}

/// Reads a widget's raw `/Rect`. This does not reuse
/// `document::parse_rect` on purpose: that one errors on a malformed
/// box, and geometry must never fail a scan whose answer does not
/// depend on it.
fn widget_rect(file: &PdfFile, widget_ref: ObjectRef) -> Option<Rect> {
    let entries = file
        .get_dictionary(widget_ref)
        .ok()?
        .get("Rect")
        .and_then(|value| file.resolve(value).ok())?
        .as_array()?;
    if entries.len() != 4 {
        return None;
    }
    let mut numbers = [0.0f64; 4];
    for (slot, entry) in numbers.iter_mut().zip(entries) {
        *slot = file.resolve(entry).ok()?.as_number()?;
    }
    Some(
        Rect {
            x: numbers[0],
            y: numbers[1],
            width: numbers[2] - numbers[0],
            height: numbers[3] - numbers[1],
        }
        .normalize(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{PdfObject, PdfString, XrefForm};
    use pdf_graphics::PageBox;
    use std::collections::BTreeMap;

    fn name(value: &str) -> PdfValue {
        PdfValue::Name(value.to_string())
    }

    fn text(value: &str) -> PdfValue {
        PdfValue::String(PdfString(value.as_bytes().to_vec()))
    }

    fn reference(number: u32) -> PdfValue {
        PdfValue::Reference(ObjectRef::new(number, 0))
    }

    fn references(numbers: &[u32]) -> PdfValue {
        PdfValue::Array(numbers.iter().copied().map(reference).collect())
    }

    fn integers(values: &[i64]) -> PdfValue {
        PdfValue::Array(values.iter().copied().map(PdfValue::Integer).collect())
    }

    fn dictionary(entries: Vec<(&str, PdfValue)>) -> PdfDictionary {
        entries
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect()
    }

    fn dict_value(entries: Vec<(&str, PdfValue)>) -> PdfValue {
        PdfValue::Dictionary(dictionary(entries))
    }

    /// A file whose trailer names object 1 as its catalog. Every object
    /// is a plain value at generation 0, which is all the scan reads:
    /// nothing in the field tree is a stream.
    fn build_file(objects: Vec<(u32, PdfValue)>) -> PdfFile {
        let mut map = BTreeMap::new();
        let mut max_object_number = 0;
        for (number, value) in objects {
            max_object_number = max_object_number.max(number);
            map.insert(ObjectRef::new(number, 0), PdfObject::Value(value));
        }
        PdfFile {
            version: "1.7".to_string(),
            objects: map.into(),
            trailer: dictionary(vec![("Root", reference(1))]),
            max_object_number,
            xref_form: XrefForm::Classic,
        }
    }

    /// Catalog with an `/AcroForm` naming the given field objects.
    fn acroform_catalog(
        fields: &[u32],
        acroform_extra: Vec<(&str, PdfValue)>,
        catalog_extra: Vec<(&str, PdfValue)>,
    ) -> PdfValue {
        let mut acroform = vec![
            ("Fields", references(fields)),
            ("SigFlags", PdfValue::Integer(3)),
        ];
        acroform.extend(acroform_extra);
        let mut catalog = vec![
            ("Type", name("Catalog")),
            ("Pages", reference(2)),
            ("AcroForm", dict_value(acroform)),
        ];
        catalog.extend(catalog_extra);
        dict_value(catalog)
    }

    /// Catalog with no form at all: the shape a `/Perms`-only signature
    /// and an unsigned document share.
    fn plain_catalog(catalog_extra: Vec<(&str, PdfValue)>) -> PdfValue {
        let mut catalog = vec![("Type", name("Catalog")), ("Pages", reference(2))];
        catalog.extend(catalog_extra);
        dict_value(catalog)
    }

    /// A signature dictionary in the corpus fixtures' shape: a
    /// well-formed `/ByteRange` (four non-negative integers, `b > 0`,
    /// `c > b`) and a non-zero `/Contents`. No cryptography: the scan
    /// reads structure and never the blob.
    fn signature_dictionary(extra: Vec<(&str, PdfValue)>) -> PdfValue {
        let mut entries = vec![
            ("Type", name("Sig")),
            ("Filter", name("Adobe.PPKLite")),
            ("SubFilter", name("adbe.pkcs7.detached")),
            ("ByteRange", integers(&[0, 1234, 5678, 910])),
            ("Contents", PdfValue::String(PdfString(vec![0xAB; 64]))),
        ];
        entries.extend(extra);
        dict_value(entries)
    }

    /// The merged shape: one dictionary that is both the signature field
    /// and its widget annotation, with `/V` at object 7.
    fn merged_signature_field(extra: Vec<(&str, PdfValue)>) -> PdfValue {
        let mut entries = vec![
            ("Type", name("Annot")),
            ("Subtype", name("Widget")),
            ("FT", name("Sig")),
            ("T", text("Signature1")),
            ("V", reference(7)),
            ("Rect", integers(&[100, 700, 300, 740])),
            ("P", reference(3)),
        ];
        entries.extend(extra);
        dict_value(entries)
    }

    /// A `/SigRef` array carrying one transform method, and its `/P`
    /// when the method is `/DocMDP`.
    fn transform_reference(method: &str, permissions: Option<i64>) -> PdfValue {
        let mut params = vec![("Type", name("TransformParams")), ("V", name("1.2"))];
        if let Some(permissions) = permissions {
            params.push(("P", PdfValue::Integer(permissions)));
        }
        PdfValue::Array(vec![dict_value(vec![
            ("Type", name("SigRef")),
            ("TransformMethod", name(method)),
            ("TransformParams", dict_value(params)),
        ])])
    }

    /// A signature dictionary with a caller-chosen `/ByteRange` and no
    /// `/Contents` at all, which is what separates "the range decides"
    /// from "the blob decides".
    fn signature_without_contents(byte_range: PdfValue) -> PdfValue {
        signature_with(Some(byte_range), None)
    }

    /// A signature dictionary carrying whichever of the two keys the
    /// caller supplies, so a test can build any cell of the
    /// `/ByteRange` by `/Contents` table, including the cells where one
    /// or both are missing.
    fn signature_with(byte_range: Option<PdfValue>, contents: Option<PdfValue>) -> PdfValue {
        let mut signature = dictionary(vec![
            ("Type", name("Sig")),
            ("SubFilter", name("adbe.pkcs7.detached")),
        ]);
        if let Some(byte_range) = byte_range {
            signature.insert("ByteRange".to_string(), byte_range);
        }
        if let Some(contents) = contents {
            signature.insert("Contents".to_string(), contents);
        }
        PdfValue::Dictionary(signature)
    }

    /// The four `/ByteRange` shapes, in the row order of the table in
    /// `classify_value`'s doc comment.
    fn matrix_ranges() -> [(&'static str, Option<PdfValue>); 4] {
        [
            ("malformed", Some(integers(&[0, 100, 50, 10]))),
            ("all-zero", Some(integers(&[0, 0, 0, 0]))),
            ("well-formed", Some(integers(&[0, 1234, 5678, 910]))),
            ("absent", None),
        ]
    }

    /// The three `/Contents` shapes, in that table's column order.
    fn matrix_contents() -> [(&'static str, Option<PdfValue>); 3] {
        [
            (
                "a real blob",
                Some(PdfValue::String(PdfString(vec![0xAB; 64]))),
            ),
            (
                "an all-zero",
                Some(PdfValue::String(PdfString(vec![0x00; 64]))),
            ),
            ("no", None),
        ]
    }

    /// Table cells: the `(signed, kind)` pair each combination must
    /// produce. `RESERVATION` and `UNVERIFIABLE_*` are both unsigned and
    /// differ only in the label, which is the distinction finding 2 is
    /// about: a placeholder is an affirmative shape, not the residue of
    /// "not signed".
    const SIGNED_APPROVAL: (bool, SignatureKind) = (true, SignatureKind::Approval);
    const UNVERIFIABLE_APPROVAL: (bool, SignatureKind) = (false, SignatureKind::Approval);
    const SIGNED_USAGE_RIGHTS: (bool, SignatureKind) = (true, SignatureKind::UsageRights);
    const RESERVATION: (bool, SignatureKind) = (false, SignatureKind::Placeholder);

    /// The page-side half of `page_index`: a `PageInfo` whose
    /// `annotation_refs` name the given widget objects.
    fn page_with_annotations(page_number: u32, annotations: &[u32]) -> PageInfo {
        page_with_box(
            page_number,
            annotations,
            Rect {
                x: 0.0,
                y: 0.0,
                width: 612.0,
                height: 792.0,
            },
        )
    }

    /// The same, with a caller-chosen page box, so a test can tell a
    /// normalized rectangle from a raw one.
    fn page_with_box(page_number: u32, annotations: &[u32], media_box: Rect) -> PageInfo {
        PageInfo {
            page_ref: ObjectRef::new(page_number, 0),
            resources: Default::default(),
            page_box: PageBox {
                media_box,
                crop_box: media_box,
                rotate: 0,
                user_unit: 1.0,
            },
            content_refs: Vec::new(),
            annotation_refs: annotations
                .iter()
                .copied()
                .map(|number| ObjectRef::new(number, 0))
                .collect(),
        }
    }

    fn only_entry(scan: &SignatureScan) -> &SignatureEntry {
        assert_eq!(
            scan.entries.len(),
            1,
            "expected exactly one entry, got {:?}",
            scan.entries
        );
        &scan.entries[0]
    }

    // --- 1. the merged field/widget shape ---

    #[test]
    fn merged_field_and_widget_scans_as_a_signed_approval() {
        let file = build_file(vec![
            (1, acroform_catalog(&[6], vec![], vec![])),
            (6, merged_signature_field(vec![])),
            (7, signature_dictionary(vec![])),
        ]);
        let pages = [page_with_annotations(3, &[6])];

        let scan = scan_signatures(&file, &pages).expect("the merged shape should scan");

        let entry = only_entry(&scan);
        assert_eq!(entry.kind, SignatureKind::Approval);
        assert!(
            entry.signed,
            "a well-formed /ByteRange with non-zero /Contents is signed"
        );
        assert_eq!(entry.name.as_deref(), Some("Signature1"));
        assert_eq!(entry.field_ref, Some(ObjectRef::new(6, 0)));
        assert_eq!(entry.parent_ref, None);
        assert_eq!(entry.value_ref, Some(ObjectRef::new(7, 0)));
        assert_eq!(entry.widget_refs, vec![ObjectRef::new(6, 0)]);
        assert_eq!(entry.sub_filter.as_deref(), Some("adbe.pkcs7.detached"));
        assert_eq!(entry.page_index, Some(0));
        let bbox = entry.bbox.expect("the merged widget carries a /Rect");
        assert!(
            (bbox.x - 100.0).abs() < 1e-9
                && (bbox.y - 700.0).abs() < 1e-9
                && (bbox.width - 200.0).abs() < 1e-9
                && (bbox.height - 40.0).abs() < 1e-9,
            "bbox should be the widget /Rect, got {bbox:?}"
        );
        assert_eq!(scan.sig_flags, Some(3));
        assert_eq!(scan.acroform_ref, None, "a direct /AcroForm has no ref");
        assert!(scan.is_signed());
        assert_eq!(scan.signed_count(), 1);
        assert_eq!(scan.unsigned_field_count(), 0);
    }

    // --- 2. the split field/widget shape ---

    #[test]
    fn split_field_with_a_widget_kid_yields_one_entry() {
        let file = build_file(vec![
            (1, acroform_catalog(&[6], vec![], vec![])),
            (
                6,
                dict_value(vec![
                    ("FT", name("Sig")),
                    ("T", text("Signature1")),
                    ("V", reference(7)),
                    ("Kids", references(&[9])),
                ]),
            ),
            (7, signature_dictionary(vec![])),
            (
                9,
                dict_value(vec![
                    ("Type", name("Annot")),
                    ("Subtype", name("Widget")),
                    ("Parent", reference(6)),
                    ("Rect", integers(&[100, 700, 300, 740])),
                ]),
            ),
        ]);
        let pages = [page_with_annotations(3, &[9])];

        let scan = scan_signatures(&file, &pages).expect("the split shape should scan");

        let entry = only_entry(&scan);
        assert!(entry.signed);
        assert_eq!(entry.field_ref, Some(ObjectRef::new(6, 0)));
        assert_eq!(
            entry.widget_refs,
            vec![ObjectRef::new(9, 0)],
            "the widget kid is the field's widget, not a second field"
        );
        assert_eq!(entry.name.as_deref(), Some("Signature1"));
        assert_eq!(entry.page_index, Some(0));
        assert!(entry.bbox.is_some(), "the widget kid carries the /Rect");
    }

    // --- 3. a nested tree with an inherited /FT ---

    #[test]
    fn nested_field_inherits_ft_and_joins_the_name_chain() {
        let file = build_file(vec![
            (1, acroform_catalog(&[6], vec![], vec![])),
            (
                6,
                dict_value(vec![
                    ("FT", name("Sig")),
                    ("T", text("Sigs")),
                    ("Kids", references(&[8])),
                ]),
            ),
            (7, signature_dictionary(vec![])),
            (
                8,
                dict_value(vec![
                    ("Type", name("Annot")),
                    ("Subtype", name("Widget")),
                    ("T", text("Alice")),
                    ("Parent", reference(6)),
                    ("V", reference(7)),
                    ("Rect", integers(&[100, 700, 300, 740])),
                ]),
            ),
        ]);

        let scan = scan_signatures(&file, &[]).expect("the nested shape should scan");

        let entry = only_entry(&scan);
        assert!(
            entry.signed,
            "the terminal field inherits /FT /Sig from its parent"
        );
        assert_eq!(entry.name.as_deref(), Some("Sigs.Alice"));
        assert_eq!(entry.field_ref, Some(ObjectRef::new(8, 0)));
        assert_eq!(entry.parent_ref, Some(ObjectRef::new(6, 0)));
        assert_eq!(entry.page_index, None, "no pages were supplied to match");
    }

    // --- 4. an invisible widget ---

    #[test]
    fn zero_sized_widget_rect_still_detects_the_signature() {
        let file = build_file(vec![
            (1, acroform_catalog(&[6], vec![], vec![])),
            (
                6,
                merged_signature_field(vec![("Rect", integers(&[0, 0, 0, 0]))]),
            ),
            (7, signature_dictionary(vec![])),
        ]);
        let pages = [page_with_annotations(3, &[6])];

        let scan = scan_signatures(&file, &pages).expect("an invisible widget should scan");

        let entry = only_entry(&scan);
        assert!(
            entry.signed,
            "detection is field-tree driven, so geometry cannot suppress it"
        );
        assert_eq!(entry.page_index, Some(0));
        let bbox = entry.bbox.expect("a degenerate /Rect is still a /Rect");
        assert!(
            bbox.width == 0.0 && bbox.height == 0.0,
            "the bbox should be degenerate, got {bbox:?}"
        );
    }

    // --- 5. a field that was never signed ---

    #[test]
    fn sig_field_without_a_value_is_unsigned() {
        let file = build_file(vec![
            (
                1,
                acroform_catalog(&[6], vec![("SigFlags", PdfValue::Integer(1))], vec![]),
            ),
            (
                6,
                dict_value(vec![
                    ("Type", name("Annot")),
                    ("Subtype", name("Widget")),
                    ("FT", name("Sig")),
                    ("T", text("Signature1")),
                    ("Rect", integers(&[100, 700, 300, 740])),
                ]),
            ),
        ]);

        let scan = scan_signatures(&file, &[]).expect("an unsigned field should scan");

        let entry = only_entry(&scan);
        assert_eq!(entry.kind, SignatureKind::Unsigned);
        assert!(!entry.signed);
        assert_eq!(entry.value_ref, None);
        assert!(
            !scan.is_signed(),
            "an empty signature field protects nothing"
        );
        assert_eq!(scan.unsigned_field_count(), 1);
        assert_eq!(scan.signed_count(), 0);
        assert_eq!(scan.sig_flags, Some(1));
    }

    // --- 6. a signing-in-progress reservation ---

    #[test]
    fn all_zero_byte_range_and_contents_is_a_placeholder() {
        let file = build_file(vec![
            (1, acroform_catalog(&[6], vec![], vec![])),
            (6, merged_signature_field(vec![])),
            (
                7,
                signature_dictionary(vec![
                    ("ByteRange", integers(&[0, 0, 0, 0])),
                    ("Contents", PdfValue::String(PdfString(vec![0x00; 64]))),
                ]),
            ),
        ]);

        let scan = scan_signatures(&file, &[]).expect("a placeholder should scan");

        let entry = only_entry(&scan);
        assert_eq!(entry.kind, SignatureKind::Placeholder);
        assert!(
            !entry.signed,
            "a reservation covers no bytes, so refusing on it is a false positive"
        );
        assert_eq!(
            entry.value_ref,
            Some(ObjectRef::new(7, 0)),
            "the reservation dictionary is still reported"
        );
        assert!(!scan.is_signed());
        assert_eq!(
            scan.unsigned_field_count(),
            0,
            "a placeholder has a /V, so it is not an unsigned field"
        );
    }

    // --- 7. a /ByteRange with the wrong arity ---

    #[test]
    fn byte_range_with_three_entries_counts_as_signed() {
        let file = build_file(vec![
            (1, acroform_catalog(&[6], vec![], vec![])),
            (6, merged_signature_field(vec![])),
            (
                7,
                signature_dictionary(vec![("ByteRange", integers(&[0, 1234, 5678]))]),
            ),
        ]);

        let scan = scan_signatures(&file, &[]).expect("a malformed range should scan");

        let entry = only_entry(&scan);
        assert!(
            entry.signed,
            "a document that claims to be signed and contradicts itself is refused, not excused"
        );
        assert!(scan.is_signed());
    }

    // --- 8. a /ByteRange whose second span starts before the first ends ---

    #[test]
    fn byte_range_with_a_backwards_second_span_counts_as_signed() {
        let file = build_file(vec![
            (1, acroform_catalog(&[6], vec![], vec![])),
            (6, merged_signature_field(vec![])),
            (
                7,
                signature_dictionary(vec![("ByteRange", integers(&[0, 100, 50, 10]))]),
            ),
        ]);

        let scan = scan_signatures(&file, &[]).expect("a malformed range should scan");

        assert!(only_entry(&scan).signed, "c <= b is malformed, not absent");
        assert!(scan.is_signed());
    }

    // --- 9. a document timestamp with no widget anywhere ---

    #[test]
    fn document_time_stamp_without_a_widget_is_detected() {
        let file = build_file(vec![
            (1, acroform_catalog(&[6], vec![], vec![])),
            (
                6,
                dict_value(vec![
                    ("FT", name("Sig")),
                    ("T", text("Timestamp")),
                    ("V", reference(7)),
                ]),
            ),
            (
                7,
                signature_dictionary(vec![
                    ("Type", name("DocTimeStamp")),
                    ("SubFilter", name("ETSI.RFC3161")),
                ]),
            ),
        ]);
        let pages = [page_with_annotations(3, &[])];

        let scan = scan_signatures(&file, &pages).expect("a timestamp should scan");

        let entry = only_entry(&scan);
        assert_eq!(entry.kind, SignatureKind::DocTimeStamp);
        assert!(entry.signed);
        assert!(
            entry.widget_refs.is_empty(),
            "an invisible timestamp has no widget to point at"
        );
        assert_eq!(entry.page_index, None);
        assert_eq!(entry.bbox, None);
        assert_eq!(entry.sub_filter.as_deref(), Some("ETSI.RFC3161"));
    }

    // --- 10. a certification signature ---

    #[test]
    fn certification_signature_reports_its_doc_mdp_permissions() {
        let file = build_file(vec![
            (
                1,
                acroform_catalog(
                    &[6],
                    vec![],
                    vec![("Perms", dict_value(vec![("DocMDP", reference(7))]))],
                ),
            ),
            (6, merged_signature_field(vec![])),
            (
                7,
                signature_dictionary(vec![("Reference", transform_reference("DocMDP", Some(2)))]),
            ),
        ]);

        let scan = scan_signatures(&file, &[]).expect("a certification should scan");

        let entry = only_entry(&scan);
        assert_eq!(entry.kind, SignatureKind::Certification);
        assert!(entry.signed);
        assert_eq!(entry.doc_mdp_permissions, Some(2));
        assert_eq!(entry.field_ref, Some(ObjectRef::new(6, 0)));
        assert_eq!(scan.perms_doc_mdp, Some(ObjectRef::new(7, 0)));
        assert_eq!(
            scan.signed_count(),
            1,
            "the /Perms entry and the field name the same signature, so it counts once"
        );
    }

    // --- 11. usage rights hanging off /Perms with no field at all ---

    #[test]
    fn usage_rights_without_a_field_yields_a_fieldless_entry() {
        let file = build_file(vec![
            (
                1,
                plain_catalog(vec![("Perms", dict_value(vec![("UR3", reference(6))]))]),
            ),
            (
                6,
                signature_dictionary(vec![("Reference", transform_reference("UR3", None))]),
            ),
        ]);

        let scan = scan_signatures(&file, &[]).expect("a UR3 document should scan");

        let entry = only_entry(&scan);
        assert_eq!(entry.kind, SignatureKind::UsageRights);
        assert!(entry.signed);
        assert_eq!(entry.field_ref, None, "there is no field to point at");
        assert_eq!(entry.value_ref, Some(ObjectRef::new(6, 0)));
        assert_eq!(entry.name, None);
        assert!(entry.widget_refs.is_empty());
        assert_eq!(scan.perms_ur3, Some(ObjectRef::new(6, 0)));
        assert_eq!(scan.acroform_ref, None);
        assert!(
            scan.is_signed(),
            "a scan that only walks /AcroForm /Fields would call this unsigned"
        );
    }

    // --- 12. the DSS flag ---

    #[test]
    fn document_security_store_reference_is_recorded() {
        let file = build_file(vec![
            (
                1,
                acroform_catalog(&[6], vec![], vec![("DSS", reference(9))]),
            ),
            (6, merged_signature_field(vec![])),
            (7, signature_dictionary(vec![])),
            (9, dict_value(vec![("Certs", references(&[10]))])),
            (10, PdfValue::Integer(0)),
        ]);

        let scan = scan_signatures(&file, &[]).expect("a DSS document should scan");

        assert_eq!(
            scan.dss_ref,
            Some(ObjectRef::new(9, 0)),
            "the validation store holds signer certificates and is unreachable from /AcroForm"
        );
    }

    // --- 13. the XFA flag ---

    #[test]
    fn xfa_presence_is_recorded() {
        let file = build_file(vec![
            (
                1,
                acroform_catalog(
                    &[6],
                    vec![("XFA", PdfValue::Array(vec![text("template"), reference(9)]))],
                    vec![],
                ),
            ),
            (6, merged_signature_field(vec![])),
            (7, signature_dictionary(vec![])),
            (9, dict_value(vec![("Type", name("XFAPart"))])),
        ]);

        let scan = scan_signatures(&file, &[]).expect("an XFA document should scan");

        assert!(
            scan.has_xfa,
            "form state living in XML this engine cannot rewrite has to be visible to the gate"
        );
        assert!(scan.is_signed());
    }

    // --- 14. a cycle in /Kids ---

    #[test]
    fn cycle_in_kids_is_corrupt() {
        let file = build_file(vec![
            (1, acroform_catalog(&[6], vec![], vec![])),
            (
                6,
                dict_value(vec![("FT", name("Sig")), ("Kids", references(&[8]))]),
            ),
            (8, dict_value(vec![("Kids", references(&[6]))])),
        ]);

        let error = scan_signatures(&file, &[]).expect_err("a cycle must not be walked forever");

        // The message, not just the variant: this cycle closes at depth
        // 2, but with the visited set deleted the walk would still stop
        // at the depth cap with a different Corrupt, and an assertion on
        // the variant alone could not tell the two guards apart.
        match error {
            PdfError::Corrupt(message) => assert!(
                message.contains("cycle"),
                "the visited set should be what fires, got: {message}"
            ),
            other => panic!("expected Corrupt, got {other:?}"),
        }
    }

    // --- 15. a field tree deeper than the cap ---

    #[test]
    fn field_tree_deeper_than_the_cap_is_corrupt() {
        let mut objects = vec![(1, acroform_catalog(&[10], vec![], vec![]))];
        // 70 nested nodes, comfortably past MAX_FIELD_TREE_DEPTH.
        for index in 0..70u32 {
            objects.push((
                10 + index,
                dict_value(vec![("Kids", references(&[11 + index]))]),
            ));
        }
        objects.push((80, merged_signature_field(vec![])));
        objects.push((7, signature_dictionary(vec![])));
        let file = build_file(objects);

        let error =
            scan_signatures(&file, &[]).expect_err("a tree past the cap must not be walked");

        // Every ref in the chain is distinct, so the cycle guard cannot
        // fire here; the message proves the cap is what stopped it.
        match error {
            PdfError::Corrupt(message) => assert!(
                message.contains("depth"),
                "the depth cap should be what fires, got: {message}"
            ),
            other => panic!("expected Corrupt, got {other:?}"),
        }
    }

    #[test]
    fn field_tree_within_the_cap_still_scans() {
        // The other half of the cap: a legal deep tree must survive it,
        // so an off-by-a-lot implementation cannot pass the test above.
        let mut objects = vec![(1, acroform_catalog(&[10], vec![], vec![]))];
        for index in 0..40u32 {
            objects.push((
                10 + index,
                dict_value(vec![("Kids", references(&[11 + index]))]),
            ));
        }
        objects.push((50, merged_signature_field(vec![])));
        objects.push((7, signature_dictionary(vec![])));
        let file = build_file(objects);

        let scan = scan_signatures(&file, &[]).expect("a legal deep tree should scan");

        assert!(only_entry(&scan).signed);
    }

    // --- 16. /Fields that is not an array ---

    #[test]
    fn non_array_fields_is_corrupt() {
        let file = build_file(vec![(
            1,
            dict_value(vec![
                ("Type", name("Catalog")),
                ("Pages", reference(2)),
                (
                    "AcroForm",
                    dict_value(vec![
                        ("Fields", name("Signature1")),
                        ("SigFlags", PdfValue::Integer(3)),
                    ]),
                ),
            ]),
        )]);

        let error = scan_signatures(&file, &[])
            .expect_err("a malformed form must not read as an unsigned document");

        assert!(
            matches!(error, PdfError::Corrupt(_)),
            "expected Corrupt, got {error:?}"
        );
    }

    // --- 17. a document with no signature structure at all ---

    #[test]
    fn document_without_signature_structure_scans_empty() {
        let file = build_file(vec![(1, plain_catalog(vec![]))]);

        let scan = scan_signatures(&file, &[]).expect("an ordinary document should scan");

        assert!(scan.entries.is_empty());
        assert!(!scan.is_signed());
        assert_eq!(scan.signed_count(), 0);
        assert_eq!(scan.unsigned_field_count(), 0);
        assert_eq!(scan.acroform_ref, None);
        assert_eq!(scan.sig_flags, None);
        assert!(!scan.has_xfa);
        assert_eq!(scan.perms_doc_mdp, None);
        assert_eq!(scan.perms_ur3, None);
        assert_eq!(scan.dss_ref, None);
    }

    // --- leniency edges from D6 ---

    #[test]
    fn acroform_without_fields_scans_empty_but_keeps_the_evidence() {
        // /SigFlags 3 with no /Fields is a real producer artifact, which
        // is exactly why /SigFlags is evidence and never the trigger.
        let file = build_file(vec![
            (
                1,
                dict_value(vec![
                    ("Type", name("Catalog")),
                    ("Pages", reference(2)),
                    ("AcroForm", reference(9)),
                ]),
            ),
            (9, dict_value(vec![("SigFlags", PdfValue::Integer(3))])),
        ]);

        let scan = scan_signatures(&file, &[]).expect("a form with no fields should scan");

        assert!(scan.entries.is_empty());
        assert!(!scan.is_signed());
        assert_eq!(scan.sig_flags, Some(3));
        assert_eq!(
            scan.acroform_ref,
            Some(ObjectRef::new(9, 0)),
            "an indirect /AcroForm is recorded so the strip pass can reach it"
        );
    }

    #[test]
    fn unresolvable_field_reference_propagates_missing_object() {
        let file = build_file(vec![(1, acroform_catalog(&[6], vec![], vec![]))]);

        let error = scan_signatures(&file, &[])
            .expect_err("a field that does not resolve must not read as no field");

        assert!(
            matches!(error, PdfError::MissingObject(_)),
            "expected MissingObject, got {error:?}"
        );
    }

    #[test]
    fn fields_entry_that_is_not_a_reference_is_corrupt() {
        let file = build_file(vec![(
            1,
            dict_value(vec![
                ("Type", name("Catalog")),
                (
                    "AcroForm",
                    dict_value(vec![(
                        "Fields",
                        PdfValue::Array(vec![merged_signature_field(vec![])]),
                    )]),
                ),
            ]),
        )]);

        let error = scan_signatures(&file, &[])
            .expect_err("a direct field dictionary is a shape the walk cannot address");

        assert!(
            matches!(error, PdfError::Corrupt(_)),
            "expected Corrupt, got {error:?}"
        );
    }

    #[test]
    fn kids_entry_that_is_not_a_reference_is_corrupt() {
        let file = build_file(vec![
            (1, acroform_catalog(&[6], vec![], vec![])),
            (
                6,
                dict_value(vec![
                    ("FT", name("Sig")),
                    (
                        "Kids",
                        PdfValue::Array(vec![dict_value(vec![
                            ("Subtype", name("Widget")),
                            ("Rect", integers(&[0, 0, 10, 10])),
                        ])]),
                    ),
                ]),
            ),
        ]);

        let error = scan_signatures(&file, &[]).expect_err("a direct kid cannot be addressed");

        assert!(
            matches!(error, PdfError::Corrupt(_)),
            "expected Corrupt, got {error:?}"
        );
    }

    #[test]
    fn non_array_kids_is_corrupt() {
        let file = build_file(vec![
            (1, acroform_catalog(&[6], vec![], vec![])),
            (
                6,
                dict_value(vec![("FT", name("Sig")), ("Kids", reference(8))]),
            ),
            (8, dict_value(vec![("Subtype", name("Widget"))])),
        ]);

        let error =
            scan_signatures(&file, &[]).expect_err("a /Kids that is not an array hides subfields");

        assert!(
            matches!(error, PdfError::Corrupt(_)),
            "expected Corrupt, got {error:?}"
        );
    }

    #[test]
    fn non_dictionary_perms_is_corrupt() {
        let file = build_file(vec![(1, plain_catalog(vec![("Perms", name("DocMDP"))]))]);

        let error = scan_signatures(&file, &[])
            .expect_err("a /Perms nobody can read may be hiding a signature");

        assert!(
            matches!(error, PdfError::Corrupt(_)),
            "expected Corrupt, got {error:?}"
        );
    }

    #[test]
    fn trailer_root_must_be_a_resolvable_reference() {
        // Unreachable through `parse_pdf`, which already demands a
        // readable catalog, but the scan is public and must not answer
        // "no signatures" to a question it could not ask.
        let mut missing = build_file(vec![(1, plain_catalog(vec![]))]);
        missing.trailer.remove("Root");
        assert!(
            matches!(scan_signatures(&missing, &[]), Err(PdfError::Corrupt(_))),
            "a trailer with no /Root should be Corrupt"
        );

        let mut direct = build_file(vec![(1, plain_catalog(vec![]))]);
        direct
            .trailer
            .insert("Root".to_string(), plain_catalog(vec![]));
        assert!(
            matches!(scan_signatures(&direct, &[]), Err(PdfError::Corrupt(_))),
            "a /Root that is not a reference should be Corrupt"
        );
    }

    // --- the discretionary edges (review findings 2 through 6) ---

    #[test]
    fn interior_field_with_kids_and_its_own_value_is_reported() {
        // /V is an inheritable field attribute and this walk does not
        // inherit it, so the rule that lets an interior node emit its
        // own entry is the only thing that sees a parent-held /V.
        let file = build_file(vec![
            (1, acroform_catalog(&[6], vec![], vec![])),
            (
                6,
                dict_value(vec![
                    ("FT", name("Sig")),
                    ("T", text("Sigs")),
                    ("V", reference(7)),
                    ("Kids", references(&[8])),
                ]),
            ),
            (7, signature_dictionary(vec![])),
            (
                8,
                dict_value(vec![("T", text("Alice")), ("Parent", reference(6))]),
            ),
        ]);

        let scan = scan_signatures(&file, &[]).expect("the interior shape should scan");

        assert!(
            scan.is_signed(),
            "a /V on an interior node must not read as unsigned, got {:?}",
            scan.entries
        );
        assert_eq!(scan.signed_count(), 1, "and it must not count twice");
        let signed = scan
            .entries
            .iter()
            .find(|entry| entry.signed)
            .expect("one entry is signed");
        assert_eq!(signed.field_ref, Some(ObjectRef::new(6, 0)));
        assert_eq!(signed.value_ref, Some(ObjectRef::new(7, 0)));
    }

    #[test]
    fn null_value_reads_as_an_unsigned_field() {
        // ISO 32000-1 § 7.3.9: a null-valued entry is equivalent to an
        // absent one, so this is the spec's spelling of "never signed".
        let file = build_file(vec![
            (1, acroform_catalog(&[6], vec![], vec![])),
            (6, merged_signature_field(vec![("V", PdfValue::Null)])),
        ]);

        let scan = scan_signatures(&file, &[]).expect("a null /V should scan");

        let entry = only_entry(&scan);
        assert_eq!(entry.kind, SignatureKind::Unsigned);
        assert!(!entry.signed);
        assert_eq!(entry.value_ref, None, "there is no dictionary to point at");
        assert!(!scan.is_signed());
    }

    #[test]
    fn non_dictionary_value_is_corrupt() {
        let file = build_file(vec![
            (1, acroform_catalog(&[6], vec![], vec![])),
            (6, merged_signature_field(vec![])),
            (7, name("Sig")),
        ]);

        let error = scan_signatures(&file, &[])
            .expect_err("a /V that is neither null nor a dictionary is a contradiction");

        assert!(
            matches!(error, PdfError::Corrupt(_)),
            "expected Corrupt, got {error:?}"
        );
    }

    #[test]
    fn contents_blob_without_a_byte_range_counts_as_signed() {
        // A present, non-zero /Contents is a real PKCS#7 blob:
        // affirmative evidence of a signature. A /ByteRange missing
        // beside it is the same self-contradiction D4 refuses for a
        // malformed one, so it refuses rather than reading as a
        // reservation whose blob would then survive into the output.
        let mut signature = dictionary(vec![
            ("Type", name("Sig")),
            ("SubFilter", name("adbe.pkcs7.detached")),
            ("Contents", PdfValue::String(PdfString(vec![0xAB; 64]))),
        ]);
        signature.remove("ByteRange");
        let file = build_file(vec![
            (1, acroform_catalog(&[6], vec![], vec![])),
            (6, merged_signature_field(vec![])),
            (7, PdfValue::Dictionary(signature)),
        ]);

        let scan = scan_signatures(&file, &[]).expect("a blob with no range should scan");

        let entry = only_entry(&scan);
        assert!(entry.signed, "a blob with no coverage map is not excused");
        assert_eq!(
            entry.kind,
            SignatureKind::Approval,
            "and it keeps its real kind rather than hiding as a placeholder"
        );
        assert!(scan.is_signed());
    }

    #[test]
    fn reservation_without_a_byte_range_is_a_placeholder() {
        // The other half of the same rule: with no blob under it, a
        // missing /ByteRange really is a signing-in-progress
        // reservation, and refusing on it would be a false positive.
        for (what, contents) in [
            ("absent", None),
            (
                "all-zero",
                Some(PdfValue::String(PdfString(vec![0x00; 64]))),
            ),
            ("empty", Some(PdfValue::String(PdfString(Vec::new())))),
        ] {
            let mut signature = dictionary(vec![("Type", name("Sig"))]);
            if let Some(contents) = contents {
                signature.insert("Contents".to_string(), contents);
            }
            let file = build_file(vec![
                (1, acroform_catalog(&[6], vec![], vec![])),
                (6, merged_signature_field(vec![])),
                (7, PdfValue::Dictionary(signature)),
            ]);

            let scan = scan_signatures(&file, &[]).expect("a reservation should scan, not error");

            let entry = only_entry(&scan);
            assert_eq!(
                entry.kind,
                SignatureKind::Placeholder,
                "{what} /Contents with no /ByteRange is a reservation"
            );
            assert!(!entry.signed, "{what} /Contents protects nothing");
        }
    }

    #[test]
    fn byte_range_decides_when_the_contents_are_absent() {
        // Pins the well-formedness boundary itself, which no other test
        // can: with no /Contents to route around it, the range is the
        // only thing deciding, so a mutation that widens well-formed
        // (dropping the arity, sign, or c > b check) flips the last row
        // from signed to unsigned and fails here.
        for (what, range) in [
            ("three entries", integers(&[0, 1234, 5678])),
            ("five entries", integers(&[0, 1234, 5678, 910, 4])),
            ("a negative offset", integers(&[-1, 1234, 5678, 910])),
            ("a zero-length first span", integers(&[0, 0, 5678, 910])),
            (
                "a second span that starts at the first's end",
                integers(&[0, 100, 100, 10]),
            ),
            (
                "a second span before the first's end",
                integers(&[0, 100, 50, 10]),
            ),
            (
                "a non-integer entry",
                PdfValue::Array(vec![
                    PdfValue::Integer(0),
                    name("Broken"),
                    PdfValue::Integer(5678),
                    PdfValue::Integer(910),
                ]),
            ),
        ] {
            let file = build_file(vec![
                (1, acroform_catalog(&[6], vec![], vec![])),
                (6, merged_signature_field(vec![])),
                (7, signature_without_contents(range)),
            ]);

            let scan = scan_signatures(&file, &[]).expect("a malformed range should scan");

            assert!(
                only_entry(&scan).signed,
                "{what} contradicts the signature it claims, so it refuses"
            );
        }

        // The minimal range that satisfies b > 0 and c > b. Well formed,
        // so nothing contradicts anything, and with no /Contents D3
        // leaves it unsigned.
        let file = build_file(vec![
            (1, acroform_catalog(&[6], vec![], vec![])),
            (6, merged_signature_field(vec![])),
            (7, signature_without_contents(integers(&[0, 1, 2, 0]))),
        ]);

        let scan = scan_signatures(&file, &[]).expect("a well-formed range should scan");

        let entry = only_entry(&scan);
        assert!(
            !entry.signed,
            "D3 asks a field's /V for a present /Contents"
        );
        assert_eq!(
            entry.kind,
            SignatureKind::Approval,
            "and a coverage map with no blob is not a reservation either, \
             so Placeholder must not be the fallthrough for not-signed"
        );
        assert!(!scan.is_signed());
    }

    #[test]
    fn field_value_matrix_is_pinned_cell_by_cell() {
        // `/ByteRange` and `/Contents` are read together, so any single
        // test of one of them can be routed around by the other. This
        // walks all twelve combinations and pins each outcome, which is
        // what keeps a future reader from restoring one cell's old rule
        // and finding the suite still agrees.
        //
        // The cell that most needs it is all-zero range beside a real
        // blob: D4 names an all-zero `/ByteRange` as *the* reservation
        // marker, and the coordinator ruling overrides it there, because
        // a PKCS#7 blob sitting next to a zero-coverage claim is a
        // contradiction and not a signing-in-progress reservation.
        let expected = [
            // signed regardless of the blob: the range contradicts itself
            (
                "malformed",
                [SIGNED_APPROVAL, SIGNED_APPROVAL, SIGNED_APPROVAL],
            ),
            // the ruling cell, then D4's reservation shapes
            ("all-zero", [SIGNED_APPROVAL, RESERVATION, RESERVATION]),
            // a blob signs; an empty blob reserves; no blob is unverifiable
            (
                "well-formed",
                [SIGNED_APPROVAL, RESERVATION, UNVERIFIABLE_APPROVAL],
            ),
            ("absent", [SIGNED_APPROVAL, RESERVATION, RESERVATION]),
        ];

        for ((range_label, row), (_, byte_range)) in expected.iter().zip(matrix_ranges()) {
            for (cell, (contents_label, contents)) in row.iter().zip(matrix_contents()) {
                let file = build_file(vec![
                    (1, acroform_catalog(&[6], vec![], vec![])),
                    (6, merged_signature_field(vec![])),
                    (7, signature_with(byte_range.clone(), contents)),
                ]);

                let scan = scan_signatures(&file, &[]).unwrap_or_else(|error| {
                    panic!("{range_label} range with {contents_label} should scan: {error:?}")
                });

                let entry = only_entry(&scan);
                let (signed, kind) = *cell;
                assert_eq!(
                    (entry.signed, entry.kind),
                    (signed, kind),
                    "a {range_label} /ByteRange with {contents_label} /Contents"
                );
                assert_eq!(scan.is_signed(), signed, "and the predicate agrees");
            }
        }
    }

    #[test]
    fn perms_value_matrix_is_pinned_cell_by_cell() {
        // The same twelve cells on the /Perms path, which differs in
        // exactly one: D3 makes a `/ByteRange` the whole test there, so
        // a well-formed range with no blob is signed rather than
        // unverifiable. Every other cell must match the field table, and
        // this is what would catch a change that widened the difference.
        let expected = [
            (
                "malformed",
                [
                    SIGNED_USAGE_RIGHTS,
                    SIGNED_USAGE_RIGHTS,
                    SIGNED_USAGE_RIGHTS,
                ],
            ),
            ("all-zero", [SIGNED_USAGE_RIGHTS, RESERVATION, RESERVATION]),
            // the one cell where `require_contents` shows
            (
                "well-formed",
                [SIGNED_USAGE_RIGHTS, RESERVATION, SIGNED_USAGE_RIGHTS],
            ),
            ("absent", [SIGNED_USAGE_RIGHTS, RESERVATION, RESERVATION]),
        ];

        for ((range_label, row), (_, byte_range)) in expected.iter().zip(matrix_ranges()) {
            for (cell, (contents_label, contents)) in row.iter().zip(matrix_contents()) {
                let file = build_file(vec![
                    (
                        1,
                        plain_catalog(vec![("Perms", dict_value(vec![("UR3", reference(6))]))]),
                    ),
                    (6, signature_with(byte_range.clone(), contents)),
                ]);

                let scan = scan_signatures(&file, &[]).unwrap_or_else(|error| {
                    panic!("{range_label} range with {contents_label} should scan: {error:?}")
                });

                let entry = only_entry(&scan);
                let (signed, kind) = *cell;
                assert_eq!(
                    (entry.signed, entry.kind),
                    (signed, kind),
                    "a /Perms /UR3 dictionary with a {range_label} /ByteRange \
                     and {contents_label} /Contents"
                );
                assert_eq!(scan.is_signed(), signed, "and the predicate agrees");
            }
        }
    }

    #[test]
    fn perms_signature_without_contents_is_signed() {
        // D3 keys the /Perms half on a /ByteRange alone. A mutation that
        // made this path demand a /Contents like the field path does
        // would leave every other test green.
        let file = build_file(vec![
            (
                1,
                plain_catalog(vec![("Perms", dict_value(vec![("UR3", reference(6))]))]),
            ),
            (
                6,
                signature_without_contents(integers(&[0, 1234, 5678, 910])),
            ),
        ]);

        let scan = scan_signatures(&file, &[]).expect("a UR3 document should scan");

        let entry = only_entry(&scan);
        assert!(
            entry.signed,
            "a permissions dictionary that names a range is covering bytes"
        );
        assert_eq!(entry.kind, SignatureKind::UsageRights);
        assert!(scan.is_signed());
    }

    #[test]
    fn perms_signature_with_an_all_zero_range_is_a_placeholder() {
        // D4's reservation rule applied to the /Perms path, which is the
        // one place D3-literal and D4 could be read as disagreeing. A
        // range covering zero bytes was already unverifiable in the
        // input, so refusing on it would be a false positive.
        let file = build_file(vec![
            (
                1,
                plain_catalog(vec![("Perms", dict_value(vec![("DocMDP", reference(6))]))]),
            ),
            (
                6,
                signature_dictionary(vec![
                    ("ByteRange", integers(&[0, 0, 0, 0])),
                    ("Contents", PdfValue::String(PdfString(vec![0x00; 64]))),
                    ("Reference", transform_reference("DocMDP", Some(1))),
                ]),
            ),
        ]);

        let scan = scan_signatures(&file, &[]).expect("a zero-range /Perms should scan");

        let entry = only_entry(&scan);
        assert_eq!(entry.kind, SignatureKind::Placeholder);
        assert!(!entry.signed);
        assert!(!scan.is_signed());
        assert_eq!(
            scan.perms_doc_mdp,
            Some(ObjectRef::new(6, 0)),
            "the evidence is still recorded"
        );
        assert_eq!(
            entry.doc_mdp_permissions,
            Some(1),
            "and so is the certification detail the label drops"
        );
    }

    // --- the bbox coordinate space ---

    #[test]
    fn bbox_is_reported_in_normalized_page_space() {
        // Normalized page space is the frame every other geometry this
        // engine exposes uses. A page whose box does not start at the
        // origin is what tells a normalized rectangle from a raw one.
        let file = build_file(vec![
            (1, acroform_catalog(&[6], vec![], vec![])),
            (6, merged_signature_field(vec![])),
            (7, signature_dictionary(vec![])),
        ]);
        let pages = [page_with_box(
            3,
            &[6],
            Rect {
                x: 50.0,
                y: 20.0,
                width: 512.0,
                height: 742.0,
            },
        )];

        let scan = scan_signatures(&file, &pages).expect("the merged shape should scan");

        let bbox = only_entry(&scan).bbox.expect("the widget carries a /Rect");
        assert!(
            (bbox.x - 50.0).abs() < 1e-9
                && (bbox.y - 680.0).abs() < 1e-9
                && (bbox.width - 200.0).abs() < 1e-9
                && (bbox.height - 40.0).abs() < 1e-9,
            "the raw /Rect [100 700 300 740] should be normalized against the page \
             box origin, got {bbox:?}"
        );
    }

    #[test]
    fn widget_no_page_lists_reports_neither_page_nor_bbox() {
        // No page box, no space to express the rectangle in, so the
        // field stays empty rather than carrying a second coordinate
        // system. Detection is unaffected.
        let file = build_file(vec![
            (1, acroform_catalog(&[6], vec![], vec![])),
            (6, merged_signature_field(vec![])),
            (7, signature_dictionary(vec![])),
        ]);
        let pages = [page_with_annotations(3, &[99])];

        let scan = scan_signatures(&file, &pages).expect("a detached widget should scan");

        let entry = only_entry(&scan);
        assert!(entry.signed, "the signature is detected all the same");
        assert_eq!(entry.page_index, None);
        assert_eq!(entry.bbox, None);
        assert_eq!(entry.widget_refs, vec![ObjectRef::new(6, 0)]);
    }
}
