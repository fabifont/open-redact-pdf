//! Which objects a document draws, and which of them a hidden layer covers.
//!
//! The pass that takes hidden layers out has a survey of its own. This asks
//! the same of the two documents without it. They share how a content stream
//! is split into steps, and which layers are hidden.

use std::collections::{BTreeMap, BTreeSet};

use super::{Document, LAYERS, failure};
use crate::objects::reach;
use crate::ocg::{Layers, Reader, Step, Steps, Visit, address, image_parts, number_of, visit_of};
use pdf_content::parse_page_contents;
use pdf_objects::{ObjectRef, PageInfo, PdfDictionary, PdfFile, PdfObject, PdfResult, PdfValue};

struct Drawing<'a> {
    file: &'a PdfFile,
    /// None in the output, where nothing is hidden.
    layers: Option<&'a Layers>,
    /// The Forms and images that named a hidden layer in the original.
    hidden_xobjects: BTreeSet<ObjectRef>,
    reader: Reader<'a>,
    /// The Forms, images, patterns, masks and graphics states that content
    /// has a use for, where it is shown and where it is hidden.
    shown: BTreeSet<ObjectRef>,
    hidden: BTreeSet<ObjectRef>,
    /// The names of the marks that a hidden layer decides on, by the stream or
    /// page they are in.
    marks: BTreeMap<ObjectRef, BTreeSet<String>>,
    visited: BTreeSet<Visit>,
    fonts: BTreeSet<Visit>,
}

/// Fails when the output still has something that only hidden content drew, or
/// a mark of a hidden layer in anything that is drawn, the glyphs of Type3
/// fonts included.
pub(super) fn is_left(before: Document<'_>, after: Document<'_>, layers: &Layers) -> PdfResult<()> {
    let mut old = Drawing::new(
        before.file,
        Some(layers),
        hidden_xobjects(before.file, layers),
    );
    for page in before.pages {
        if layers.are_reached_from(before.file, page.resources.values()) {
            old.page(page)?;
        }
        for annotation in &page.annotation_refs {
            old.annotation(*annotation)?;
        }
    }
    let mut left = old.hidden.clone();
    left.extend(&old.hidden_xobjects);
    // The appearance of an annotation can stay as an empty one.
    left.retain(|left| match after.file.objects.get(left) {
        Some(PdfObject::Stream(stream)) => !stream.data.is_empty(),
        _ => false,
    });

    let pages = after.pages.iter().map(|page| (page.page_ref, page));
    let pages: BTreeMap<ObjectRef, &PageInfo> = pages.collect();
    for (place, names) in &old.marks {
        let content = match (pages.get(place), after.file.objects.get(place)) {
            (Some(page), _) => parse_page_contents(after.file, page)?.operations,
            (None, Some(PdfObject::Stream(stream))) => {
                let data = pdf_objects::decode_stream(stream)?;
                pdf_content::parse_content_stream(&data)?.operations
            }
            _ => continue,
        };
        let steps = Steps::of(&content).steps;
        if steps
            .iter()
            .any(|(_, step)| matches!(step, Step::Layer(name) if names.contains(name)))
        {
            let reason = "a content stream still has a layer that was hidden";
            return Err(failure(None, LAYERS, reason));
        }
    }

    if left.is_empty() {
        return Ok(());
    }
    let mut new = Drawing::new(after.file, None, old.hidden_xobjects.clone());
    new.pages_near(after.pages, &left)?;
    new.other_pages(after.pages);
    left.retain(|left| !new.shown.contains(left));
    // One that was visible as well can have lost that place to a target.
    old.pages_near(before.pages, &left)?;
    if !left.is_subset(&old.shown) {
        let reason = "what only a hidden layer drew is still in the file";
        return Err(failure(None, LAYERS, reason));
    }
    Ok(())
}

