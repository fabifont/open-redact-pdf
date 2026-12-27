//! The mark painted over a redacted target, and its label.

use crate::content::{
    balance_drawn_streams, format_number, serialize_operations, wrapped_page_content,
};
use crate::redact::{ApplyReport, OverlayLabelClip};
use pdf_content::Operation;
use pdf_graphics::{Color, Matrix, Point, Quad};
use pdf_objects::{
    ObjectRef, PageInfo, PdfDictionary, PdfError, PdfFile, PdfObject, PdfResult, PdfValue,
};
use pdf_targets::{NormalizedPageTarget, NormalizedRedactionPlan, RedactionMode};

/// Check every overlay label and its concrete text frame, so unsupported text
/// or geometry fails the whole apply before any page is mutated.
pub(crate) fn validate_overlay_labels(plan: &NormalizedRedactionPlan) -> PdfResult<()> {
    if let Some(text) = plan.overlay_text.as_deref() {
        crate::overlay_label::encode_overlay_label(text)?;
    }
    for target in &plan.targets {
        if let Some(label) = target.label.as_deref() {
            crate::overlay_label::encode_overlay_label(label)?;
        }
        if target.label.is_some() || plan.overlay_text.is_some() {
            label_frame(target)?;
        }
    }
    Ok(())
}

/// Label painting inputs for one page: the resource name of the overlay
/// font and the plan level text used for targets that carry no label of
/// their own.
pub(crate) struct OverlayParams<'a> {
    pub(crate) font_name: &'a str,
    pub(crate) fallback_text: Option<&'a str>,
}

/// Overlay content stream plus the per-target label outcomes the caller
/// folds into the `ApplyReport`.
pub(crate) struct OverlayStream {
    pub(crate) bytes: Vec<u8>,
    pub(crate) labels_applied: usize,
    pub(crate) clipped_plan_indices: Vec<usize>,
}

/// A local text coordinate frame contained by one concrete target quad.
/// Quad groups choose their largest usable quad so one label never spans a
/// gap between disjoint redaction regions.
#[derive(Debug, Clone, Copy)]
struct LabelFrame {
    quad: Quad,
    origin: Point,
    x_axis: Point,
    y_axis: Point,
    width: f64,
    height: f64,
    area: f64,
}

fn label_frame(target: &NormalizedPageTarget) -> PdfResult<LabelFrame> {
    let mut best: Option<LabelFrame> = None;
    for &quad in &target.quads {
        let [a, b, c, d] = quad.points;
        let ux = b.x - a.x;
        let uy = b.y - a.y;
        let vx = d.x - a.x;
        let vy = d.y - a.y;
        let width = ux.hypot(uy);
        let height = vx.hypot(vy);
        let cross = ux * vy - uy * vx;
        if !width.is_finite()
            || !height.is_finite()
            || width <= 1e-9
            || height <= 1e-9
            || cross <= 1e-9 * width * height
        {
            continue;
        }

        // A PDF text matrix is affine, so a label can be guaranteed to stay
        // inside the target only when the chosen quad is a parallelogram.
        let expected_c = Point {
            x: b.x + d.x - a.x,
            y: b.y + d.y - a.y,
        };
        let tolerance = 1e-6 * width.max(height).max(1.0);
        if (c.x - expected_c.x).hypot(c.y - expected_c.y) > tolerance {
            continue;
        }

        let frame = LabelFrame {
            quad,
            origin: a,
            x_axis: Point {
                x: ux / width,
                y: uy / width,
            },
            y_axis: Point {
                x: vx / height,
                y: vy / height,
            },
            width,
            height,
            area: cross,
        };
        if best.is_none_or(|current| frame.area > current.area) {
            best = Some(frame);
        }
    }

    best.ok_or_else(|| {
        PdfError::UnsupportedOption(
            "overlay labels require at least one non-degenerate parallelogram quad per target"
                .to_string(),
        )
    })
}

fn push_quad_path(output: &mut String, quad: Quad) {
    let [a, b, c, d] = quad.points;
    output.push_str(&format!(
        "{} {} m\n{} {} l\n{} {} l\n{} {} l\nh\n",
        format_number(a.x),
        format_number(a.y),
        format_number(b.x),
        format_number(b.y),
        format_number(c.x),
        format_number(c.y),
        format_number(d.x),
        format_number(d.y)
    ));
}

