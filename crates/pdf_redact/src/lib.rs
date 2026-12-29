mod annotations;
mod borrowed_names;
mod content;
mod forms;
mod image_mask;
mod image_spec;
mod images;
mod needles;
mod objects;
mod ocg;
mod other_text;
mod overlay;
mod overlay_label;
mod overlay_metrics;
pub mod redact;
mod removed;
mod signatures;
mod target_report;
#[cfg(test)]
mod test_targets;
mod text_ops;
mod vector;
mod verify;
mod visible_area;

#[cfg(feature = "fault-injection")]
pub use redact::apply_with_fault;
pub use redact::{
    ApplyReport, OverlayLabelClip, PageRedactionPlan, RemovedSignature, TargetReport,
    apply_redactions,
};
