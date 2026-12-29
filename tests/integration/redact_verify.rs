//! Redaction coverage: the engine refusing its own broken output, and a
//! refused apply changing nothing.

mod common;

use common::{numbered_pdf, rect, stream_body};
use open_redact_pdf::{
    ApplyReport, PdfDocument, PdfError, Point, RedactionMode, RedactionPlan, RedactionTarget,
};
use pdf_objects::{
    ObjectRef, PageInfo, PdfDictionary, PdfFile, PdfObject, PdfResult, PdfString, PdfValue,
    decode_stream, parse_pdf, serialize_pdf,
};
use pdf_redact::apply_with_fault;
use pdf_targets::normalize_plan;

/// Two pages that say "Nora Quill" at (20, 100). `second` is drawn after it
/// on the second one.
fn two_pages(second: &str) -> Vec<u8> {
    let text = "BT /F1 12 Tf 20 100 Td (Nora Quill) Tj ET";
    let page = |contents: u32| {
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents {contents} 0 R \
             /Resources << /Font << /F1 7 0 R >> >> >>"
        )
    };
    let font = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>";
    numbered_pdf(&[
        (
            1,
            "<< /Type /Catalog /Pages 2 0 R /Lang (en) >>".to_string(),
        ),
        (
            2,
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_string(),
        ),
        (3, page(5)),
        (4, page(6)),
        (5, stream_body("", text)),
        (6, stream_body("", &format!("{text} {second}"))),
        (7, font.to_string()),
    ])
}

/// The plan strips and rewrites whatever it can besides the text.
fn thorough(targets: Vec<RedactionTarget>) -> RedactionPlan {
    RedactionPlan {
        targets,
        overlay_text: Some("gone".to_string()),
        strip_metadata: Some(true),
        strip_attachments: Some(true),
        strip_navigation: Some(true),
        allow_invalidating_signatures: Some(true),
        ..Default::default()
    }
}

#[test]
fn a_refused_apply_leaves_the_document_as_it_was() {
    // The first page is rewritten long before the operator on the second
    // one is met.
    let bytes = two_pages("/Sh1 sh");
    let mut document = PdfDocument::open(&bytes).expect("opens");
    let before = document.save().expect("saves");
    let glyphs = document.page_glyphs(0).expect("extracts").len();
    let both = [0, 1].map(|page| rect(page, 18.0, 98.0, 60.0, 12.0));
    let error = document
        .apply_redactions(thorough(both.to_vec()))
        .expect_err("`sh` is not supported");
    assert!(error.to_string().contains("operator sh"), "{error}");
    assert_eq!(document.save().expect("saves"), before);
    assert_eq!(document.page_glyphs(0).expect("extracts").len(), glyphs);

    // And it takes another plan.
    let [first, _] = both;
    let report = document
        .apply_redactions(thorough(vec![first]))
        .expect("the first page alone applies");
    assert_eq!(report.text_glyphs_removed, 10);
    assert_ne!(document.save().expect("saves"), before);
}

const FORM: u32 = 8;
const IMAGE: u32 = 9;

/// One page with the check's whole field of view on it: "Nora Quill" and
/// "Vale Road" on two lines, "Tarn" in a Form drawn at two places, a rule, a
/// gray image with a ramp, and what else `extra` puts in the page dictionary
/// and `objects` in the file. Object 20 is the outline and 30 the root of the
/// structure tree, if they are there.
fn sheet(content: &str, extra: &str, objects: &[(u32, String)]) -> Vec<u8> {
    let content = format!(
        "BT /F1 12 Tf 20 260 Td (Nora Quill) Tj 0 -30 Td (Vale Road) Tj ET \
         q 1 0 0 1 20 180 cm /Fm Do Q q 1 0 0 1 20 140 cm /Fm Do Q \
         20 100 100 2 re f q 80 0 0 40 200 200 cm /Im Do Q {content}"
    );
    let page = format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Contents 4 0 R {extra} \
         /Resources << /Font << /F1 5 0 R >> /XObject << /Fm {FORM} 0 R /Im {IMAGE} 0 R >> >> >>"
    );
    let ramp: String = (0..32).map(|value| format!("{:02x}", value * 8)).collect();
    let mut all = vec![
        (
            1,
            "<< /Type /Catalog /Pages 2 0 R /Outlines 20 0 R /StructTreeRoot 30 0 R >>".into(),
        ),
        (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into()),
        (3, page),
        (4, stream_body("", &content)),
        (
            5,
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        ),
        (
            FORM,
            stream_body(
                "/Type /XObject /Subtype /Form /BBox [0 -5 60 20]",
                "BT /F1 12 Tf (Tarn) Tj ET",
            ),
        ),
        (
            IMAGE,
            stream_body(
                "/Type /XObject /Subtype /Image /Width 8 /Height 4 /BitsPerComponent 8 \
                 /ColorSpace /DeviceGray /Filter /ASCIIHexDecode",
                &format!("{ramp}>"),
            ),
        ),
    ];
    all.extend_from_slice(objects);
    numbered_pdf(&all)
}

/// Over "Nora" of "Nora Quill", 26 pt wide in 12 pt Helvetica.
fn over_nora() -> RedactionTarget {
    rect(0, 19.0, 257.0, 27.0, 14.0)
}

/// Over the first placement of the Form.
fn over_tarn() -> RedactionTarget {
    rect(0, 18.0, 177.0, 30.0, 14.0)
}

/// Over the left half of the image, a column and a half beyond its middle.
fn over_image() -> RedactionTarget {
    rect(0, 195.0, 195.0, 50.0, 50.0)
}

fn over_rule() -> RedactionTarget {
    rect(0, 50.0, 95.0, 20.0, 10.0)
}

/// A place with nothing on it.
fn over_nothing() -> RedactionTarget {
    rect(0, 150.0, 20.0, 20.0, 20.0)
}

struct Case {
    original: Vec<u8>,
    plan: RedactionPlan,
    /// What the document is rewritten for, when that is something else.
    rewritten_for: Option<RedactionPlan>,
}

impl Case {
    fn new(mode: RedactionMode, targets: Vec<RedactionTarget>) -> Self {
        Self {
            original: sheet("", "", &[]),
            plan: RedactionPlan {
                targets,
                mode: Some(mode),
                ..Default::default()
            },
            rewritten_for: None,
        }
    }

    fn on(self, original: Vec<u8>) -> Self {
        Self { original, ..self }
    }

    /// Rewrites the document for another target than the one it is checked
    /// for: the engine aims at the wrong place and says so with confidence.
    fn missing(self, target: RedactionTarget) -> Self {
        let rewritten_for = Some(RedactionPlan {
            targets: vec![target],
            ..self.plan.clone()
        });
        Self {
            rewritten_for,
            ..self
        }
    }

    fn apply(&self, fault: impl FnOnce(&mut PdfFile, &mut [PageInfo])) -> PdfResult<ApplyReport> {
        let mut document = parse_pdf(&self.original).expect("opens");
        let sizes: Vec<_> = document.pages.iter().map(|p| p.page_box.size()).collect();
        let normalized = |plan: &RedactionPlan| normalize_plan(plan.clone(), &sizes).unwrap();
        let plan = normalized(&self.plan);
        let rewritten_for = self.rewritten_for.as_ref().map_or(plan.clone(), normalized);
        let before = serialize_pdf(&document.file);
        let outcome = apply_with_fault(
            &mut document.file,
            &mut document.pages,
            &plan,
            &rewritten_for,
            fault,
        );
        if outcome.is_err() {
            let after = serialize_pdf(&document.file);
            assert_eq!(before, after, "a refused apply changed the document");
        }
        outcome
    }

    /// Applies without a fault, which has to pass, and then with it, which
    /// must not. Returns what the refusal says.
    fn refused(
        &self,
        check: &str,
        fault: impl FnOnce(&mut PdfFile, &mut [PageInfo]),
    ) -> &'static str {
        if self.rewritten_for.is_none() {
            self.apply(|_, _| {}).expect("passes without the fault");
        }
        let error = self.apply(fault).expect_err("the fault must be noticed");
        let message = error.to_string();
        for content in ["Nora", "Quill", "Tarn", "Vale"] {
            assert!(!message.contains(content), "{message}");
        }
        match error {
            PdfError::VerificationFailed {
                check: found,
                reason,
                ..
            } => {
                assert_eq!(found, check, "{message}");
                reason
            }
            other => panic!("not a failed verification: {other}"),
        }
    }
}

