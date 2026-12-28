//! What a file may make the engine do.
//!
//! The engine runs in a browser tab on files from anyone, and a failed
//! allocation there ends the tab. A few bytes can ask for gigabytes: a stream
//! that decompresses a thousandfold, a Form that draws a Form, a table whose
//! ranges repeat. So everything whose size or number the file controls is
//! charged to one [`ResourceLimits`] while the engine works, and passing one
//! of them is [`PdfError::LimitExceeded`], which names it.
//!
//! The charges go to a meter of the current thread. [`within`] sets one up
//! for one call of the engine, and whatever that call runs into charges it
//! without having to be handed it. What was passed stays passed: once a limit
//! is exceeded every later charge fails, and `within` returns that error even
//! when a step in between took the failure for an unreadable font.

use std::cell::RefCell;

use serde::{Deserialize, Serialize};

use crate::error::{PdfError, PdfResult};
use crate::types::{PdfDictionary, PdfValue};

/// The size of a value in memory, the unit in which values are paid for: 32
/// bytes, and 16 in wasm, where a pointer takes four.
const VALUE_SIZE: usize = size_of::<PdfValue>();

/// How long what a limit counts is there.
#[derive(PartialEq)]
enum Span {
    /// For the whole call.
    Call,
    /// For one walk over a page, which begins at zero.
    Page,
    /// Until the walk that asked for it ends. It is on top of what is held
    /// around the walk.
    Held,
}
use Span::{Call, Held, Page};