pub(crate) fn overlay_stream_bytes(
    targets: &[&NormalizedPageTarget],
    color: Color,
    page_transform: Matrix,
    final_ctm: Matrix,
    overlay: Option<OverlayParams>,
) -> PdfResult<OverlayStream> {
    let inverse_page_transform = page_transform.inverse().ok_or_else(|| {
        PdfError::Unsupported(
            "page transform is singular and cannot be used for overlay painting".to_string(),
        )
    })?;
    let inverse_final_ctm = final_ctm.inverse().ok_or_else(|| {
        PdfError::Unsupported(
            "page content leaves a singular CTM, so redaction overlays cannot be painted safely"
                .to_string(),
        )
    })?;
    // Keep all geometry and text in normalized page space, then map that
    // coordinate system back into PDF user space once. Transforming only
    // positions would leave text sideways on pages with /Rotate.
    let overlay_transform = inverse_page_transform.multiply(inverse_final_ctm);
    let red = f64::from(color.r) / 255.0;
    let green = f64::from(color.g) / 255.0;
    let blue = f64::from(color.b) / 255.0;
    let mut output = String::new();
    output.push_str("q\n");
    output.push_str(&format!(
        "{} {} {} {} {} {} cm\n",
        format_coefficient(overlay_transform.a),
        format_coefficient(overlay_transform.b),
        format_coefficient(overlay_transform.c),
        format_coefficient(overlay_transform.d),
        format_coefficient(overlay_transform.e),
        format_coefficient(overlay_transform.f)
    ));
    output.push_str(&format!("{red:.3} {green:.3} {blue:.3} rg\n"));
    for target in targets {
        for quad in &target.quads {
            push_quad_path(&mut output, *quad);
            output.push_str("f\n");
        }
    }

    let mut labels_applied = 0usize;
    let mut clipped_plan_indices = Vec::new();
    if let Some(params) = overlay {
        // Pick a text color that contrasts with the fill: white on dark fills,
        // black on light fills, by comparing perceived brightness.
        let brightness = 0.299 * red + 0.587 * green + 0.114 * blue;
        let (tr, tg, tb) = if brightness < 0.5 {
            (1.0, 1.0, 1.0)
        } else {
            (0.0, 0.0, 0.0)
        };
        output.push_str(&format!("{tr:.3} {tg:.3} {tb:.3} rg\n"));
        for target in targets {
            let Some(label) = target.label.as_deref().or(params.fallback_text) else {
                continue;
            };
            let encoded = crate::overlay_label::encode_overlay_label(label)?;
            let frame = label_frame(target)?;
            let fit =
                crate::overlay_metrics::fit_label_size(&encoded.bytes, frame.width, frame.height);
            if fit.clipped {
                clipped_plan_indices.push(target.plan_index);
            }
            let baseline = Point {
                x: frame.origin.x
                    + frame.x_axis.x * fit.size * 0.25
                    + frame.y_axis.x * fit.baseline_offset,
                y: frame.origin.y
                    + frame.x_axis.y * fit.size * 0.25
                    + frame.y_axis.y * fit.baseline_offset,
            };
            // Clip to the same concrete quad that owns the label. A group
            // never uses its union bounds, so label ink cannot cross a gap
            // and obscure unrelated content.
            output.push_str("q\n");
            push_quad_path(&mut output, frame.quad);
            output.push_str("W n\n");
            output.push_str("BT\n");
            output.push_str(&format!(
                "/{} {} Tf\n",
                params.font_name,
                format_number(fit.size)
            ));
            output.push_str(&format!(
                "{} {} {} {} {} {} Tm\n",
                format_coefficient(frame.x_axis.x),
                format_coefficient(frame.x_axis.y),
                format_coefficient(frame.y_axis.x),
                format_coefficient(frame.y_axis.y),
                format_number(baseline.x),
                format_number(baseline.y)
            ));
            output.push('(');
            output.push_str(&encoded.escaped);
            output.push_str(") Tj\nET\nQ\n");
            labels_applied += 1;
        }
    }

    output.push_str("Q\n");
    Ok(OverlayStream {
        bytes: output.into_bytes(),
        labels_applied,
        clipped_plan_indices,
    })
}

/// A number of a matrix. The four decimals that do for a position in page
/// space are too few here: coordinates are multiplied by the coefficients,
/// and the translation to user space by `/UserUnit`.
fn format_coefficient(value: f64) -> String {
    format!("{value:.12}")
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_string()
}