/// Changes the content of a stream object, decoded, which has to hold `from`.
fn edit(file: &mut PdfFile, stream: ObjectRef, from: &str, to: &str) {
    let Ok(PdfObject::Stream(stream)) = file.get_object_mut(stream) else {
        panic!("not a stream");
    };
    let content = String::from_utf8(decode_stream(stream).expect("decodes")).expect("ASCII");
    assert!(content.contains(from), "{from:?} is not in {content}");
    stream.data = content.replacen(from, to, 1).into_bytes().into();
    stream.dict.remove("Filter");
}

fn edit_page(from: &str, to: &str) -> impl FnOnce(&mut PdfFile, &mut [PageInfo]) {
    let (from, to) = (from.to_string(), to.to_string());
    move |file, pages| edit(file, pages[0].content_refs[0], &from, &to)
}

/// The XObject the page calls `name` now.
fn xobject(page: &PageInfo, name: &str) -> ObjectRef {
    let xobjects = page
        .resources
        .get("XObject")
        .and_then(|x| x.as_dictionary());
    match xobjects.and_then(|xobjects| xobjects.get(name)) {
        Some(PdfValue::Reference(object_ref)) => *object_ref,
        other => panic!("{name} is {other:?}"),
    }
}

const MODES: [RedactionMode; 3] = [
    RedactionMode::Redact,
    RedactionMode::Erase,
    RedactionMode::Strip,
];

#[test]
fn a_correct_apply_passes_every_check() {
    let targets = || {
        vec![
            over_nora(),
            over_tarn(),
            over_image(),
            over_rule(),
            over_nothing(),
        ]
    };
    for mode in MODES {
        let mut case = Case::new(mode, targets());
        if mode == RedactionMode::Redact {
            case.plan.overlay_text = Some("(gone)".to_string());
        }
        let report = case.apply(|_, _| {}).expect("applies");
        assert_eq!(report.text_glyphs_removed, 8);
        assert_eq!(report.image_draws_masked, 1);
        assert_eq!(report.path_paints_removed, 1);
    }
}

/// Numbers from a fixed seed, so a failure can be repeated.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, from: f64, to: f64) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        let share = (self.0 >> 12) as f64 / (1u64 << 52) as f64;
        // Two decimals, as producers write them.
        ((from + (to - from) * share) * 100.0).round() / 100.0
    }

    fn pick<'a>(&mut self, choices: &[&'a str]) -> &'a str {
        choices[self.roll(0.0, choices.len() as f64 - 0.01) as usize]
    }
}

/// A check that refuses correct output is worse than none. Pages full of
/// turned, slanted and overlapping things, under targets just as wild.
#[test]
fn nothing_correct_is_refused() {
    let mut dice = Dice(0x0dd5_eed5);
    let mut met = [0; 3];
    for round in 0..200 {
        let mut items: Vec<String> = Vec::new();
        for _ in 0..12 {
            let place = |dice: &mut Dice| {
                let turn = [
                    dice.roll(0.3, 1.8),
                    dice.roll(-0.8, 0.8),
                    dice.roll(-0.8, 0.8),
                    dice.roll(-1.8, 1.8),
                ];
                let [a, b, c, d] = turn;
                let (e, f) = (dice.roll(20.0, 280.0), dice.roll(20.0, 280.0));
                format!("{a} {b} {c} {d} {e} {f}")
            };
            let near =
                |dice: &mut Dice| format!("{} {}", dice.roll(-60.0, 60.0), dice.roll(-60.0, 60.0));
            let matrix = place(&mut dice);
            items.push(match dice.roll(0.0, 5.99) as u32 {
                0 => format!(
                    "BT /F1 {} Tf {} Tc {} Tw {} Tz {matrix} Tm {} TL {} T* (Vale Road) ' ET ",
                    dice.roll(-14.0, 16.0),
                    dice.roll(-1.0, 2.0),
                    dice.roll(-3.0, 9.0),
                    dice.roll(-110.0, 130.0),
                    dice.roll(4.0, 20.0),
                    dice.pick(&[
                        "(Nora) Tj",
                        "[(No) -300 (ra) 90 (Quill)] TJ",
                        "1 .5 (Nora) \""
                    ]),
                ),
                1 => format!("q {matrix} cm /Fm Do Q "),
                2 => format!("q {matrix} cm 40 0 0 30 0 0 cm /Im Do Q "),
                kind => {
                    let mut path = format!("{} m ", near(&mut dice));
                    for _ in 0..dice.roll(1.0, 5.0) as u32 {
                        path += &match dice.roll(0.0, 3.0) as u32 {
                            0 => format!(
                                "{} {} {} c ",
                                near(&mut dice),
                                near(&mut dice),
                                near(&mut dice)
                            ),
                            1 => format!("{} 20 {} re ", near(&mut dice), dice.roll(-30.0, 30.0)),
                            _ => format!("{} l ", near(&mut dice)),
                        };
                    }
                    let style = format!(
                        "{} w {} J {} j {} d",
                        dice.pick(&["0", ".4", "3", "14"]),
                        dice.pick(&["0", "1", "2"]),
                        dice.pick(&["0", "1", "2"]),
                        dice.pick(&["[] 0", "[] 0", "[5 3] 1"]),
                    );
                    let paint = if kind == 3 {
                        ["S", "s", "B", "b*"]
                    } else {
                        ["f", "f*", "W n", "h S"]
                    };
                    format!("q {matrix} cm {style} {path} {} Q ", dice.pick(&paint))
                }
            });
        }
        let targets: Vec<RedactionTarget> = (0..1 + round % 4)
            .map(|index| {
                let (x, y) = (dice.roll(20.0, 240.0), dice.roll(20.0, 240.0));
                let (width, height) = (dice.roll(0.5, 90.0), dice.roll(0.5, 40.0));
                if index % 2 == 0 {
                    return rect(0, x, y, width, height);
                }
                let (dx, dy) = (dice.roll(-20.0, 20.0), dice.roll(-9.0, 9.0));
                let corner = |x: f64, y: f64| Point { x, y };
                RedactionTarget::Quad {
                    page_index: 0,
                    points: [
                        corner(x, y),
                        corner(x + width, y + dy),
                        corner(x + width + dx, y + dy + height),
                        corner(x + dx, y + height),
                    ],
                    label: None,
                }
            })
            .collect();
        for mode in MODES {
            let apply = |items: &[String]| {
                let original = sheet(&items.concat(), "", &[]);
                let mut case = Case::new(mode, targets.clone()).on(original);
                case.plan.min_glyph_overlap = Some([0.0, 0.0, 0.1, 0.2][round / 4 % 4]);
                case.apply(|_, _| {})
            };
            let report = apply(&items).unwrap_or_else(|error| {
                // Say it with as little of the page as it takes.
                for index in (0..items.len()).rev() {
                    let mut fewer = items.clone();
                    fewer.remove(index);
                    if apply(&fewer).is_err() {
                        items = fewer;
                    }
                }
                panic!("round {round}, {mode:?}: {error}\n{items:?}\n{targets:?}")
            });
            met[0] += report.text_glyphs_removed;
            met[1] += report.path_paints_removed;
            met[2] += report.image_draws_masked;
        }
    }
    assert!(met.iter().all(|count| *count > 200), "{met:?}");
}

#[test]
fn ledger_a_letter_too_many_is_gone() {
    for mode in MODES {
        let case = Case::new(mode, vec![over_nora()]);
        case.refused("ledger", edit_page("Quill", "Quil"));
        // The last one on the page.
        case.refused("ledger", edit_page("(Vale Road) Tj", "(Vale Roa) Tj"));
    }
}

#[test]
fn ledger_a_removed_letter_is_back() {
    for mode in MODES {
        let case = Case::new(mode, vec![over_nora()]);
        case.refused("ledger", edit_page("( Quill)", "(a Quill)"));
        case.refused(
            "ledger",
            edit_page("(Vale Road) Tj", "(Vale Road) Tj (a) Tj"),
        );
    }
}