macro_rules! limits {
    ($($(#[$doc:meta])* $field:ident, $name:ident, $wire:literal, $noun:literal, $span:ident, $bytes:expr, $default:expr;)*) => {
        /// How much a file may ask for. The defaults are far above what
        /// documents need; `docs/internals/03-parsing-model.md` has the
        /// margins that were measured.
        ///
        /// Fields that say "of a page" are counted from zero for each walk
        /// over a page, the Forms it draws included as often as they are
        /// drawn. The others hold for one call: opening, reading a page, or
        /// an apply with all its pages.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "camelCase", default, deny_unknown_fields)]
        pub struct ResourceLimits {
            $($(#[$doc])* pub $field: u64,)*
        }

        impl Default for ResourceLimits {
            fn default() -> Self {
                Self { $($field: $default,)* }
            }
        }

        /// One field of [`ResourceLimits`].
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Limit {
            $($name,)*
        }

        impl Limit {
            /// The name of the field, as JSON and JavaScript spell it.
            pub fn name(self) -> &'static str {
                match self { $(Self::$name => $wire,)* }
            }

            /// What is counted.
            pub fn noun(self) -> &'static str {
                match self { $(Self::$name => $noun,)* }
            }

            /// The memory that one takes.
            fn bytes(self) -> usize {
                match self { $(Self::$name => $bytes,)* }
            }

            fn of(self, limits: &mut ResourceLimits) -> &mut u64 {
                match self { $(Self::$name => &mut limits.$field,)* }
            }
        }

        const NOTHING: ResourceLimits = ResourceLimits { $($field: 0,)* };

        impl ResourceLimits {
            /// Sets the field that JSON calls `name`. Says whether there is one.
            pub fn set(&mut self, name: &str, value: u64) -> bool {
                match name {
                    $($wire => self.$field = value,)*
                    _ => return false,
                }
                true
            }

            /// What a new walk over a page begins with.
            fn for_new_page(self) -> Self {
                Self { $($field: if $span == Page { 0 } else { self.$field },)* }
            }

            /// What counts after a walk that began at `before`.
            fn after_page(self, before: &Self) -> Self {
                Self { $($field: if $span == Call { self.$field } else { before.$field },)* }
            }

            /// The larger of the two, field by field.
            pub fn max(self, other: Self) -> Self {
                Self { $($field: self.$field.max(other.$field),)* }
            }
        }
    };
}

limits! {
    /// Memory for everything that is held at the same time: the file while it
    /// is read, the objects and streams of the document, and what a walk over
    /// a page makes of them. It is an estimate in bytes, made before anything
    /// is allocated.
    memory, Memory, "memory", "bytes of memory", Held, 0, 896 << 20;
    /// Length of the file.
    file_bytes, FileBytes, "fileBytes", "bytes in the file", Call, 1, 384 << 20;
    /// Indirect objects.
    objects, Objects, "objects", "objects", Call, OBJECT_COST * VALUE_SIZE, 2_000_000;
    /// Rows of cross-reference tables and streams, over all revisions.
    xref_rows, XrefRows, "xrefRows", "rows of cross-reference tables", Call, 0, 1 << 24;
    /// What the filters of streams make, each filter of a chain by itself:
    /// while the document is opened, or for one walk over a page. The samples
    /// of images are not in it.
    decoded_bytes, DecodedBytes, "decodedBytes", "bytes of decoded streams", Page, 1, 256 << 20;
    /// Samples of one image under a target, decoded.
    image_bytes, ImageBytes, "imageBytes", "bytes of decoded samples in an image", Page, 1, 512 << 20;
    /// Operators of a page.
    operators, Operators, "operators", "operators on a page", Page, 3 * VALUE_SIZE, 1_000_000;
    /// Path segments of a page; a rectangle has four.
    path_segments, PathSegments, "pathSegments", "path segments on a page", Page, 0, 2_000_000;
    /// Glyphs of a page.
    glyphs, Glyphs, "glyphs", "glyphs on a page", Page, GLYPH_BYTES, 500_000;
    /// How often a page draws a Form, directly or through another.
    form_draws, FormDraws, "formDraws", "Form draws on a page", Page, 0, 50_000;
    /// Entries of the tables of the fonts a page uses: widths, character maps
    /// and encodings.
    font_entries, FontEntries, "fontEntries", "entries in the font tables of a page", Page, 2 * VALUE_SIZE, 2 << 20;
    /// Steps of work in one call, over all pages: about one for an operator
    /// or a glyph, and one for each comparison where two lists of the file
    /// meet. This is what bounds the time.
    steps, Steps, "steps", "steps of work", Call, 0, 100_000_000;
}

/// What extraction keeps of a glyph: its record, in a list that grows, and
/// its share of the text and of the items.
pub const GLYPH_BYTES: usize = 11 * VALUE_SIZE;

/// How many decoded bytes are a step.
const DECODED_BYTES_PER_STEP: usize = 32;

struct Meter {
    limits: ResourceLimits,
    spent: ResourceLimits,
    /// The most that was spent in each field, over all pages.
    most: ResourceLimits,
    exceeded: Option<PdfError>,
    /// Whether the counts of a page belong to a walk that [`page_scope`] began.
    in_page: bool,
}

thread_local! {
    static METER: RefCell<Option<Meter>> = const { RefCell::new(None) };
}

fn with_meter<T>(work: impl FnOnce(Option<&mut Meter>) -> T) -> T {
    METER.with(|meter| work(meter.borrow_mut().as_mut()))
}

/// Runs `work` under `limits`. Inside another call of this function it runs
/// under the limits of that one, whose counts go on.
pub fn within<T>(limits: &ResourceLimits, work: impl FnOnce() -> PdfResult<T>) -> PdfResult<T> {
    if with_meter(|meter| meter.is_some()) {
        return work();
    }
    measured(limits, work).0
}

/// [`within`], and how much of each limit was used. It is what to compare
/// with the limits before changing one.
pub fn measured<T>(
    limits: &ResourceLimits,
    work: impl FnOnce() -> PdfResult<T>,
) -> (PdfResult<T>, ResourceLimits) {
    /// Puts back the meter that was there, also when `work` panics.
    struct Restore(Option<Meter>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let before = self.0.take();
            METER.with(|meter| *meter.borrow_mut() = before);
        }
    }

    let meter = Meter {
        limits: *limits,
        spent: NOTHING,
        most: NOTHING,
        exceeded: None,
        in_page: false,
    };
    let _restore = Restore(METER.with(|current| current.borrow_mut().replace(meter)));
    let result = work();
    let (exceeded, most) = with_meter(|meter| {
        meter.map_or((None, NOTHING), |meter| {
            (meter.exceeded.take(), meter.most.max(meter.spent))
        })
    });
    (exceeded.map_or(result, Err), most)
}

/// While this is there, the counts of a page begin at zero. When it is
/// dropped they are what they were, and so is the memory.
#[must_use]
pub struct PageScope(Option<(ResourceLimits, bool)>);

/// Begins one walk over a page.
pub fn page_scope() -> PageScope {
    PageScope(with_meter(|meter| {
        meter.map(|meter| {
            let before = (meter.spent, meter.in_page);
            meter.spent = meter.spent.for_new_page();
            meter.in_page = true;
            before
        })
    }))
}

impl Drop for PageScope {
    fn drop(&mut self) {
        with_meter(|meter| {
            if let (Some(meter), Some((spent, in_page))) = (meter, self.0.take()) {
                meter.most = meter.most.max(meter.spent);
                meter.spent = meter.spent.after_page(&spent);
                meter.in_page = in_page;
            }
        });
    }
}

/// Runs `work` as one walk over a page.
pub fn for_page<T>(work: impl FnOnce() -> T) -> T {
    let _scope = page_scope();
    work()
}

/// Runs a piece of work that is a part of a walk over a page when there is
/// one, and stands for itself otherwise: decoding or parsing one stream. A
/// step that looks at every page of a document would otherwise count them all
/// as one.
pub fn part_of_page<T>(work: impl FnOnce() -> PdfResult<T>) -> PdfResult<T> {
    within(&ResourceLimits::default(), || {
        if with_meter(|meter| meter.is_some_and(|meter| meter.in_page)) {
            work()
        } else {
            for_page(work)
        }
    })
}

/// Pays for what a filter made, and for the time it took.
pub fn charge_decoded(limit: Limit, length: usize) -> PdfResult<()> {
    charge(limit, length)?;
    charge(Limit::Steps, length / DECODED_BYTES_PER_STEP)
}

/// Pays for `amount` of what `limit` counts, and for the memory it takes,
/// before it is made.
pub fn charge(limit: Limit, amount: usize) -> PdfResult<()> {
    with_meter(|meter| {
        let Some(meter) = meter else { return Ok(()) };
        meter.charge(limit, amount)?;
        match amount.saturating_mul(limit.bytes()) {
            0 => Ok(()),
            bytes => meter.charge(Limit::Memory, bytes),
        }
    })
}

impl Meter {
    fn charge(&mut self, limit: Limit, amount: usize) -> PdfResult<()> {
        if let Some(error) = &self.exceeded {
            return Err(error.clone());
        }
        let spent = limit.of(&mut self.spent);
        *spent = spent.saturating_add(amount as u64);
        let allowed = *limit.of(&mut self.limits);
        if *spent <= allowed {
            return Ok(());
        }
        let error = PdfError::LimitExceeded {
            limit: limit.name(),
            noun: limit.noun(),
            allowed,
        };
        self.exceeded = Some(error.clone());
        Err(error)
    }
}

/// Pays for steps where no error can be returned. The call fails all the same
/// once they are used up, so whoever hears `false` may stop with any answer.
pub fn spend(steps: usize) -> bool {
    charge(Limit::Steps, steps).is_ok()
}

/// Makes room for `more` in a list whose length the file decides. A long one
/// grows by a quarter: doubling asks for three times what it holds.
pub fn grow<T>(list: &mut Vec<T>, more: usize) {
    if list.capacity() - list.len() < more && list.len() >= 1 << 16 {
        list.reserve_exact(more.max(list.len() / 4));
    }
}

/// The digits of a hexadecimal string, white space left out, as bytes
/// (ISO 32000-1 7.3.4.3). `None` when something else is among them.
pub fn unhex(digits: &[u8]) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(digits.len() / 2 + 1);
    let mut high = None;
    for digit in digits {
        let value = match digit {
            b'0'..=b'9' => digit - b'0',
            b'a'..=b'f' => digit - b'a' + 10,
            b'A'..=b'F' => digit - b'A' + 10,
            _ if char::from(*digit).is_ascii() && char::from(*digit).is_whitespace() => continue,
            _ => return None,
        };
        match high.take() {
            None => high = Some(value << 4),
            Some(high) => bytes.push(high | value),
        }
    }
    bytes.extend(high);
    Some(bytes)
}