/// Synthetic resource name used for the shared Helvetica font that stamps
/// overlay labels. The leading underscore keeps the name out of the range
/// any real PDF producer is likely to pick for its own fonts.
pub(crate) const OVERLAY_FONT_NAME: &str = "_ORP_Overlay";

pub(crate) fn ensure_overlay_font(
    file: &mut PdfFile,
    current: Option<ObjectRef>,
) -> PdfResult<ObjectRef> {
    if let Some(existing) = current {
        return Ok(existing);
    }
    let mut font_dict = PdfDictionary::new();
    font_dict.insert("Type".to_string(), PdfValue::Name("Font".into()));
    font_dict.insert("Subtype".to_string(), PdfValue::Name("Type1".into()));
    font_dict.insert("BaseFont".to_string(), PdfValue::Name("Helvetica".into()));
    font_dict.insert(
        "Encoding".to_string(),
        PdfValue::Name("WinAnsiEncoding".into()),
    );
    let font_ref = file.allocate_object_ref();
    file.insert_object(font_ref, PdfObject::Value(PdfValue::Dictionary(font_dict)));
    Ok(font_ref)
}

pub(crate) fn register_overlay_font_on_page(
    file: &mut PdfFile,
    page_ref: ObjectRef,
    effective_resources: &PdfDictionary,
    font_ref: ObjectRef,
) -> PdfResult<PdfDictionary> {
    // Start from whatever /Font dict the page already has (direct or
    // inherited), extend it with our synthetic overlay font, and write the
    // result back to the page's Resources as a direct dict. The merged
    // dictionary is returned so the caller can refresh its `PageInfo`
    // snapshot; a stale snapshot would leave later in-memory extraction or
    // re-apply unable to resolve the overlay font name.
    let existing_fonts: PdfDictionary = match effective_resources.get("Font") {
        Some(value) => file.resolve_dict(value).cloned().unwrap_or_default(),
        None => PdfDictionary::new(),
    };
    let mut new_fonts = existing_fonts;
    new_fonts.insert(OVERLAY_FONT_NAME.to_string(), PdfValue::Reference(font_ref));
    let mut new_resources = effective_resources.clone();
    new_resources.insert("Font".to_string(), PdfValue::Dictionary(new_fonts));
    match file.get_object_mut(page_ref)? {
        PdfObject::Value(PdfValue::Dictionary(page_dict)) => {
            page_dict.insert(
                "Resources".to_string(),
                PdfValue::Dictionary(new_resources.clone()),
            );
            Ok(new_resources)
        }
        _ => Err(PdfError::Corrupt(format!(
            "page {} {} is not a dictionary",
            page_ref.object_number, page_ref.generation
        ))),
    }
}

/// The bytes of one page's new content stream: the rewritten operations
/// and, in redact mode, the mark painted over them.
#[allow(clippy::too_many_arguments)]
pub(crate) fn compose_page_content(
    file: &mut PdfFile,
    pages: &mut [PageInfo],
    page_index: usize,
    operations: &[Operation],
    targets: &[&NormalizedPageTarget],
    plan: &NormalizedRedactionPlan,
    overlay_font_ref: &mut Option<ObjectRef>,
    report: &mut ApplyReport,
) -> PdfResult<Vec<u8>> {
    let mut page = pages[page_index].clone();
    if plan.mode == RedactionMode::Redact {
        let any_label =
            plan.overlay_text.is_some() || targets.iter().any(|target| target.label.is_some());
        if any_label {
            *overlay_font_ref = Some(ensure_overlay_font(file, *overlay_font_ref)?);
            let new_resources = register_overlay_font_on_page(
                file,
                page.page_ref,
                &page.resources,
                overlay_font_ref.expect("overlay font must be allocated when labels are present"),
            )?;
            pages[page_index].resources = new_resources.into();
            page = pages[page_index].clone();
        }
        if balance_drawn_streams(file, operations, &page.resources)? {
            report.warnings.push(format!(
                "page {page_index}: a Form, soft mask or pattern it draws closed or opened more \
                 than its own content, and was corrected so that the mark is painted on its \
                 target; some viewers, pdf.js among them, can now show other parts of the page \
                 differently, on every page that uses it"
            ));
        }
        let mut content_bytes = wrapped_page_content(operations);
        // The wrap restores the initial graphics state (identity
        // CTM, no clip), so the overlay can draw in mediabox space
        // directly — no need to compensate for whatever CTM the
        // original content left active.
        let overlay = overlay_stream_bytes(
            targets,
            plan.fill_color,
            page.page_box.normalized_transform(),
            Matrix::identity(),
            any_label.then_some(OverlayParams {
                font_name: OVERLAY_FONT_NAME,
                fallback_text: plan.overlay_text.as_deref(),
            }),
        )?;
        report.overlay_labels_applied += overlay.labels_applied;
        report
            .overlay_labels_clipped
            .extend(
                overlay
                    .clipped_plan_indices
                    .into_iter()
                    .map(|target_index| OverlayLabelClip {
                        page_index,
                        target_index,
                    }),
            );
        content_bytes.extend_from_slice(&overlay.bytes);
        Ok(content_bytes)
    } else {
        // Nothing is painted after the content, so what it leaves open does
        // no harm and it stays as the page had it.
        Ok(serialize_operations(operations))
    }
}