#[test]
fn ledger_the_copy_of_a_form_is_drawn_at_the_other_place_as_well() {
    let case = Case::new(RedactionMode::Erase, vec![over_tarn()]);
    case.refused("ledger", edit_page("/Fm Do", "/Fm-1 Do"));
    // And the original at the place the copy was made for.
    case.refused("ledger", edit_page("/Fm-1 Do", "/Fm Do"));
}

#[test]
fn ledger_the_page_can_no_longer_be_read() {
    let case = Case::new(RedactionMode::Erase, vec![over_nora()]);
    let reason = case.refused("ledger", edit_page("/F1 12 Tf", ""));
    assert_eq!(reason, "the page can no longer be read");
}

#[test]
fn ledger_text_went_that_no_target_touches() {
    let case = Case::new(RedactionMode::Erase, vec![over_nothing()]).missing(over_nora());
    let reason = case.refused("ledger", |_, _| {});
    assert_eq!(reason, "text was removed that no target touches");
}

#[test]
fn stillness_the_rest_of_the_line_moved() {
    let case = Case::new(RedactionMode::Erase, vec![over_nora()]);
    // "Nora" advances 2167 units, and 0.05 pt at 12 pt are 4.2 of them.
    case.refused("stillness", edit_page("[-2167", "[-2162"));
    case.apply(edit_page("[-2167", "[-2165"))
        .expect("within the tolerance");
    // In strip mode it is the line that closes up that has to be right.
    let case = Case::new(RedactionMode::Strip, vec![over_nora()]);
    case.refused("stillness", edit_page("( Quill)", "-20 Tz 20 Tz ( Quill)"));
}

#[test]
fn stillness_a_line_turned_on_the_spot() {
    let case = Case::new(RedactionMode::Erase, vec![over_nora()]);
    // Its first letter stays where it was.
    let fault = edit_page("0 -30 Td", "0.9 0.1 -0.1 0.9 20 230 Tm");
    case.refused("stillness", fault);
}

#[test]
fn stillness_text_in_a_form_moved() {
    let case = Case::new(RedactionMode::Erase, vec![over_nora()]);
    case.refused(
        "stillness",
        edit_page("1 0 0 1 20 140 cm", "1 0 0 1 20 141 cm"),
    );
}

#[test]
fn emptiness_text_a_path_or_an_image_was_missed() {
    for (target, reason) in [
        (over_nora(), "text under a target was left"),
        (over_tarn(), "text under a target was left"),
        (over_rule(), "a drawn path under a target was left"),
        (over_image(), "an image under a target was left"),
    ] {
        for mode in MODES {
            let case = Case::new(mode, vec![target.clone()]).missing(over_nothing());
            assert_eq!(case.refused("emptiness", |_, _| {}), reason);
        }
    }
}

#[test]
fn emptiness_a_line_is_as_wide_as_its_pen() {
    // The path itself runs 6 pt below the target.
    let line = sheet("q 20 w 20 60 m 120 60 l S Q", "", &[]);
    let target = rect(0, 50.0, 66.0, 10.0, 20.0);
    let case = Case::new(RedactionMode::Erase, vec![target]).on(line);
    case.apply(|_, _| {}).expect("the engine cuts it");
    let missed = case.missing(over_nothing());
    missed.refused("emptiness", |_, _| {});
}

#[test]
fn emptiness_the_samples_of_an_image_are_back() {
    let case = Case::new(RedactionMode::Erase, vec![over_image()]);
    let reason = case.refused("emptiness", |file, pages| {
        let copy = xobject(&pages[0], "Im");
        assert_ne!(copy.object_number, IMAGE);
        let Ok(PdfObject::Stream(copy)) = file.get_object_mut(copy) else {
            panic!("not a stream");
        };
        copy.data = (0..32).map(|value| value * 8).collect::<Vec<u8>>().into();
        copy.dict.remove("Filter");
    });
    assert_eq!(reason, "an image is not masked under a target");
}

#[test]
fn mark_missing_moved_or_not_the_last_thing_painted() {
    let case = Case::new(RedactionMode::Redact, vec![over_nora(), over_nothing()]);
    for (from, to) in [
        // The second fill is gone, or all of it is beside the targets.
        ("150 20 m\n170 20 l\n170 40 l\n150 40 l\nh\nf\n", ""),
        ("1 -0 -0 1 0 0 cm", "1 -0 -0 1 0 60 cm"),
        ("0 0 0 rg", "1 1 1 rg"),
        ("0 0 0 rg", "0 0 0 rg /Clear gs"),
        ("0 0 0 rg", "0 0 0 rg 0 0 1 1 re W n"),
        ("0 0 0 rg", "0 0 0 rg /OC /Hidden BDC"),
    ] {
        case.refused("mark", |file, pages| {
            let content = pages[0].content_refs[0];
            // Numbers are written as they come out, so look them up.
            let from = from.replace("0 0 0 rg", "0.000 0.000 0.000 rg");
            edit(file, content, &from, to);
        });
    }
    let painted_over = |paint: &'static str| {
        move |file: &mut PdfFile, pages: &mut [PageInfo]| {
            let content = pages[0].content_refs[0];
            let Ok(PdfObject::Stream(stream)) = file.get_object_mut(content) else {
                panic!("not a stream");
            };
            let mut data = decode_stream(stream).expect("decodes");
            data.extend_from_slice(paint.as_bytes());
            stream.data = data.into();
            stream.dict.remove("Filter");
        }
    };
    case.refused("mark", painted_over("1 g 200 20 50 50 re f\n"));
    case.refused("mark", painted_over("q 9 0 0 9 200 20 cm /Im Do Q\n"));
}

#[test]
fn mark_a_stray_restore_undoes_the_wrapper() {
    // What the page itself leaves behind reaches the mark: T8 and T9 of the
    // investigation.
    let case = Case::new(RedactionMode::Redact, vec![over_nothing()]);
    let case = case.on(sheet("q 2 0 0 2 0 0 cm", "", &[]));
    let fault = |file: &mut PdfFile, pages: &mut [PageInfo]| {
        // The `q` in front of everything goes.
        edit(file, pages[0].content_refs[0], "q\n", "");
    };
    case.refused("mark", fault);
}

#[test]
fn mark_a_label_says_something_else() {
    let mut case = Case::new(RedactionMode::Redact, vec![over_nothing()]);
    case.plan.overlay_text = Some("gone".to_string());
    case.refused("mark", edit_page("(gone) Tj", ""));
    case.refused("ledger", edit_page("(gone) Tj", "(done) Tj"));
}

#[test]
fn references_an_object_in_use_was_deleted() {
    let case = Case::new(RedactionMode::Erase, vec![over_rule()]);
    // The image is not looked into where no target is, but it must be there.
    case.refused("references", |file, _| {
        file.objects.remove(&ObjectRef::new(IMAGE, 0));
    });
}

#[test]
fn residue_replacement_text_of_a_mark_is_back() {
    let content = "/Span << /ActualText (Nora) >> BDC BT /F1 12 Tf 20 60 Td (N.) Tj ET EMC";
    let case = Case::new(RedactionMode::Erase, vec![over_nora()]);
    // What describes other content is no copy of the removed word as long as
    // it says something else.
    let other = sheet(&content.replace("Nora", "Norah"), "", &[]);
    let case = case.on(other);
    case.refused("residue", edit_page("(Norah)", "(Nora)"));
}