/// Those that a hidden layer covers wherever a `Do` or an annotation draws
/// them. As the group of a mask or a pattern they are drawn all the same.
fn hidden_xobjects(file: &PdfFile, layers: &Layers) -> BTreeSet<ObjectRef> {
    let objects = file.objects.iter();
    let hidden = objects.filter(|(_, object)| {
        matches!(object, PdfObject::Stream(stream)
            if stream.dict.get("OC").is_some_and(|layer| layers.hide(file, layer)))
    });
    hidden.map(|(object_ref, _)| *object_ref).collect()
}

fn reference(value: &PdfValue) -> Option<ObjectRef> {
    match value {
        PdfValue::Reference(object_ref) => Some(*object_ref),
        _ => None,
    }
}

impl<'a> Drawing<'a> {
    fn new(
        file: &'a PdfFile,
        layers: Option<&'a Layers>,
        hidden_xobjects: BTreeSet<ObjectRef>,
    ) -> Self {
        Self {
            file,
            layers,
            hidden_xobjects,
            reader: Reader::new(file),
            shown: BTreeSet::new(),
            hidden: BTreeSet::new(),
            marks: BTreeMap::new(),
            visited: BTreeSet::new(),
            fonts: BTreeSet::new(),
        }
    }

    fn is_hidden(&self, dict: &PdfDictionary) -> bool {
        let layer = self.layers.zip(dict.get("OC"));
        layer.is_some_and(|(layers, layer)| layers.hide(self.file, layer))
    }

    fn is_hidden_stream(&self, object_ref: ObjectRef) -> bool {
        self.hidden_xobjects.contains(&object_ref)
    }

    fn page(&mut self, page: &'a PageInfo) -> PdfResult<()> {
        let mut scopes: Vec<&'a PdfDictionary> = vec![&page.resources];
        match parse_page_contents(self.file, page) {
            Ok(content) => {
                let steps = Steps::of(&content.operations);
                self.content(page.page_ref, &steps, &mut scopes, false)
            }
            Err(_) => {
                self.use_all(&scopes, false);
                Ok(())
            }
        }
    }

    /// Looks at the pages that can lead to one of the `wanted`, and at all
    /// annotations.
    fn pages_near(&mut self, pages: &'a [PageInfo], wanted: &BTreeSet<ObjectRef>) -> PdfResult<()> {
        if wanted.is_empty() {
            return Ok(());
        }
        for page in pages {
            let mut near = BTreeSet::new();
            reach(self.file, page.resources.values(), &mut near);
            if !near.is_disjoint(wanted) {
                self.page(page)?;
            }
            for annotation in &page.annotation_refs {
                self.annotation(*annotation)?;
            }
        }
        Ok(())
    }

    /// The appearances of an annotation. It is hidden by its own layer or by
    /// that of the appearance it shows.
    fn annotation(&mut self, annotation: ObjectRef) -> PdfResult<()> {
        let file = self.file;
        let Ok(dict) = file.get_dictionary(annotation) else {
            return Ok(());
        };
        let mut looks = Vec::new();
        let mut is_hidden = self.is_hidden(dict);
        let state = dict.get("AS").and_then(|state| file.resolve(state).ok());
        let state = state.and_then(PdfValue::as_name);
        let entries = dict
            .get("AP")
            .and_then(|looks| file.resolve_dict(looks).ok());
        for (kind, entry) in entries.into_iter().flatten() {
            match file.resolve(entry) {
                Ok(PdfValue::Dictionary(states)) => {
                    for (name, look) in states {
                        looks.extend(
                            reference(look)
                                .map(|look| (look, kind == "N" && Some(name.as_str()) == state)),
                        );
                    }
                }
                _ => looks.extend(reference(entry).map(|look| (look, kind == "N"))),
            }
        }
        is_hidden |= looks
            .iter()
            .any(|(look, is_seen)| *is_seen && self.is_hidden_stream(*look));
        for (look, _) in looks {
            let is_hidden = is_hidden || self.is_hidden_stream(look);
            self.used(is_hidden).insert(look);
            self.stream(look, &mut Vec::new(), is_hidden)?;
        }
        if !is_hidden {
            reach(file, dict.get("MK").into_iter(), &mut self.shown);
        }
        Ok(())
    }

