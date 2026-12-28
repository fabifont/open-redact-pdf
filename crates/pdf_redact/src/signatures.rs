//! The digital-signature policy: the refusal, and the strip the caller
//! opts into.

use std::collections::BTreeSet;

use crate::objects::{
    DictLocation, catalog_ref, collect_reachable_refs, dict_at, dict_at_mut,
    prune_unreachable_objects, remove_catalog_key, remove_ref_from_array, remove_refs_from_array,
};
use crate::redact::RemovedSignature;
use pdf_objects::signatures::{SignatureEntry, SignatureKind, SignatureScan};
use pdf_objects::{ObjectRef, PageInfo, PdfError, PdfFile, PdfResult, PdfValue};

/// Keys that point away from a signature structure rather than into it.
/// A widget's `/P` names the page it sits on and a field's `/Parent` the
/// field above it; a signature reference dictionary's `/Data` names the
/// object the signature was computed over, normally the catalog itself
/// (ISO 32000-1 § 12.8.1). Following any of them would put the
/// document's own structure into the deletion candidate set. The
/// reachability sweep would still refuse to delete anything the trailer
/// reaches, so this is not what keeps the file intact; it is what keeps
/// the candidate set the size of the signature instead of the size of
/// the document.
///
/// The three keys are matched at every dictionary depth of the walk, not
/// only on the widget, field and `/SigRef` dictionaries they were chosen
/// for, so an unrelated `/P` or `/Data` deeper in the structure is also
/// not descended through. That errs toward collecting fewer candidates,
/// which is the safe direction: a candidate that is never collected is
/// simply never deleted.
const SIGNATURE_OUTWARD_KEYS: [&str; 3] = ["P", "Parent", "Data"];

/// Adds everything a signature structure owns, reached from `value`, to
/// the sweep candidate set. Many signatures can share what they use, and what
/// is in `followed` was looked at for another one.
fn collect_signature_candidates(
    file: &PdfFile,
    value: &PdfValue,
    candidates: &mut BTreeSet<ObjectRef>,
    followed: &mut BTreeSet<ObjectRef>,
) {
    let mut refs = Vec::new();
    collect_reachable_refs(file, value, &mut refs, followed, &SIGNATURE_OUTWARD_KEYS);
    candidates.extend(refs);
}

/// Read-only refusal. Fires on the presence of a signature anywhere in
/// the document, never on whether a target overlaps its appearance: an
/// invisible widget and a fieldless `/Perms` signature are no less
/// signed for being ungeometrable.
pub(crate) fn reject_signed_document(scan: &SignatureScan) -> PdfResult<()> {
    let signed_count = scan.signed_count();
    if signed_count == 0 {
        return Ok(());
    }
    Err(PdfError::Unsupported(format!(
        "document carries {signed_count} signed signature field(s) ({}): redaction rewrites \
         every object in the file, so their /ByteRange digests cannot survive; set \
         allowInvalidatingSignatures to strip the signature fields and proceed",
        signed_entry_list(scan)
    )))
}

/// The XFA half of the gate, which the opt-in does not get past. An
/// `/AcroForm /XFA` document keeps its form and signature state in XML
/// this engine does not rewrite, so removing the field tree would leave
/// a document that still presents as signed. Keyed on a *signed* entry,
/// not on any signature field: an XFA form carrying an unsigned
/// placeholder protects nothing, and refusing it would be the same false
/// positive the unsigned-field rule exists to avoid.
pub(crate) fn reject_signed_xfa_document(scan: &SignatureScan) -> PdfResult<()> {
    if !scan.has_xfa || !scan.is_signed() {
        return Ok(());
    }
    Err(PdfError::Unsupported(format!(
        "document carries an /AcroForm /XFA and {} signed signature field(s): XFA form state \
         is XML this engine cannot rewrite, so stripping the field tree would still emit a \
         document that presents as signed",
        scan.signed_count()
    )))
}

/// Names the signed structures for the refusal message. A structure with
/// no `/T` (legal for a field, and unavoidable for a `/Perms` signature
/// that has no field at all) is listed by what it is, so the list never
/// shows an empty slot.
fn signed_entry_list(scan: &SignatureScan) -> String {
    /// A form can have thousands.
    const MOST_NAMED: usize = 10;
    let signed = || scan.entries.iter().filter(|entry| entry.signed);
    let mut names: Vec<String> = signed().take(MOST_NAMED).map(describe_signature).collect();
    if signed().nth(MOST_NAMED).is_some() {
        names.push("...".to_string());
    }
    names.join(", ")
}

