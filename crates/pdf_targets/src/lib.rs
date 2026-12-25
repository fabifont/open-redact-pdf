pub mod targets;

pub use targets::{
    FillColor, NormalizedPageTarget, NormalizedRedactionPlan, QuadTarget, QuadTargetGroup,
    RectTarget, RedactionMode, RedactionPlan, RedactionTarget, UnsupportedImageFallback,
    normalize_plan, targets_select_glyph,
};