/// The memory a value takes with all it holds, in bytes.
pub fn memory_of(value: &PdfValue) -> usize {
    whole_cost(value) * VALUE_SIZE
}

/// How much more of `limit` there is.
pub fn left(limit: Limit) -> u64 {
    let of = |limit: Limit| {
        with_meter(|meter| match meter {
            Some(meter) => {
                let spent = *limit.of(&mut meter.spent);
                limit.of(&mut meter.limits).saturating_sub(spent)
            }
            None => *limit.of(&mut ResourceLimits::default()),
        })
    };
    match limit.bytes() as u64 {
        0 => of(limit),
        bytes => of(limit).min(of(Limit::Memory) / bytes),
    }
}

/// The rows of an object in the tables of the parser and of the document, and
/// its counted allocation, in sizes of a value.
pub const OBJECT_COST: usize = 6;

/// What an element of an array costs on top of its value: the list it is in
/// doubles as it grows, and the old one is there until the new one is filled.
/// Without this one array could ask for two gigabytes at once.
pub const ELEMENT_COST: usize = 1;

/// The value itself and, for a name and a string, the buffer it points at, in
/// sizes of a value. What an array or a dictionary holds is not in it.
pub fn value_cost(value: &PdfValue) -> usize {
    let buffer = |length: usize| 2 + length / VALUE_SIZE;
    match value {
        PdfValue::Name(name) => buffer(name.len()),
        PdfValue::String(string) => buffer(string.0.len()),
        _ => 1,
    }
}