    /// The pages that are not in the page tree count with all they can reach.
    fn other_pages(&mut self, pages: &[PageInfo]) {
        let file = self.file;
        let known: BTreeSet<ObjectRef> = pages.iter().map(|page| page.page_ref).collect();
        for (object_ref, object) in &file.objects {
            let PdfObject::Value(PdfValue::Dictionary(dict)) = object else {
                continue;
            };
            let kind = dict.get("Type").and_then(PdfValue::as_name);
            if !matches!(kind, Some("Page" | "Template")) || known.contains(object_ref) {
                continue;
            }
            let parts = ["Contents", "Resources"].iter();
            reach(
                file,
                parts.filter_map(|key| dict.get(*key)),
                &mut self.shown,
            );
            let annotations = dict.get("Annots").and_then(|list| file.resolve(list).ok());
            let annotations = annotations.and_then(PdfValue::as_array);
            for annotation in annotations.into_iter().flatten() {
                if let Ok(annotation) = file.resolve_dict(annotation) {
                    let looks = ["AP", "MK"].iter().filter_map(|key| annotation.get(*key));
                    reach(file, looks, &mut self.shown);
                }
            }
        }
    }

    /// Content that cannot be read uses all it has names for.
    fn use_all(&mut self, scopes: &[&PdfDictionary], is_hidden: bool) {
        if !is_hidden {
            for scope in scopes {
                reach(self.file, scope.values(), &mut self.shown);
            }
        }
    }

    fn resource(
        &self,
        scopes: &[&'a PdfDictionary],
        category: &str,
        name: &str,
    ) -> Option<&'a PdfValue> {
        let file = self.file;
        let mut entries = scopes.iter().rev().filter_map(|scope| {
            let entry = file.resolve_dict(scope.get(category)?).ok()?.get(name)?;
            let is_there = match entry {
                PdfValue::Reference(at) => file.objects.contains_key(at),
                _ => true,
            };
            (is_there && !matches!(file.resolve(entry), Ok(PdfValue::Null))).then_some(entry)
        });
        entries.next()
    }