/// Nobody can put a target over a description, so the apply cleans those
/// that say the removed word, whatever they describe.
#[test]
fn residue_the_description_of_something_else_on_the_page_goes() {
    let content = "/Figure << /MCID 0 /Alt (Nora) >> BDC 200 20 9 9 re f EMC \
                   /Span << /MCID 1 /ActualText (Lake) >> BDC 220 20 9 9 re f EMC";
    let element = |number: u32, alt: &str| {
        let entries = "/Type /StructElem /S /Figure /P 30 0 R /Pg 3 0 R";
        (
            number,
            format!("<< {entries} /K {} /Alt ({alt}) >>", number - 11),
        )
    };
    let original = sheet(
        content,
        "",
        &[
            (30, "<< /Type /StructTreeRoot /K [11 0 R 12 0 R] >>".into()),
            element(11, "NORA at the lake"),
            element(12, "Lake"),
        ],
    );
    let mut document = PdfDocument::open(&original).expect("opens");
    let plan = RedactionPlan {
        targets: vec![over_nora()],
        ..Default::default()
    };
    document.apply_redactions(plan).expect("applies");
    let saved = document.save().expect("saves");
    common::assert_absent_from_bytes(&saved, "Nora");
    common::assert_absent_from_bytes(&saved, "NORA");
    let saved = parse_pdf(&saved).expect("opens").file;
    let alt = |number| {
        saved
            .get_dictionary(ObjectRef::new(number, 0))
            .unwrap()
            .get("Alt")
    };
    assert_eq!(alt(11), None);
    assert_eq!(
        alt(12),
        Some(&PdfValue::String(PdfString(b"Lake".to_vec())))
    );
}

/// The refusals of the residue check that need no fault: another place on
/// the page says the removed word, and the plan does not reach it.
#[test]
fn residue_an_annotation_or_a_field_beside_the_target() {
    let annotation = |entries: &str| {
        let extra = "/Annots [10 0 R]";
        let objects = [
            (
                10,
                format!("<< /Type /Annot /Rect [200 20 220 40] /P 3 0 R {entries} >>"),
            ),
            (11, "<< /T (name) /V (Nora) /Kids [10 0 R] >>".to_string()),
        ];
        let case = Case::new(RedactionMode::Erase, vec![over_nora()]);
        case.on(sheet("", extra, &objects))
    };
    let expect = |entries: &str, reason: &str| {
        let case = annotation(entries);
        let error = case.apply(|_, _| {}).expect_err("refused").to_string();
        assert!(error.contains(reason), "{error}");
        assert!(error.contains("residue") && !error.contains("Nora"));
        // A target over it makes the plan complete.
        let mut whole = annotation(entries);
        whole.plan.targets.push(rect(0, 199.0, 19.0, 22.0, 22.0));
        whole.apply(|_, _| {}).expect("applies");
    };
    expect(
        "/Subtype /Text /Contents (Ask  NORA.)",
        "comment of an annotation",
    );
    expect("/Subtype /Widget /Parent 11 0 R", "value of a form field");
    annotation("/Subtype /Text /Contents (Ask Norah)")
        .apply(|_, _| {})
        .expect("another word");
}

#[test]
fn residue_what_the_page_still_shows_is_no_secret() {
    let again = "BT /F1 12 Tf 20 60 Td (Nora) Tj ET";
    let extra = "/Annots [10 0 R]";
    let note = "<< /Type /Annot /Subtype /Text /Rect [200 20 220 40] /Contents (Nora) >>";
    let case = Case::new(RedactionMode::Erase, vec![over_nora()]);
    let case = case.on(sheet(again, extra, &[(10, note.to_string())]));
    case.apply(|_, _| {})
        .expect("the second one was not targeted");
}

#[test]
fn residue_in_another_part_of_the_document_is_a_warning() {
    let outline = |title: &str| {
        let objects = [
            (20, "<< /First 21 0 R /Last 21 0 R /Count 1 >>".to_string()),
            (
                21,
                format!("<< /Title ({title}) /Parent 20 0 R /Dest [3 0 R /Fit] >>"),
            ),
        ];
        let case = Case::new(RedactionMode::Erase, vec![over_nora()]);
        case.on(sheet("", "", &objects))
    };
    // A name in a title is reported once, and never quoted.
    let warnings = outline("Letter to Nora").apply(|_, _| {}).unwrap().warnings;
    let [warning] = warnings.as_slice() else {
        panic!("one warning, not {warnings:?}");
    };
    assert!(warning.contains("outline titles") && !warning.contains("Nora"));
    // The check has its own eyes for it.
    let warnings = outline("Letter")
        .apply(|file, _| {
            let title = file.get_object_mut(ObjectRef::new(21, 0));
            let Ok(PdfObject::Value(PdfValue::Dictionary(item))) = title else {
                panic!("no outline item");
            };
            let title = PdfValue::String(PdfString(b"To Nora".to_vec()));
            item.insert("Title".to_string(), title);
        })
        .expect("a warning only")
        .warnings;
    let [warning] = warnings.as_slice() else {
        panic!("one warning, not {warnings:?}");
    };
    assert!(warning.contains("titles of the outline") && !warning.contains("Nora"));
}

/// Found by the check: the pop-up went from the page and the file, and stayed
/// in the engine's own list of annotations. The next apply wrote it back into
/// `/Annots`, where it led nowhere.
#[test]
fn a_popup_nobody_owns_is_forgotten_by_the_engine_too() {
    let extra = "/Annots [10 0 R 11 0 R 12 0 R]";
    let note = |kind: &str, x: u32| {
        format!(
            "<< /Type /Annot /Subtype /{kind} /Rect [{x} 20 {} 40] >>",
            x + 9
        )
    };
    let objects = [
        (10, note("Popup", 200)),
        (11, note("Text", 220)),
        (12, note("Text", 240)),
    ];
    let original = sheet("", extra, &objects);
    let mut document = PdfDocument::open(&original).expect("opens");
    for target in [over_nora(), rect(0, 219.0, 19.0, 12.0, 22.0)] {
        document
            .apply_redactions(RedactionPlan {
                targets: vec![target],
                ..Default::default()
            })
            .expect("applies");
    }
    let saved = parse_pdf(&document.save().expect("saves")).expect("opens");
    let page = saved.file.get_dictionary(saved.pages[0].page_ref).unwrap();
    let left = PdfValue::Reference(ObjectRef::new(12, 0));
    assert_eq!(page.get("Annots"), Some(&PdfValue::Array(vec![left])));
}

/// A layer that begins in one content stream and ends in the next. Its second
/// half used to stay, and to become visible.
#[test]
fn a_hidden_layer_goes_with_the_streams_it_runs_through() {
    let show = |text: &str, y: u32| format!("BT /F1 12 Tf 20 {y} Td ({text}) Tj ET");
    let page = "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Contents [4 0 R 6 0 R 7 0 R] \
                /Resources << /Font << /F1 5 0 R >> /Properties << /Hid 8 0 R >> >> >>";
    let layers = "<< /Type /Catalog /Pages 2 0 R \
                  /OCProperties << /OCGs [8 0 R] /D << /OFF [8 0 R] >> >> >>";
    let first = format!("{} /OC /Hid BDC {}", show("Nora", 260), show("Tarn", 230));
    let last = format!("{} EMC {}", show("Vale", 170), show("Quill", 140));
    let original = numbered_pdf(&[
        (1, layers.to_string()),
        (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string()),
        (3, page.to_string()),
        (4, stream_body("", &first)),
        (
            5,
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        ),
        (6, stream_body("", &show("Tarn", 200))),
        (7, stream_body("", &last)),
        (8, "<< /Type /OCG /Name (Hidden) >>".to_string()),
    ]);
    // With a target on the page and without any.
    for (targets, text) in [(vec![over_nora()], "Quill"), (vec![], "Nora\nQuill")] {
        let mut document = PdfDocument::open(&original).expect("opens");
        let plan = RedactionPlan {
            targets,
            sanitize_hidden_ocgs: Some(true),
            ..Default::default()
        };
        document.apply_redactions(plan).expect("applies");
        let left = document.extract_text(0).expect("extracts").text;
        assert_eq!(
            left.split_whitespace().collect::<Vec<_>>(),
            text.lines().collect::<Vec<_>>()
        );
    }
}