/// One signature structure, named the way a reader can act on: its
/// fully-qualified field name when it has one, and what it *is* when it
/// has none, which happens for a field carrying no `/T` and always for a
/// `/Perms` signature that has no field at all.
fn describe_signature(entry: &SignatureEntry) -> String {
    match &entry.name {
        // A name can be as long as its writer liked.
        Some(name) => name.chars().take(100).collect(),
        None => format!("<unnamed {} signature>", kind_label(entry.kind)),
    }
}

/// How a refusal message spells a signature kind. Deliberately a match
/// rather than the derived `Debug`, so the wording of a sentence a user
/// reads is a decision rather than a side effect of a derive.
fn kind_label(kind: SignatureKind) -> &'static str {
    match kind {
        SignatureKind::Approval => "approval",
        SignatureKind::Certification => "certification",
        SignatureKind::DocTimeStamp => "document timestamp",
        SignatureKind::UsageRights => "usage rights",
        SignatureKind::Placeholder => "placeholder",
        SignatureKind::Unsigned => "unsigned",
    }
}

/// Removes every signed structure the scan found: the field subtree, its
/// `/V` dictionary and PKCS#7 blob, its widgets and `/AP` streams,
/// catalog `/Perms /DocMDP` and `/UR3`, catalog `/DSS`, and
/// `/AcroForm /SigFlags`. Unlinks first, then sweeps by reachability so
/// a shared `/DR` resource or `/DA` font is not dragged out with it.
/// Runs before the per-page loop so `remove_annotations` never sees a
/// signature widget.
///
/// Only *signed* entries are stripped. A `/FT /Sig` field that was never
/// signed, and a signing-in-progress reservation, protect nothing, so
/// there is nothing about them to invalidate and the option that names
/// invalidation does not reach them.
///
/// The result is verified before it is returned, and a signature that
/// survived fails the whole apply rather than being reported as removed
/// (see [`verify_signatures_removed`]). That check is the only part of
/// this pass that can fail.
pub(crate) fn strip_signatures(
    file: &mut PdfFile,
    pages: &mut [PageInfo],
    scan: &SignatureScan,
) -> PdfResult<Vec<RemovedSignature>> {
    let catalog_ref = catalog_ref(file)?;
    let acroform_at = scan.acroform_ref.map_or(
        DictLocation::Inline(catalog_ref, "AcroForm"),
        DictLocation::Object,
    );

    let mut removed = Vec::new();
    let mut candidates: BTreeSet<ObjectRef> = BTreeSet::new();
    let mut followed: BTreeSet<ObjectRef> = BTreeSet::new();
    let mut widgets: BTreeSet<ObjectRef> = BTreeSet::new();
    let mut fields: BTreeSet<ObjectRef> = BTreeSet::new();

    for entry in scan.entries.iter().filter(|entry| entry.signed) {
        if let Some(value_ref) = entry.value_ref {
            collect_signature_candidates(
                file,
                &PdfValue::Reference(value_ref),
                &mut candidates,
                &mut followed,
            );
        }
        for widget_ref in &entry.widget_refs {
            widgets.insert(*widget_ref);
            collect_signature_candidates(
                file,
                &PdfValue::Reference(*widget_ref),
                &mut candidates,
                &mut followed,
            );
        }
        if let Some(field_ref) = entry.field_ref {
            collect_signature_candidates(
                file,
                &PdfValue::Reference(field_ref),
                &mut candidates,
                &mut followed,
            );
            unlink_field(file, entry, field_ref, &mut candidates, &mut fields)?;
        }
        removed.push(RemovedSignature {
            field_name: entry.name.clone(),
            kind: entry.kind,
            sub_filter: entry.sub_filter.clone(),
            widgets_removed: entry.widget_refs.len(),
        });
    }

    remove_refs_from_array(file, acroform_at, "Fields", &|field| {
        fields.contains(&field)
    })?;
    unlink_widgets(file, pages, &widgets)?;
    clear_catalog_signature_entries(file, catalog_ref, &mut candidates, &mut followed)?;
    clear_form_signature_state(
        file,
        catalog_ref,
        scan.acroform_ref,
        acroform_at,
        &mut candidates,
    )?;
    prune_unreachable_objects(file, Some(&candidates));
    verify_signatures_removed(file, scan)?;
    Ok(removed)
}