    fn content(
        &mut self,
        place: ObjectRef,
        content: &Steps,
        scopes: &mut Vec<&'a PdfDictionary>,
        is_hidden: bool,
    ) -> PdfResult<()> {
        let file = self.file;
        // Whether each open mark hides something.
        let mut open = Vec::new();
        let mut hiding = 0usize;
        for (_, step) in &content.steps {
            let is_covered = is_hidden || hiding > 0;
            match step {
                Step::Mark => open.push(false),
                Step::End => hiding -= usize::from(open.pop() == Some(true)),
                Step::Layer(name) => {
                    let list = self.layers.zip(self.resource(scopes, "Properties", name));
                    let hides = list.is_some_and(|(layers, list)| layers.hide(file, list));
                    let decides = list.is_some_and(|(layers, list)| layers.decide_on(file, list));
                    open.push(hides);
                    hiding += usize::from(hides);
                    if decides && !is_covered {
                        self.marks.entry(place).or_default().insert(name.clone());
                    }
                }
                Step::Draw(name) => {
                    let drawn = self.resource(scopes, "XObject", name).and_then(reference);
                    let Some(drawn) = drawn else {
                        continue;
                    };
                    let is_covered = is_covered || self.is_hidden_stream(drawn);
                    self.used(is_covered).insert(drawn);
                    self.used(is_covered).extend(image_parts(file, drawn));
                    self.stream(drawn, scopes, is_covered)?;
                }
                Step::Color {
                    pattern: Some(name),
                    ..
                } => {
                    let pattern = self.resource(scopes, "Pattern", name);
                    match pattern.and_then(reference) {
                        Some(tiles)
                            if matches!(file.get_object(tiles), Ok(PdfObject::Stream(_))) =>
                        {
                            self.used(is_covered).insert(tiles);
                            self.stream(tiles, scopes, is_covered)?;
                        }
                        // A shading can have a graphics state.
                        _ if !is_covered => reach(file, pattern.into_iter(), &mut self.shown),
                        _ => {}
                    }
                }
                Step::State(name) => {
                    let Some(entry) = self.resource(scopes, "ExtGState", name) else {
                        continue;
                    };
                    self.used(is_covered).extend(reference(entry));
                    let Ok(state) = file.resolve_dict(entry) else {
                        continue;
                    };
                    let mask = state
                        .get("SMask")
                        .and_then(|mask| file.resolve_dict(mask).ok());
                    if let Some(group) = mask.and_then(|mask| reference(mask.get("G")?)) {
                        self.used(is_covered).insert(group);
                        self.stream(group, scopes, is_covered)?;
                    }
                    let font = state.get("Font").and_then(|font| file.resolve(font).ok());
                    let font = font.and_then(|font| font.as_array()?.first());
                    self.glyphs(font, scopes)?;
                }
                Step::Font(name) => {
                    let font = self.resource(scopes, "Font", name);
                    self.glyphs(font, scopes)?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn used(&mut self, is_hidden: bool) -> &mut BTreeSet<ObjectRef> {
        if is_hidden {
            &mut self.hidden
        } else {
            &mut self.shown
        }
    }

    /// The glyphs of a Type3 font. A font stays in the file, whatever it is
    /// used for, and so do they.
    fn glyphs(
        &mut self,
        font: Option<&'a PdfValue>,
        scopes: &mut Vec<&'a PdfDictionary>,
    ) -> PdfResult<()> {
        let file = self.file;
        let Some(font) = font.and_then(|font| file.resolve_dict(font).ok()) else {
            return Ok(());
        };
        if !self.fonts.insert(visit_of(&[address(font)], scopes)) {
            return Ok(());
        }
        let own = font
            .get("Resources")
            .and_then(|own| file.resolve_dict(own).ok());
        let glyphs = font
            .get("CharProcs")
            .and_then(|all| file.resolve_dict(all).ok());
        scopes.extend(own);
        for glyph in glyphs.into_iter().flat_map(|glyphs| glyphs.values()) {
            if let Some(glyph) = reference(glyph) {
                self.stream(glyph, scopes, false)?;
            }
        }
        if own.is_some() {
            scopes.pop();
        }
        Ok(())
    }

    fn stream(
        &mut self,
        stream_ref: ObjectRef,
        scopes: &mut Vec<&'a PdfDictionary>,
        is_hidden: bool,
    ) -> PdfResult<()> {
        let file = self.file;
        let Some(PdfObject::Stream(stream)) = file.objects.get(&stream_ref) else {
            return Ok(());
        };
        let subtype = stream
            .dict
            .get("Subtype")
            .and_then(|value| file.resolve(value).ok());
        if subtype.and_then(PdfValue::as_name) == Some("Image") {
            return Ok(());
        }
        let [number, generation] = number_of(stream_ref);
        let visit = visit_of(&[number, generation, usize::from(is_hidden)], scopes);
        // A stream that draws itself is not looked at again either.
        if !self.visited.insert(visit) {
            return Ok(());
        }
        let own = stream.dict.get("Resources");
        let own = own.and_then(|own| file.resolve_dict(own).ok());
        scopes.extend(own);
        match self.reader.visit(stream_ref, scopes.len())? {
            Ok(content) => self.content(stream_ref, &content, scopes, is_hidden)?,
            Err(_) => self.use_all(scopes, is_hidden),
        }
        if own.is_some() {
            scopes.pop();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::is_left;
    use crate::ocg::Layers;
    use crate::verify::Document;
    use pdf_objects::{PdfError, parse_pdf};

    /// A page that shows `content`, in a document whose object 9 is a hidden
    /// layer with the name `/H`.
    fn document(resources: &str, annotations: &str, objects: &[(u32, &str, &str)]) -> Vec<u8> {
        let mut file = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        let plain = [
            (
                1,
                "<< /Type /Catalog /Pages 2 0 R /OCProperties << /OCGs [9 0 R] /D << /OFF [9 0 R] \
                 >> >> >>"
                    .to_string(),
            ),
            (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string()),
            (
                3,
                format!(
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 9 9] /Contents 4 0 R /Annots \
                     [{annotations}] /Resources << /Properties << /H 9 0 R >> {resources} >> >>"
                ),
            ),
            (9, "<< /Type /OCG /Name (Draft) >>".to_string()),
        ];
        let streams = objects.iter().map(|(number, dict, content)| {
            let length = content.len();
            let stream = format!("<< {dict} /Length {length} >>\nstream\n{content}\nendstream");
            (*number, stream)
        });
        for (number, body) in plain.into_iter().chain(streams) {
            offsets.push((number, file.len()));
            file.extend(format!("{number} 0 obj\n{body}\nendobj\n").bytes());
        }
        let start = file.len();
        file.extend(b"xref\n0 1\n0000000000 65535 f \n");
        for (number, offset) in offsets {
            file.extend(format!("{number} 1\n{offset:010} 00000 n \n").bytes());
        }
        let trailer = format!("trailer\n<< /Root 1 0 R /Size 20 >>\nstartxref\n{start}\n%%EOF\n");
        file.extend(trailer.bytes());
        file
    }

    /// Asked about a document in which nothing was taken out, the check has to
    /// notice every way there is to draw something in a hidden layer.
    #[test]
    fn whatever_a_hidden_layer_draws_is_noticed() {
        let form = "/Type /XObject /Subtype /Form /BBox [0 0 9 9]";
        let type3 = |glyph: &str, resources: &str| {
            format!(
                "/Font << /T << /Type /Font /Subtype /Type3 /CharProcs << /a {glyph} >> \
                 /Resources << {resources} >> >> >>"
            )
        };
        let hidden = "/OC /H BDC 0 0 5 5 re f EMC";
        let nothing = (12, "", "");
        for (resources, content, objects) in [
            // Drawn by a Form that is hidden, which has its names from the page.
            (
                "/XObject << /X 10 0 R /Y 11 0 R >>".to_string(),
                "/OC /H BDC /X Do EMC",
                [(10, form, "/Y Do"), (11, form, "0 0 5 5 re f")],
            ),
            (
                "/Pattern << /P 10 0 R >>".to_string(),
                "/OC /H BDC /P scn 0 0 5 5 re f EMC",
                [(10, "/PatternType 1", "0 0 5 5 re f"), nothing],
            ),
            (
                "/ExtGState << /G << /SMask << /G 10 0 R >> >> >>".to_string(),
                "/OC /H BDC /G gs 0 0 5 5 re f EMC",
                [(10, form, "0 0 5 5 re f"), nothing],
            ),
            // In the glyphs of a font, and in a Form they draw.
            (
                type3("10 0 R", "/Properties << /H 9 0 R >>"),
                "/T 9 Tf",
                [(10, "", hidden), nothing],
            ),
            (
                type3(
                    "10 0 R",
                    "/Properties << /H 9 0 R >> /XObject << /Y 11 0 R >>",
                ),
                "/T 9 Tf",
                [(10, "", "/Y Do"), (11, form, hidden)],
            ),
        ] {
            for is_page in [true, false] {
                // The same in the appearance of an annotation.
                let own = format!("/Resources << /Properties << /H 9 0 R >> {resources} >>");
                let appearance = format!("{form} {own}");
                let mut all = objects.to_vec();
                all.push((4, "", if is_page { content } else { "" }));
                all.push((13, &appearance, if is_page { "" } else { content }));
                let stamp =
                    "<< /Type /Annot /Subtype /Stamp /Rect [0 0 9 9] /AP << /N 13 0 R >> >>";
                let parsed = parse_pdf(&document(&resources, stamp, &all)).expect("opens");
                let layers = Layers::hidden_in(&parsed.file);
                let same = Document {
                    file: &parsed.file,
                    pages: &parsed.pages,
                };
                let outcome = is_left(same, same, &layers);
                assert!(
                    matches!(
                        outcome,
                        Err(PdfError::VerificationFailed {
                            check: "layers",
                            ..
                        })
                    ),
                    "{resources} {is_page}: {outcome:?}"
                );
            }
        }
    }
}