/// More operands than an operator takes: renderers go by the last ones. The
/// engine read "Vale" here, where "Nora" is to be seen, and left it there.
#[test]
fn the_last_operands_are_the_ones_that_count() {
    let content = "BT /F1 12 Tf 9 9 20 60 Td (Vale) (Nora) Tj ET 7 1 0 0 1 200 0 cm /X /Fm Do";
    let original = sheet(content, "", &[]);
    let mut document = PdfDocument::open(&original).expect("opens");
    assert_eq!(document.search_text(0, "Nora").expect("searches").len(), 2);
    assert_eq!(document.search_text(0, "Vale").expect("searches").len(), 1);
    // The Form for the third time, at (200, 0).
    assert_eq!(document.search_text(0, "Tarn").expect("searches").len(), 3);
    let plan = RedactionPlan {
        targets: vec![over_nora(), rect(0, 19.0, 57.0, 27.0, 14.0)],
        ..Default::default()
    };
    document.apply_redactions(plan).expect("applies");
    common::assert_absent_from_bytes(&document.save().expect("saves"), "Nora");
}

/// What each target removed, as (glyphs, text, paths, images, annotations).
fn removed_by_target(case: &Case) -> Vec<(usize, String, usize, usize, usize)> {
    let report = case.apply(|_, _| {}).expect("applies");
    let targets = report.targets.into_iter().enumerate();
    targets
        .map(|(index, target)| {
            assert_eq!(target.plan_index, index);
            (
                target.glyphs_removed,
                target.removed_text,
                target.paths_removed,
                target.images_removed,
                target.annotations_removed,
            )
        })
        .collect()
}

#[test]
fn the_report_says_what_each_target_removed() {
    let targets = vec![
        over_nora(),
        over_tarn(),
        over_image(),
        over_rule(),
        over_nothing(),
        // Both lines, so "Nora" goes with this one too.
        rect(0, 18.0, 226.0, 80.0, 45.0),
    ];
    let expected = [
        (4, "Nora", 0, 0, 0),
        (4, "Tarn", 0, 0, 0),
        (0, "", 0, 1, 0),
        (0, "", 1, 0, 0),
        (0, "", 0, 0, 0),
        (19, "Nora Quill\nVale Road", 0, 0, 0),
    ]
    .map(|(glyphs, text, paths, images, notes)| (glyphs, text.to_string(), paths, images, notes));
    for mode in MODES {
        let case = Case::new(mode, targets.clone());
        assert_eq!(removed_by_target(&case), expected);
        let report = case.apply(|_, _| {}).expect("applies");
        // Eight of them count for two targets.
        assert_eq!(report.text_glyphs_removed, 23);
        let empty = "page 0: target 4 removed nothing";
        assert!(report.warnings.iter().any(|warning| warning == empty));
        assert!(!report.warnings.iter().any(|w| w.contains("Nora")));
    }
}

#[test]
fn the_report_joins_what_a_target_removed_in_reading_order() {
    // Drawn backwards, with a word that stays in the middle, and an
    // invisible copy.
    let content = "BT /F1 12 Tf 80 60 Td (Hill) Tj -60 0 Td (Nora) Tj 31 0 Td (Mae) Tj ET \
                   BT /F1 12 Tf 3 Tr 20 40 Td (Sel) Tj 40 0 Td (va) Tj ET";
    let corners = |x: f64, y: f64, width: f64| rect_corners(x, y, x + width, y + 12.0);
    let quads = vec![
        corners(79.0, 58.0, 30.0),
        corners(19.0, 58.0, 28.0),
        corners(19.0, 38.0, 70.0),
    ];
    let target = RedactionTarget::QuadGroup {
        page_index: 0,
        quads,
        label: None,
    };
    let case = Case::new(RedactionMode::Erase, vec![target]).on(sheet(content, "", &[]));
    let [(glyphs, text, ..)] = &removed_by_target(&case)[..] else {
        panic!("one target");
    };
    assert_eq!((*glyphs, text.as_str()), (13, "Nora Hill\nSel va"));
}

fn rect_corners(left: f64, bottom: f64, right: f64, top: f64) -> [Point; 4] {
    [(left, bottom), (right, bottom), (right, top), (left, top)].map(|(x, y)| Point { x, y })
}

#[test]
fn the_report_counts_annotations_for_the_target_that_reaches_them() {
    let note = "<< /Type /Annot /Subtype /Text /Rect [200 20 220 40] /Popup 11 0 R >>";
    let popup = "<< /Type /Annot /Subtype /Popup /Rect [280 280 290 290] /Parent 10 0 R >>";
    let objects = [(10, note.to_string()), (11, popup.to_string())];
    let original = sheet("", "/Annots [10 0 R 11 0 R]", &objects);
    let targets = vec![over_nora(), rect(0, 199.0, 19.0, 22.0, 22.0)];
    let case = Case::new(RedactionMode::Erase, targets).on(original);
    let counts: Vec<usize> = removed_by_target(&case).iter().map(|t| t.4).collect();
    assert_eq!(counts, [0, 2]);
}

#[test]
fn two_targets_that_only_together_cover_enough_of_a_letter_both_removed_it() {
    // An "N" reaches from 1.44 below the baseline to 9.12 above it. Each box
    // covers 1.4 of these 10.56 points, from outside.
    let targets = vec![
        rect(0, 20.5, 250.0, 7.0, 9.96),
        rect(0, 20.5, 267.72, 7.0, 9.96),
    ];
    let mut case = Case::new(RedactionMode::Erase, targets);
    case.plan.min_glyph_overlap = Some(0.2);
    let expected = (1, "N".to_string(), 0, 0, 0);
    assert_eq!(removed_by_target(&case), [expected.clone(), expected]);
}

/// The wire names, which the SDK and other callers go by.
#[test]
fn the_report_of_a_target_has_stable_names() {
    let case = Case::new(RedactionMode::Erase, vec![over_nora()]);
    let report = case.apply(|_, _| {}).expect("applies");
    let json = serde_json::to_value(&report.targets).expect("serializes");
    let expected = serde_json::json!([{
        "plan_index": 0,
        "glyphs_removed": 4,
        "removed_text": "Nora",
        "paths_removed": 0,
        "images_removed": 0,
        "annotations_removed": 0,
    }]);
    assert_eq!(json, expected);
}

/// The page with one annotation, object 10, and what else `objects` holds.
fn with_annotation(annotation: &str, objects: &[(u32, String)]) -> Vec<u8> {
    let annotation = format!("<< /Type /Annot /P 3 0 R {annotation} >>");
    let mut all = vec![(10, annotation)];
    all.extend_from_slice(objects);
    sheet("", "/Annots [10 0 R]", &all)
}

/// Puts back what the document had under these numbers.
fn restore(file: &mut PdfFile, original: &[u8], numbers: &[u32]) {
    let original = parse_pdf(original).expect("opens").file;
    for number in numbers {
        let object_ref = ObjectRef::new(*number, 0);
        file.objects
            .insert(object_ref, original.objects[&object_ref].clone());
    }
}

fn dictionary(file: &mut PdfFile, object_ref: ObjectRef) -> &mut PdfDictionary {
    match file.get_object_mut(object_ref) {
        Ok(PdfObject::Value(PdfValue::Dictionary(entries))) => entries,
        Ok(PdfObject::Stream(stream)) => &mut stream.dict,
        other => panic!("{other:?}"),
    }
}

/// The document after a change that is easier made in the objects.
fn with_change(original: &[u8], change: impl FnOnce(&mut PdfFile)) -> Vec<u8> {
    let mut document = parse_pdf(original).expect("opens");
    change(&mut document.file);
    serialize_pdf(&document.file)
}

/// One kind of resources of the page.
fn resource<'a>(file: &'a mut PdfFile, kind: &str) -> &'a mut PdfDictionary {
    let page = dictionary(file, ObjectRef::new(3, 0));
    let Some(PdfValue::Dictionary(resources)) = page.get_mut("Resources") else {
        panic!("no resources");
    };
    match resources.get_mut(kind) {
        Some(PdfValue::Dictionary(entries)) => entries,
        other => panic!("{other:?}"),
    }
}