/// Proves the strip actually happened, and fails the apply when it did
/// not.
///
/// Unlinking and sweeping remove a signature only when nothing the
/// trailer can still reach names it, and this engine does not rewrite
/// every structure a PDF is allowed to point from. A tagged document is
/// the ordinary case: a `/StructTreeRoot` element carrying
/// `/K << /Type /OBJR /Obj <widget> >>` is what an accessibility-aware
/// producer emits for a signature widget, nothing here touches struct
/// trees, so the reference survives, keeps the widget alive, the widget
/// keeps its `/V` alive, and the PKCS#7 blob with the signer's
/// certificate chain ships inside a file whose report says it was
/// removed. Reporting a removal that did not happen is worse than
/// refusing, because a caller who is told the certificate is gone stops
/// looking for it.
///
/// Only each structure's own core references are checked, never the
/// whole candidate set: a `/DR` resource dictionary or an `/AP` stream
/// another field still names is *supposed* to survive, which is what
/// `stripping_a_signature_leaves_the_rest_of_the_form_alone` pins.
fn verify_signatures_removed(file: &PdfFile, scan: &SignatureScan) -> PdfResult<()> {
    for entry in scan.entries.iter().filter(|entry| entry.signed) {
        let survivor = entry
            .field_ref
            .into_iter()
            .chain(entry.value_ref)
            .chain(entry.widget_refs.iter().copied())
            .find(|object_ref| file.objects.contains_key(object_ref));
        if let Some(survivor) = survivor {
            return Err(PdfError::Unsupported(format!(
                "signature {} could not be removed: object {} {} is still reachable from a \
                 part of the document this engine does not rewrite, a structure tree for \
                 example, so stripping it would leave the signature in the saved file while \
                 the report claimed it was gone",
                describe_signature(entry),
                survivor.object_number,
                survivor.generation
            )));
        }
    }
    Ok(())
}

/// Unlinks a field from whatever lists it, and keeps going upward: a
/// parent whose `/Kids` empties is an inheritance carrier with nothing
/// left to inherit to, so it is unlinked in turn. A parent that still
/// has other kids stops the walk, which is what keeps a signed field's
/// unsigned siblings in the form. What the form itself may list goes to
/// `fields`, for the caller to take out together.
fn unlink_field(
    file: &mut PdfFile,
    entry: &SignatureEntry,
    field_ref: ObjectRef,
    candidates: &mut BTreeSet<ObjectRef>,
    fields: &mut BTreeSet<ObjectRef>,
) -> PdfResult<()> {
    candidates.insert(field_ref);
    // Unconditionally, before the `/Kids` walk. A field listed in both
    // `/AcroForm /Fields` and a parent's `/Kids` is malformed (ISO
    // 32000-1 § 12.7.3.1) and producers emit it anyway, and unlinking it
    // from only one of the two lists would leave it reachable and so
    // leave its `/V` and its blob in the file. Removing a reference that
    // is not there is a no-op, so this costs the ordinary shape nothing.
    // The scan refuses that document earlier, as a field reachable
    // twice, which is why no test drives this line: it is depth, so a
    // later loosening of the scan cannot silently open the hole.
    fields.insert(field_ref);
    // The scan's parent is authoritative for the first hop: it is the
    // field that actually listed this one in its `/Kids`, which a
    // `/Parent` back-reference is only supposed to agree with.
    let Some(mut parent) = entry.parent_ref else {
        return Ok(());
    };
    let mut child = field_ref;
    let mut seen: BTreeSet<ObjectRef> = BTreeSet::new();
    loop {
        // A `/Parent` chain that loops is not something to walk forever;
        // the field is already unlinked from the node below, so stopping
        // here leaves no dangling reference.
        if !seen.insert(parent) {
            return Ok(());
        }
        match remove_ref_from_array(file, DictLocation::Object(parent), "Kids", child)? {
            // Other kids remain, so the parent is a live field that has
            // simply lost a signed child, and the walk stops here.
            Some(remaining) if remaining > 0 => return Ok(()),
            // Its `/Kids` just emptied: an inheritance carrier with
            // nothing left to inherit to, so it goes up with the field.
            Some(_) => {}
            // No `/Kids` array at the parent at all. The scan sets
            // `parent_ref` only for a field it reached *through* a
            // parent's `/Kids`, so this cannot happen; if it ever did,
            // the parent never listed the child and unlinking it would
            // destroy a node this signature does not own.
            None => return Ok(()),
        }
        candidates.insert(parent);
        child = parent;
        match field_parent(file, parent) {
            Some(grandparent) => parent = grandparent,
            None => {
                fields.insert(child);
                return Ok(());
            }
        }
    }
}

fn field_parent(file: &PdfFile, field_ref: ObjectRef) -> Option<ObjectRef> {
    match file.get_dictionary(field_ref).ok()?.get("Parent") {
        Some(PdfValue::Reference(object_ref)) => Some(*object_ref),
        _ => None,
    }
}