#[cfg(test)]
mod tests {
    use super::{OverlayParams, label_frame, overlay_stream_bytes};
    use crate::test_targets::target;
    use pdf_graphics::{Color, Matrix, Point, Quad, Rect};

    #[test]
    fn overlay_maps_the_whole_page_space_for_rotated_pages() {
        let normalized = target(vec![
            Rect {
                x: 10.0,
                y: 20.0,
                width: 60.0,
                height: 15.0,
            }
            .to_quad(),
        ]);
        let overlay = overlay_stream_bytes(
            &[&normalized],
            Color::BLACK,
            Matrix::rotate_degrees(90),
            Matrix::identity(),
            Some(OverlayParams {
                font_name: "ORPLabel",
                fallback_text: None,
            }),
        )
        .expect("rotated overlay should serialize");
        let text = String::from_utf8(overlay.bytes).expect("overlay is ASCII");

        assert!(
            text.contains("0 -1 1 0 0 0 cm"),
            "the inverse page rotation must apply to paths and text: {text}"
        );
        assert!(
            text.contains("1 0 0 1 "),
            "the label's local text frame should remain upright in normalized page space: {text}"
        );
    }

    #[test]
    fn overlay_label_uses_the_rotated_quad_frame_and_clip() {
        let quad = Quad {
            points: [
                Point::new(100.0, 100.0),
                Point::new(140.0, 120.0),
                Point::new(130.0, 140.0),
                Point::new(90.0, 120.0),
            ],
        };
        let normalized = target(vec![quad]);
        let overlay = overlay_stream_bytes(
            &[&normalized],
            Color::BLACK,
            Matrix::identity(),
            Matrix::identity(),
            Some(OverlayParams {
                font_name: "ORPLabel",
                fallback_text: None,
            }),
        )
        .expect("rotated-quad overlay should serialize");
        let text = String::from_utf8(overlay.bytes).expect("overlay is ASCII");

        assert!(
            text.contains("100 100 m\n140 120 l\n130 140 l\n90 120 l\nh\nW n"),
            "the label clip must be the concrete rotated quad: {text}"
        );
        assert!(
            text.contains("0.894427191 0.4472135955 -0.4472135955 0.894427191 "),
            "the text matrix must follow the quad axes: {text}"
        );
    }

    #[test]
    fn quad_group_label_chooses_one_concrete_quad_instead_of_the_union() {
        let small = Rect {
            x: 10.0,
            y: 10.0,
            width: 20.0,
            height: 5.0,
        }
        .to_quad();
        let large = Rect {
            x: 100.0,
            y: 100.0,
            width: 50.0,
            height: 12.0,
        }
        .to_quad();
        let normalized = target(vec![small, large]);

        let frame = label_frame(&normalized).expect("group has usable label quads");
        assert_eq!(frame.quad, large);
        assert_eq!(frame.width, 50.0);
        assert_eq!(frame.height, 12.0);
    }

    #[test]
    fn non_parallelogram_label_geometry_fails_explicitly() {
        let normalized = target(vec![Quad {
            points: [
                Point::new(10.0, 10.0),
                Point::new(50.0, 10.0),
                Point::new(45.0, 30.0),
                Point::new(10.0, 30.0),
            ],
        }]);

        let error = label_frame(&normalized).expect_err("unsafe label geometry must be rejected");
        assert!(error.to_string().contains("parallelogram quad"));
    }
}