/// The key of a dictionary entry and its share of the tree, when the
/// dictionary has `held` entries already. A node of a `BTreeMap` has room for
/// eleven, 632 bytes also for the first. Keys that come in order leave the
/// nodes behind them half full.
pub const fn entry_cost(held: usize) -> usize {
    if held % 6 == 0 { 21 } else { 1 }
}

/// Pays for memory given in sizes of a value.
pub fn charge_values(values: usize) -> PdfResult<()> {
    charge(Limit::Memory, values.saturating_mul(VALUE_SIZE))
}

/// What a value costs with all it holds, in sizes of a value.
pub(crate) fn whole_cost(value: &PdfValue) -> usize {
    value_cost(value)
        + match value {
            PdfValue::Dictionary(dictionary) => dictionary_cost(dictionary),
            PdfValue::Array(items) => items
                .iter()
                .map(|item| ELEMENT_COST + whole_cost(item))
                .sum(),
            _ => 0,
        }
}

/// What a dictionary costs when it is copied, with all it holds.
pub fn dictionary_cost(dictionary: &PdfDictionary) -> usize {
    dictionary
        .iter()
        .enumerate()
        .map(|(held, (key, value))| entry_cost(held) + key.len() / VALUE_SIZE + whole_cost(value))
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits() -> ResourceLimits {
        ResourceLimits {
            glyphs: 10,
            steps: 100,
            ..ResourceLimits::default()
        }
    }

    #[test]
    fn the_error_names_the_limit() {
        let error = within(&limits(), || charge(Limit::Glyphs, 11)).unwrap_err();
        assert_eq!(
            error.to_string(),
            "resource limit exceeded: more than 10 glyphs on a page (glyphs)"
        );
    }

    #[test]
    fn a_limit_that_was_passed_stays_passed() {
        let result = within(&limits(), || {
            let _ = charge(Limit::Glyphs, 11);
            assert!(charge(Limit::Steps, 1).is_err());
            Ok(1)
        });
        assert!(matches!(
            result,
            Err(PdfError::LimitExceeded {
                limit: "glyphs",
                ..
            })
        ));
        // And ends with the call.
        assert_eq!(within(&limits(), || charge(Limit::Glyphs, 10)), Ok(()));
    }

    #[test]
    fn pages_count_from_zero_and_steps_go_on() {
        let (result, most) = measured(&limits(), || {
            charge(Limit::Glyphs, 3)?;
            for _ in 0..3 {
                for_page(|| {
                    charge(Limit::Glyphs, 9)?;
                    charge(Limit::Steps, 9)
                })?;
            }
            charge(Limit::Glyphs, 7)
        });
        assert_eq!(result, Ok(()));
        assert_eq!((most.glyphs, most.steps), (10, 27));
    }

    #[test]
    fn a_page_holds_its_memory_on_top_of_what_is_around_it() {
        let (result, most) = measured(&ResourceLimits::default(), || {
            charge(Limit::Memory, 100)?;
            for_page(|| {
                charge(Limit::Memory, 10)?;
                for_page(|| charge(Limit::Memory, 5))?;
                for_page(|| charge(Limit::Memory, 7))
            })?;
            charge(Limit::Memory, 1)
        });
        assert_eq!((result, most.memory), (Ok(()), 117));
    }

    #[test]
    fn what_is_counted_takes_memory() {
        let limits = ResourceLimits {
            memory: 10 * GLYPH_BYTES as u64,
            ..ResourceLimits::default()
        };
        assert_eq!(within(&limits, || charge(Limit::Glyphs, 10)), Ok(()));
        let error = within(&limits, || charge(Limit::Glyphs, 11)).unwrap_err();
        assert!(error.to_string().ends_with("(memory)"), "{error}");
        assert_eq!(within(&limits, || Ok(left(Limit::Glyphs))), Ok(10));
    }

    #[test]
    fn an_inner_call_goes_on_with_the_outer_limits() {
        let result = within(&limits(), || {
            within(&ResourceLimits::default(), || charge(Limit::Glyphs, 11))
        });
        assert!(result.is_err());
    }

    #[test]
    fn json_may_name_some_limits_and_no_others() {
        let some: ResourceLimits = serde_json::from_str(r#"{"formDraws": 7}"#).unwrap();
        assert_eq!(some.form_draws, 7);
        assert_eq!(some.glyphs, ResourceLimits::default().glyphs);
        assert!(serde_json::from_str::<ResourceLimits>(r#"{"formDraw": 7}"#).is_err());
        let mut set = ResourceLimits::default();
        assert!(set.set("formDraws", 7) && !set.set("formDraw", 7));
        assert_eq!(set, some);
    }
}
