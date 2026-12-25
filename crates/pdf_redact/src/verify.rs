//! The engine's check of its own output, run before an apply returns.
//!
//! Nothing is checked here yet. The only post-apply check in the engine is
//! still `verify_signatures_removed`, which covers signature objects alone.

use pdf_objects::{PageInfo, PdfFile, PdfResult};
use pdf_targets::NormalizedRedactionPlan;

/// Called once, after the last page is rewritten and the displaced objects
/// are swept, so it sees the document exactly as it would be saved.
pub(crate) fn verify_output(
    _file: &PdfFile,
    _pages: &[PageInfo],
    _plan: &NormalizedRedactionPlan,
) -> PdfResult<()> {
    Ok(())
}