#[test]
fn emptiness_an_annotation_was_missed_or_is_back() {
    let look =
        "/Type /XObject /Subtype /Form /BBox [0 0 60 20] /Resources << /Font << /F1 5 0 R >> >>";
    let look = stream_body(look, "BT /F1 12 Tf 2 5 Td (Tarnmoor) Tj ET");
    let over_note = || rect(0, 190.0, 30.0, 20.0, 30.0);
    for (note, reason) in [
        (
            "/Subtype /FreeText /Rect [200 20 260 40] /AP << /N 11 0 R >>",
            "an annotation under a target was left",
        ),
        // The corners in another order.
        (
            "/Subtype /Link /Rect [260 40 200 20]",
            "an annotation under a target was left",
        ),
        // It could be anywhere.
        (
            "/Subtype /FreeText /AP << /N 11 0 R >>",
            "an annotation under a target was left",
        ),
        (
            "/Subtype /FileAttachment /Rect [9 9 19 19]",
            "an attached file was left",
        ),
    ] {
        let original = with_annotation(note, &[(11, look.clone())]);
        for mode in MODES {
            let case = Case::new(mode, vec![over_note()]).on(original.clone());
            let found = case.refused("emptiness", |file, pages| {
                restore(file, &original, &[10]);
                if note.contains("/AP") {
                    restore(file, &original, &[11]);
                }
                let back = PdfValue::Array(vec![PdfValue::Reference(ObjectRef::new(10, 0))]);
                dictionary(file, pages[0].page_ref).insert("Annots".to_string(), back);
            });
            assert_eq!(found, reason);
        }
    }
    // Missed altogether, as it is when the engine aims at another place.
    let original = with_annotation("/Subtype /Text /Rect [200 20 260 40]", &[]);
    let case = Case::new(RedactionMode::Erase, vec![over_note()]).on(original.clone());
    case.missing(over_nothing()).refused("emptiness", |_, _| {});

    // The plan can ask to keep them.
    let mut case = Case::new(RedactionMode::Erase, vec![over_note()]).on(original);
    case.plan.remove_intersecting_annotations = Some(false);
    case.apply(|_, _| {}).expect("kept on purpose");
}

/// The text of an upright annotation on a turned page is not where its
/// `/Rect` is, see `upright_rect`.
#[test]
fn emptiness_an_annotation_that_stays_upright_on_a_turned_page() {
    let note = "/Subtype /Text /F 16 /Rect [100 100 180 120]";
    let original = with_annotation(note, &[]);
    let original = with_change(&original, |file| {
        dictionary(file, ObjectRef::new(3, 0)).insert("Rotate".to_string(), PdfValue::Integer(90));
    });
    // The corner (100, 120) is at (120, 200) on the turned page.
    let target = rect(0, 160.0, 185.0, 20.0, 10.0);
    let case = Case::new(RedactionMode::Erase, vec![target]).on(original);
    let report = case.apply(|_, _| {}).expect("applies");
    assert_eq!(report.annotations_removed, 1);
    case.missing(over_nothing()).refused("emptiness", |_, _| {});
}

#[test]
fn residue_the_original_is_still_in_the_file() {
    let targets = || vec![over_nora(), over_tarn(), over_image()];
    let original = sheet("", "", &[]);
    for number in [4, FORM, IMAGE] {
        // Tarn is drawn a second time, where no target is, and a second
        // placement keeps the original of a Form.
        let whole = rect(0, 10.0, 130.0, 60.0, 70.0);
        let mut case = Case::new(RedactionMode::Redact, targets()).on(original.clone());
        case.plan.targets.push(whole);
        // Nothing leads to it.
        let reason = case.refused("residue", |file, _| restore(file, &original, &[number]));
        assert_eq!(
            reason,
            "something the document does not use is still in the file"
        );
        // Something does, which no page draws.
        let reason = case.refused("residue", |file, _| {
            restore(file, &original, &[number]);
            let old = PdfValue::Reference(ObjectRef::new(number, 0));
            dictionary(file, ObjectRef::new(1, 0)).insert("Old".to_string(), old);
        });
        assert_eq!(
            reason,
            "the original of redacted content is still in the file"
        );
    }
}

#[test]
fn residue_a_picture_or_private_copy_of_the_page_is_back() {
    let case = Case::new(RedactionMode::Erase, vec![over_nora()]);
    for key in ["Thumb", "PieceInfo"] {
        let copy = PdfValue::Dictionary(PdfDictionary::new());
        let reason = case.refused("residue", |file, pages| {
            dictionary(file, pages[0].page_ref).insert(key.to_string(), copy);
        });
        assert_eq!(reason, "the page still has its thumbnail or private data");
    }
}

#[test]
fn residue_a_description_with_a_word_in_common_is_told() {
    let mark = "/Figure << /MCID 0 /Alt (Nora at the lake) >> BDC 200 20 9 9 re f EMC";
    let element = "<< /Type /StructElem /S /Figure /P 30 0 R /Pg 3 0 R /Alt (Nora at the lake) >>";
    let objects = [
        (30, "<< /Type /StructTreeRoot /K 11 0 R >>".to_string()),
        (11, element.to_string()),
    ];
    let line = rect(0, 18.0, 257.0, 62.0, 14.0);
    for original in [sheet(mark, "", &[]), sheet("", "", &objects)] {
        let case = Case::new(RedactionMode::Erase, vec![line.clone()]).on(original);
        let warnings = case.apply(|_, _| {}).expect("only a word").warnings;
        assert_eq!(
            warnings,
            ["page 0: the description of other content has a word in common with the removed text"]
        );
    }
}

#[test]
fn residue_something_nothing_leads_to_is_in_the_file() {
    let case = Case::new(RedactionMode::Erase, vec![over_nora()]);
    let reason = case.refused("residue", |file, _| {
        let note = PdfValue::String(PdfString(b"Nora".to_vec()));
        file.objects
            .insert(ObjectRef::new(99, 0), PdfObject::Value(note));
    });
    assert_eq!(
        reason,
        "something the document does not use is still in the file"
    );
}

/// An original that is still in use is no fault, and the report says so.
#[test]
fn an_original_that_is_drawn_elsewhere_is_told_and_not_refused() {
    let case = Case::new(RedactionMode::Erase, vec![over_tarn()]);
    let report = case.apply(|_, _| {}).expect("applies");
    let told = |warning: &String| warning.contains("original Form object");
    assert!(report.warnings.iter().any(told), "{:?}", report.warnings);
}

/// Another place can say a part of the removed run.
#[test]
fn residue_a_part_of_a_longer_run() {
    let over_line = || rect(0, 18.0, 257.0, 62.0, 14.0);
    // Two words as one hit, two hits, and one hit under a target for all.
    let plans = [
        vec![over_line()],
        vec![over_nora(), rect(0, 48.5, 257.0, 30.0, 14.0)],
        vec![over_nora(), rect(0, 0.0, 130.0, 180.0, 170.0)],
    ];
    let note = |text: &str| format!("/Subtype /Text /Rect [200 20 220 40] /Contents ({text})");
    for targets in plans {
        for text in ["Nora", "QUILL", "nora quill", "To Nora Quill"] {
            let case = Case::new(RedactionMode::Erase, targets.clone());
            let case = case.on(with_annotation(&note(text), &[]));
            let error = case.apply(|_, _| {}).expect_err("still said").to_string();
            assert!(
                error.contains("comment of an annotation"),
                "{text}: {error}"
            );
        }
        for text in ["", "for", "Quillan", "oraquill", "Lake", "with the tenant"] {
            let case = Case::new(RedactionMode::Erase, targets.clone());
            let case = case.on(with_annotation(&note(text), &[]));
            case.apply(|_, _| {})
                .unwrap_or_else(|error| panic!("{text}, {targets:?}: {error}"));
        }
    }
    // One word of two is told, with the place and without the word.
    let case = Case::new(RedactionMode::Erase, vec![over_line()]);
    let case = case.on(with_annotation(&note("Call Nora"), &[]));
    let warnings = case.apply(|_, _| {}).expect("only a word").warnings;
    assert_eq!(
        warnings,
        [
            "page 0: 1 comment(s) or form field(s) have a word in common with the removed text, \
          the first from 200, 20 to 220, 40"
        ]
    );

    // A target for all of the page does not hide what a smaller one found.
    let both = vec![over_nora(), rect(0, 0.0, 130.0, 180.0, 170.0)];
    let case = Case::new(RedactionMode::Erase, both).on(with_annotation(&note("Call Nora"), &[]));
    case.apply(|_, _| {})
        .expect_err("one target asks for this word");

    // The replacement text of a mark, back after the cleaning.
    let mark = "/Span << /ActualText (Nora) >> BDC EMC";
    let case = Case::new(RedactionMode::Erase, vec![over_line()]).on(sheet(mark, "", &[]));
    case.refused("residue", |file, pages| {
        let content = pages[0].content_refs[0];
        let Ok(PdfObject::Stream(stream)) = file.get_object_mut(content) else {
            panic!("not a stream");
        };
        let mut data = decode_stream(stream).expect("decodes");
        data.extend_from_slice(mark.as_bytes());
        stream.data = data.into();
        stream.dict.remove("Filter");
    });
}