/// Drops every signature widget from the page dictionaries that list it
/// and from the matching [`PageInfo::annotation_refs`]. Both halves
/// matter: the page dictionary is what the writer emits, and
/// `annotation_refs` is what `remove_annotations` reads, so a widget
/// removed from both is one the annotation sweep can no longer see and
/// therefore cannot count a second time.
fn unlink_widgets(
    file: &mut PdfFile,
    pages: &mut [PageInfo],
    widgets: &BTreeSet<ObjectRef>,
) -> PdfResult<()> {
    if widgets.is_empty() {
        return Ok(());
    }
    for page in pages.iter_mut() {
        if !page
            .annotation_refs
            .iter()
            .any(|entry| widgets.contains(entry))
        {
            continue;
        }
        page.annotation_refs
            .retain(|entry| !widgets.contains(entry));
        let at = DictLocation::Object(page.page_ref);
        remove_refs_from_array(file, at, "Annots", &|entry| widgets.contains(&entry))?;
    }
    Ok(())
}

/// Clears the two signature structures that hang off the catalog rather
/// than off the form: `/Perms`, whose `/DocMDP` and `/UR3` are signature
/// dictionaries by definition, and `/DSS`, the validation store holding
/// the signers' certificates and revocation data (ISO 32000-2 § 12.8.4.3).
/// Neither is reachable from `/AcroForm`, so a strip that walked only the
/// field tree would leave both in the file.
fn clear_catalog_signature_entries(
    file: &mut PdfFile,
    catalog_ref: ObjectRef,
    candidates: &mut BTreeSet<ObjectRef>,
    followed: &mut BTreeSet<ObjectRef>,
) -> PdfResult<()> {
    let (perms_ref, has_perms, dss_value) = {
        let catalog = file.get_dictionary(catalog_ref)?;
        (
            match catalog.get("Perms") {
                Some(PdfValue::Reference(object_ref)) => Some(*object_ref),
                _ => None,
            },
            catalog.contains_key("Perms"),
            catalog.get("DSS").cloned(),
        )
    };

    if let Some(dss_value) = dss_value {
        collect_signature_candidates(file, &dss_value, candidates, followed);
        remove_catalog_key(file, catalog_ref, "DSS")?;
    }

    if !has_perms {
        return Ok(());
    }
    let perms_at = perms_ref.map_or(
        DictLocation::Inline(catalog_ref, "Perms"),
        DictLocation::Object,
    );
    let named: Vec<PdfValue> = dict_at(file, perms_at)
        .map(|perms| {
            ["DocMDP", "UR3"]
                .iter()
                .filter_map(|key| perms.get(*key).cloned())
                .collect()
        })
        .unwrap_or_default();
    for value in &named {
        collect_signature_candidates(file, value, candidates, followed);
    }
    let emptied = match dict_at_mut(file, perms_at) {
        Some(perms) => {
            perms.remove("DocMDP");
            perms.remove("UR3");
            perms.is_empty()
        }
        None => false,
    };
    if emptied {
        remove_catalog_key(file, catalog_ref, "Perms")?;
        candidates.extend(perms_ref);
    }
    Ok(())
}

/// Clears the form's signature state: `/SigFlags` always, and the whole
/// `/AcroForm` when stripping the signed fields left `/Fields` empty. A
/// form with no fields is a shell whose only remaining content was the
/// flag saying the document had been signed.
fn clear_form_signature_state(
    file: &mut PdfFile,
    catalog_ref: ObjectRef,
    acroform_ref: Option<ObjectRef>,
    acroform_at: DictLocation,
    candidates: &mut BTreeSet<ObjectRef>,
) -> PdfResult<()> {
    let (fields_empty, fields_ref) = {
        let Some(acroform) = dict_at(file, acroform_at) else {
            return Ok(());
        };
        let fields = acroform.get("Fields");
        (
            fields.is_none_or(|value| {
                file.resolve(value)
                    .ok()
                    .and_then(PdfValue::as_array)
                    .is_none_or(<[PdfValue]>::is_empty)
            }),
            match fields {
                Some(PdfValue::Reference(object_ref)) => Some(*object_ref),
                _ => None,
            },
        )
    };

    if fields_empty {
        remove_catalog_key(file, catalog_ref, "AcroForm")?;
        candidates.extend(acroform_ref);
        candidates.extend(fields_ref);
    } else if let Some(acroform) = dict_at_mut(file, acroform_at) {
        acroform.remove("SigFlags");
    }
    Ok(())
}
