//! What the apply removed, kept for the steps that look for a second copy
//! of it outside the content streams.
//!
//! This is the sensitive text itself: it must not reach a warning, an error
//! or a log.

use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::ops::{Deref, DerefMut};

use crate::other_text::PageChanges;
use crate::text_ops::GlyphRemovalMap;
use pdf_objects::ObjectRef;
use pdf_text::Glyph;

/// By page index, for every page rewritten so far.
pub(crate) type RemovedContent = BTreeMap<usize, PageRemovals>;

/// What was removed from one page and from the Forms it draws.
#[derive(Default)]
#[allow(dead_code)] // The steps that receive it do nothing yet.
pub(crate) struct PageRemovals {
    pub(crate) page: StreamRemovals,
    /// One entry per rewritten copy of a Form, nested ones included.
    pub(crate) forms: FormStep,
    /// What `clean_page` leaves to the step after the last page. The cell is
    /// there because the pages' loop hands the removals out read-only.
    pub(crate) changes: OnceCell<PageChanges>,
}

/// What the Form step did, which is the first to change anything on a page.
#[derive(Default)]
pub(crate) struct FormStep {
    /// The largest object number in the file when the step began: whatever
    /// has a larger one was made for this page or a later one. The trailer's
    /// `/Size` says that only in a file whose trailer is right.
    pub(crate) last_object_before: u32,
    pub(crate) copies: Vec<FormRemovals>,
}

impl Deref for FormStep {
    type Target = Vec<FormRemovals>;

    fn deref(&self) -> &Self::Target {
        &self.copies
    }
}

impl DerefMut for FormStep {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.copies
    }
}

/// What was removed from one content stream.
#[derive(Default)]
#[allow(dead_code)] // The steps that receive it do nothing yet.
pub(crate) struct StreamRemovals {
    /// The removed glyphs in the order the stream draws them.
    pub(crate) glyphs: Vec<Glyph>,
    /// The same removal as byte ranges. The keys index the operations of
    /// the stream as it was before any step rewrote it.
    pub(crate) removals: GlyphRemovalMap,
}

#[allow(dead_code)] // The steps that receive it do nothing yet.
pub(crate) struct FormRemovals {
    /// The Form as the document had it. Still in the file until the sweep,
    /// so its original operations can be parsed again. If the page also
    /// draws it where no target is, redact mode has balanced it in place:
    /// each `Q` or `EMC` with nothing to end is gone, so `stream.removals` may no longer
    /// index it.
    pub(crate) original_ref: ObjectRef,
    /// The redacted copy that replaced it.
    pub(crate) copy_ref: ObjectRef,
    pub(crate) stream: StreamRemovals,
}