/// The descriptions the engine cleans by itself, for a part of the run too.
#[test]
fn a_description_that_says_a_part_of_the_run_goes() {
    let content = "/Figure << /MCID 0 /Alt (Nora) >> BDC 200 20 9 9 re f EMC";
    let element = "<< /Type /StructElem /S /Figure /P 30 0 R /Pg 3 0 R /K 0 /Alt (Quill) >>";
    let objects = [
        (30, "<< /Type /StructTreeRoot /K 11 0 R >>".to_string()),
        (11, element.to_string()),
    ];
    let line = rect(0, 18.0, 257.0, 62.0, 14.0);
    let case = Case::new(RedactionMode::Erase, vec![line]).on(sheet(content, "", &objects));
    let mut left = Vec::new();
    case.apply(|file, _| left = serialize_pdf(file))
        .expect("applies");
    common::assert_absent_from_bytes(&left, "Nora");
    common::assert_absent_from_bytes(&left, "Quill");
}

#[test]
fn residue_in_every_form_a_value_can_have() {
    let expect = |entries: &str, reason: &str| {
        let objects = [
            (11, stream_body("", "Dear Nora")),
            (12, "<< /T (up) /V [(Vale) (Nora)] >>".to_string()),
        ];
        let entries = format!("/Rect [200 20 220 40] {entries}");
        let case = Case::new(RedactionMode::Erase, vec![over_nora()]);
        let case = case.on(with_annotation(&entries, &objects));
        let error = case.apply(|_, _| {}).expect_err(&entries).to_string();
        assert!(error.contains(reason), "{entries}: {error}");
        assert!(!error.contains("Nora"));
    };
    let value = "value of a form field";
    expect("/Subtype /Widget /T (n) /V 11 0 R", value);
    expect("/Subtype /Widget /T (n) /V [(Vale) (Nora)]", value);
    expect("/Subtype /Widget /Parent 12 0 R", value);
    expect("/Subtype /Widget /T (n) /DV (Nora)", value);
    expect("/Subtype /Widget /T (n) /RV (<p>No<b>ra</b></p>)", value);
    let comment = "comment of an annotation";
    expect(
        "/Subtype /Text /RC (<body><p>To No<i>r</i>a</p></body>)",
        comment,
    );
    expect("/Subtype /Text /RC 11 0 R", comment);
}

/// The same letter as one character, as a letter with a mark, and without.
#[test]
fn residue_an_accent_can_be_written_in_two_ways() {
    let font = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>";
    for written in [
        "<FEFF0041006E0064007200E9>",
        "<FEFF0041006E0064007200650301>",
        "(ANDRE)",
    ] {
        let note = format!("/Subtype /Text /Rect [200 20 220 40] /Contents {written}");
        let objects = [
            (10, format!("<< /Type /Annot /P 3 0 R {note} >>")),
            (12, font.to_string()),
        ];
        let line = "BT /F2 12 Tf 20 60 Td (Andr\\351) Tj ET";
        let original = sheet(line, "/Annots [10 0 R]", &objects);
        let original = with_change(&original, |file| {
            let font = PdfValue::Reference(ObjectRef::new(12, 0));
            resource(file, "Font").insert("F2".to_string(), font);
        });
        let target = rect(0, 18.0, 57.0, 60.0, 14.0);
        let case = Case::new(RedactionMode::Erase, vec![target]).on(original);
        let error = case.apply(|_, _| {}).expect_err(written);
        assert!(error.to_string().contains("comment"), "{written}: {error}");
    }
}

/// The refusal says where to put the target.
#[test]
fn a_refusal_for_an_annotation_says_where_it_is() {
    let note = "/Subtype /Text /Rect [200.4 20 220 40.2] /Contents (Nora)";
    let case = Case::new(RedactionMode::Erase, vec![over_nora()]).on(with_annotation(note, &[]));
    let error = case.apply(|_, _| {}).expect_err("refused");
    let PdfError::VerificationFailed { area, .. } = &error else {
        panic!("{error}");
    };
    assert_eq!(*area, Some([200, 20, 220, 41]));
    assert!(
        error.to_string().ends_with("(from 200, 20 to 220, 41)"),
        "{error}"
    );
}

/// Nobody can put a target over what no viewer shows.
#[test]
fn an_annotation_nobody_sees_goes_when_it_says_removed_text() {
    let field = (11, "<< /T (name) /V (Nora) /Kids [10 0 R] >>".to_string());
    for (note, is_seen) in [
        ("/Subtype /Widget /Parent 11 0 R /Rect [0 0 0 0]", false),
        (
            "/Subtype /Widget /Parent 11 0 R /Rect [200 20 220 40] /F 2",
            false,
        ),
        (
            "/Subtype /Text /Contents (Nora) /Rect [900 900 920 920]",
            false,
        ),
        (
            "/Subtype /Text /Contents (Nora) /Rect [200 20 220 40] /F 32",
            false,
        ),
        // On paper it is there.
        (
            "/Subtype /Text /Contents (Nora) /Rect [200 20 220 40] /F 36",
            true,
        ),
        (
            "/Subtype /Text /Contents (Nora) /Rect [290 290 320 320]",
            true,
        ),
    ] {
        let original = with_annotation(note, std::slice::from_ref(&field));
        let case = Case::new(RedactionMode::Erase, vec![over_nora()]).on(original);
        let mut left = Vec::new();
        let outcome = case.apply(|file, _| left = serialize_pdf(file));
        assert_eq!(outcome.is_err(), is_seen, "{note}: {outcome:?}");
        if let Ok(report) = outcome {
            common::assert_absent_from_bytes(&left, "Nora");
            assert_eq!(report.annotations_removed, 1);
            let told = |warning: &String| warning.contains("no viewer shows");
            assert!(report.warnings.iter().any(told), "{:?}", report.warnings);
        }
    }
    // One that says something else is none of the engine's business.
    let hidden = "/Subtype /Text /Contents (Vale) /Rect [0 0 0 0] /F 2";
    let case = Case::new(RedactionMode::Erase, vec![over_nora()]).on(with_annotation(hidden, &[]));
    assert_eq!(case.apply(|_, _| {}).unwrap().annotations_removed, 0);
}

/// With annotations kept, a target over a comment takes its text.
#[test]
fn a_target_over_a_kept_comment_takes_what_it_says() {
    let note = "/Subtype /Text /Rect [200 20 220 40] /Contents (Nora)";
    for (targets, passes) in [
        (vec![over_nora()], false),
        (vec![over_nora(), rect(0, 199.0, 19.0, 9.0, 9.0)], true),
    ] {
        let mut case = Case::new(RedactionMode::Erase, targets).on(with_annotation(note, &[]));
        case.plan.remove_intersecting_annotations = Some(false);
        let mut left = Vec::new();
        let outcome = case.apply(|file, _| left = serialize_pdf(file));
        assert_eq!(outcome.is_ok(), passes, "{outcome:?}");
        if passes {
            common::assert_absent_from_bytes(&left, "Nora");
            assert_eq!(outcome.unwrap().annotations_removed, 0);
        }
    }
}

#[test]
fn ledger_a_path_or_an_image_beside_the_targets_is_gone_or_moved() {
    for mode in MODES {
        let case = Case::new(mode, vec![over_nora()]);
        let rule = "20 100 100 2 re\nf";
        for (from, to) in [
            (rule, "n"),
            (rule, "20 90 100 2 re\nf"),
            ("/Im Do", ""),
            ("80 0 0 40 200 200 cm", "80 0 0 40 200 100 cm"),
        ] {
            let reason = case.refused("ledger", edit_page(from, to));
            assert_eq!(
                reason,
                "a path or an image that no target touches is gone or moved"
            );
        }
    }
    // What is cut leaves pieces beside the target, and those are no fault.
    Case::new(RedactionMode::Erase, vec![over_rule()])
        .apply(|_, _| {})
        .expect("applies");
}

/// The writer would write a file that nobody can open.
#[test]
fn references_the_page_tree_is_gone() {
    let case = Case::new(RedactionMode::Erase, vec![over_nora()]);
    case.refused("references", |file, _| {
        dictionary(file, ObjectRef::new(1, 0)).remove("Pages");
        file.objects.remove(&ObjectRef::new(2, 0));
    });
}

#[test]
fn references_the_page_is_out_of_the_page_tree() {
    let case = Case::new(RedactionMode::Erase, vec![over_nora()]);
    case.refused("references", |file, _| {
        dictionary(file, ObjectRef::new(2, 0)).insert("Kids".to_string(), PdfValue::Array(vec![]));
    });
}

/// 96 by 64 pixels with black bars of 4 on white, as a JPEG.
fn striped_jpeg(components: usize) -> Vec<u8> {
    let bar = |index: usize| {
        if index / components % 96 / 4 % 2 == 0 {
            0
        } else {
            255
        }
    };
    let samples: Vec<u8> = (0..96 * 64 * components).map(bar).collect();
    let mut data = Vec::new();
    let kind = match components {
        1 => jpeg_encoder::ColorType::Luma,
        3 => jpeg_encoder::ColorType::Rgb,
        _ => jpeg_encoder::ColorType::Cmyk,
    };
    jpeg_encoder::Encoder::new(&mut data, 90)
        .encode(&samples, 96, 64, kind)
        .expect("encodes");
    data
}

#[test]
fn emptiness_the_original_jpeg_or_soft_mask_is_back() {
    for (components, space) in [(1, "DeviceGray"), (3, "DeviceRGB"), (4, "DeviceCMYK")] {
        let original = sheet("q 96 0 0 64 150 20 cm /Im Do Q", "", &[]);
        // A pixel is a point. One line of a scan, a word, and a large part.
        for (x, y, width, height) in [
            (150.0, 40.0, 96.0, 12.0),
            (160.0, 30.0, 30.0, 9.0),
            (155.0, 25.0, 60.0, 50.0),
        ] {
            let case = Case::new(RedactionMode::Erase, vec![rect(0, x, y, width, height)]);
            let case = case.on(original.clone());
            let put = |file: &mut PdfFile, object_ref: ObjectRef| {
                let Ok(PdfObject::Stream(stream)) = file.get_object_mut(object_ref) else {
                    panic!("not a stream");
                };
                let entries = [
                    ("Width", PdfValue::Integer(96)),
                    ("Height", PdfValue::Integer(64)),
                    ("ColorSpace", PdfValue::Name(space.into())),
                    ("Filter", PdfValue::Name("DCTDecode".into())),
                ];
                stream
                    .dict
                    .extend(entries.map(|(key, value)| (key.to_string(), value)));
                stream.data = striped_jpeg(components).into();
            };
            // The document with the JPEG in it.
            let mut document = parse_pdf(&case.original).expect("opens");
            put(&mut document.file, ObjectRef::new(IMAGE, 0));
            let case = case.on(serialize_pdf(&document.file));
            let reason = case.refused("emptiness", |file, pages| {
                put(file, xobject(&pages[0], "Im-1"))
            });
            assert_eq!(reason, "an image is not masked under a target");
        }
    }

    // The same for the soft mask of an image, raw.
    let ramp = |entries: &str| {
        let ramp: String = (0..32).map(|value| format!("{:02x}", value * 8)).collect();
        let entries = format!(
            "/Type /XObject /Subtype /Image /Width 8 /Height 4 /BitsPerComponent 8 \
             /ColorSpace /DeviceGray /Filter /ASCIIHexDecode {entries}"
        );
        stream_body(&entries, &format!("{ramp}>"))
    };
    let mut document = parse_pdf(&sheet("", "", &[(12, ramp(""))])).expect("opens");
    let mask = PdfValue::Reference(ObjectRef::new(12, 0));
    dictionary(&mut document.file, ObjectRef::new(IMAGE, 0)).insert("SMask".to_string(), mask);
    let original = serialize_pdf(&document.file);
    let case = Case::new(RedactionMode::Erase, vec![over_image()]).on(original);
    case.refused("emptiness", |file, pages| {
        let copy = dictionary(file, xobject(&pages[0], "Im"))
            .get("SMask")
            .cloned();
        let Some(PdfValue::Reference(copy)) = copy else {
            panic!("no soft mask");
        };
        let Ok(PdfObject::Stream(copy)) = file.get_object_mut(copy) else {
            panic!("not a stream");
        };
        copy.data = (0..32).map(|value| value * 8).collect::<Vec<u8>>().into();
        copy.dict.remove("Filter");
    });
}

/// Each draw of a masked image used to cost a scan of all its samples.
#[test]
fn an_image_drawn_many_times_is_looked_at_once() {
    let samples = "7f".repeat(1000 * 1000);
    let image = stream_body(
        "/Type /XObject /Subtype /Image /Width 1000 /Height 1000 /BitsPerComponent 8 \
         /ColorSpace /DeviceGray /Filter /ASCIIHexDecode",
        &format!("{samples}>"),
    );
    // Each at another place, so no two of them are the same.
    let draws: String = (0..300)
        .map(|index| {
            format!(
                "q 90 0 0 90 {}.{index:03} 20 cm /Big Do Q ",
                100 + index % 7
            )
        })
        .collect();
    let same = "q 90 0 0 90 100 20 cm ".to_string() + &"/Big Do ".repeat(300) + "Q";
    for content in [draws, same] {
        let original = sheet(&content, "", &[(12, image.clone())]);
        let original = with_change(&original, |file| {
            let image = PdfValue::Reference(ObjectRef::new(12, 0));
            resource(file, "XObject").insert("Big".to_string(), image);
        });
        let target = rect(0, 90.0, 10.0, 60.0, 110.0);
        let case = Case::new(RedactionMode::Erase, vec![target]).on(original);
        let started = common::cpu_time();
        case.apply(|_, _| {}).expect("applies");
        let taken = common::cpu_time() - started;
        assert!(taken.as_secs() < 20, "{taken:?}");
    }
}

/// A file can name the fonts or the resources of one page as something that
/// belongs to another.
#[test]
fn references_a_page_without_a_target_lost_its_resources() {
    let page = ObjectRef::new(4, 0);
    let run = |fault: &dyn Fn(&mut PdfFile, &mut [PageInfo])| {
        let mut document = parse_pdf(&two_pages("")).expect("opens");
        let sizes: Vec<_> = document.pages.iter().map(|p| p.page_box.size()).collect();
        let targets = vec![common::rect(0, 21.0, 100.0, 50.0, 8.0)];
        let plan = RedactionPlan {
            targets,
            ..RedactionPlan::default()
        };
        let plan = normalize_plan(plan, &sizes).expect("a plan");
        assert_eq!(document.pages[1].page_ref, page);
        apply_with_fault(
            &mut document.file,
            &mut document.pages,
            &plan,
            &plan,
            |file, pages| fault(file, pages),
        )
    };
    run(&|_, _| {}).expect("applies without a fault");
    let refused = |fault: &dyn Fn(&mut PdfFile, &mut [PageInfo])| match run(fault) {
        Err(PdfError::VerificationFailed { check, .. }) => assert_eq!(check, "references"),
        other => panic!("{other:?}"),
    };
    // Out of the file alone, out of both, and only one font of them.
    refused(&|file, _| _ = dictionary(file, page).remove("Resources"));
    refused(&|file, pages| {
        dictionary(file, page).insert(
            "Resources".to_string(),
            PdfValue::Dictionary(Default::default()),
        );
        pages[1].resources = Default::default();
    });
    refused(&|file, _| {
        let fonts = PdfValue::Dictionary(Default::default());
        let resources = [("Font".to_string(), fonts)].into();
        dictionary(file, page).insert("Resources".to_string(), PdfValue::Dictionary(resources));
    });
}
