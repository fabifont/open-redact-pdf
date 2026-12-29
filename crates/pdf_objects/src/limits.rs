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
use std::fmt::Formatter;

use serde::de::{Error, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use crate::error::{PdfError, PdfResult};
use crate::types::{PdfDictionary, PdfValue};

/// The size of a value in memory, the unit in which values are paid for: 32
/// bytes, and 16 in wasm, where a pointer takes four.
const VALUE_SIZE: usize = size_of::<PdfValue>();

/// How long what a limit counts is there.
#[derive(Clone, Copy, PartialEq)]
enum Span {
    /// For the whole call.
    Call,
    /// For one walk over a page, which begins at zero.
    Page,
    /// Until the walk that asked for it ends. It is on top of what is held
    /// around the walk.
    Held,
}

/// One limit as the meter knows it.
struct Entry {
    /// The field, as JSON and JavaScript spell it.
    name: &'static str,
    /// What is counted.
    noun: &'static str,
    span: Span,
    /// The memory that one takes.
    bytes: usize,
}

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
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
        #[serde(rename_all = "camelCase")]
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

        const COUNT: usize = [$(Limit::$name),*].len();

        /// By [`Limit`].
        static ENTRIES: [Entry; COUNT] = [$(Entry {
            name: $wire,
            noun: $noun,
            span: Span::$span,
            bytes: $bytes,
        }),*];

        /// A number for each limit.
        type Counts = [u64; COUNT];

        impl From<Counts> for ResourceLimits {
            fn from([$($field),*]: Counts) -> Self {
                Self { $($field),* }
            }
        }

        impl From<ResourceLimits> for Counts {
            fn from(limits: ResourceLimits) -> Self {
                [$(limits.$field),*]
            }
        }
    };
}

impl ResourceLimits {
    /// Sets the field that JSON calls `name`. Says whether there is one.
    pub fn set(&mut self, name: &str, value: u64) -> bool {
        let Some(at) = ENTRIES.iter().position(|entry| entry.name == name) else {
            return false;
        };
        let mut counts = Counts::from(*self);
        counts[at] = value;
        *self = counts.into();
        true
    }

    /// The larger of the two, field by field.
    pub fn max(self, other: Self) -> Self {
        larger(self.into(), &other.into()).into()
    }
}

/// Not derived: a derived one asks a JavaScript object for the fields it knows
/// and never hears of a misspelled one.
impl<'de> Deserialize<'de> for ResourceLimits {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Fields;
        impl<'de> Visitor<'de> for Fields {
            type Value = ResourceLimits;

            fn expecting(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
                f.write_str("an object with limits")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut limits = ResourceLimits::default();
                while let Some((name, value)) = map.next_entry::<String, u64>()? {
                    if !limits.set(&name, value) {
                        return Err(A::Error::custom(format_args!("there is no limit {name}")));
                    }
                }
                Ok(limits)
            }
        }
        deserializer.deserialize_map(Fields)
    }
}

fn larger(mut one: Counts, other: &Counts) -> Counts {
    for (one, other) in one.iter_mut().zip(other) {
        *one = (*one).max(*other);
    }
    one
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
    form_draws, FormDraws, "formDraws", "Form draws on a page", Page, 0, 100_000;
    /// Entries of the tables of the fonts a page uses: widths, character maps
    /// and encodings.
    font_entries, FontEntries, "fontEntries", "entries in the font tables of a page", Page, 2 * VALUE_SIZE, 2 << 20;
    /// Steps of work in one call: three for an operator, about one for a glyph
    /// or 32 decoded bytes, and one for each comparison where two lists of the file
    /// meet. This is what bounds the time.
    steps, Steps, "steps", "steps of work", Call, 0, 60_000_000;
    /// How many `steps` an apply gets on top for each page that the plan has
    /// targets on, and for each MiB of content when hidden layers are taken
    /// out of all pages. The work on a page of an ordinary document is the same
    /// however many of them there are, and the plan is the caller's and not
    /// the file's.
    page_steps, PageSteps, "pageSteps", "steps of work for a page", Call, 0, 40_000_000;
}

/// What extraction keeps of a glyph: its record, in a list that grows, and
/// its share of the text and of the items.
pub const GLYPH_BYTES: usize = 11 * VALUE_SIZE;

/// How many decoded bytes are a step.
const DECODED_BYTES_PER_STEP: usize = 32;

struct Meter {
    limits: Counts,
    spent: Counts,
    /// The most that was spent of each, over all pages.
    most: Counts,
    exceeded: Option<Limit>,
    /// Memory taken for what stays when the walk that made it ends.
    kept: u64,
    /// The steps that saving the document may take, see [`charge_save`].
    save_steps: u64,
    /// Whether the counts of a page belong to a walk that [`page_scope`] began.
    in_page: bool,
}

thread_local! {
    static METER: RefCell<Option<Meter>> = const { RefCell::new(None) };
}

fn with_meter<T>(work: impl FnOnce(Option<&mut Meter>) -> T) -> T {
    METER.with(|meter| work(meter.borrow_mut().as_mut()))
}

/// A meter of its own for one call, and what to put back when it ends, also
/// when that is by a panic.
struct Session(Option<Meter>);

impl Session {
    #[inline(never)]
    fn begin(limits: &ResourceLimits) -> Self {
        let mut counts = Counts::from(*limits);
        // No buffer can be longer than this, half of what a browser can
        // address. Without it "no limit" would be more than a length can say.
        for limit in [
            Limit::Memory,
            Limit::FileBytes,
            Limit::DecodedBytes,
            Limit::ImageBytes,
        ] {
            let count = &mut counts[limit as usize];
            *count = (*count).min(isize::MAX as u64);
        }
        let meter = Meter {
            limits: counts,
            spent: [0; COUNT],
            most: [0; COUNT],
            exceeded: None,
            kept: 0,
            save_steps: limits.steps.saturating_add(limits.page_steps),
            in_page: false,
        };
        Self(METER.with(|current| current.borrow_mut().replace(meter)))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let before = self.0.take();
        METER.with(|meter| *meter.borrow_mut() = before);
    }
}

/// Runs `work` under `limits`. Inside another call of this function it runs
/// under the limits of that one, whose counts go on.
pub fn within<T>(limits: &ResourceLimits, work: impl FnOnce() -> PdfResult<T>) -> PdfResult<T> {
    let is_inside = with_meter(|meter| meter.is_some());
    let _session = (!is_inside).then(|| Session::begin(limits));
    let result = work();
    if is_inside {
        return result;
    }
    exceeded().map_or(result, Err)
}

/// [`within`], and how much of each limit was used. It is what to compare
/// with the limits before changing one.
pub fn measured<T>(
    limits: &ResourceLimits,
    work: impl FnOnce() -> PdfResult<T>,
) -> (PdfResult<T>, ResourceLimits) {
    let _session = Session::begin(limits);
    let result = work();
    let result = exceeded().map_or(result, Err);
    let most = with_meter(|meter| meter.map(|meter| larger(meter.most, &meter.spent)));
    (result, most.unwrap_or_default().into())
}

/// The error of the limit that was passed.
#[inline(never)]
fn exceeded() -> Option<PdfError> {
    with_meter(|meter| {
        let meter = meter?;
        let at = meter.exceeded? as usize;
        Some(PdfError::LimitExceeded {
            limit: ENTRIES[at].name,
            noun: ENTRIES[at].noun,
            allowed: meter.limits[at],
        })
    })
}

/// While this is there, the counts of a page begin at zero. When it is
/// dropped they are what they were, and so is the memory.
#[must_use]
pub struct PageScope(Option<Before>);

/// What the meter said when a walk began.
struct Before {
    spent: Counts,
    kept: u64,
    in_page: bool,
}

/// Begins one walk over a page.
#[inline(never)]
pub fn page_scope() -> PageScope {
    PageScope(with_meter(|meter| {
        meter.map(|meter| {
            let before = Before {
                spent: meter.spent,
                kept: meter.kept,
                in_page: meter.in_page,
            };
            for (spent, entry) in meter.spent.iter_mut().zip(&ENTRIES) {
                if entry.span == Span::Page {
                    *spent = 0;
                }
            }
            meter.in_page = true;
            before
        })
    }))
}

impl Drop for PageScope {
    #[inline(never)]
    fn drop(&mut self) {
        with_meter(|meter| {
            if let (Some(meter), Some(before)) = (meter, self.0.take()) {
                meter.most = larger(meter.most, &meter.spent);
                for (at, entry) in ENTRIES.iter().enumerate() {
                    if entry.span != Span::Call {
                        meter.spent[at] = before.spent[at];
                    }
                }
                meter.spent[Limit::Memory as usize] += meter.kept - before.kept;
                meter.in_page = before.in_page;
            }
        });
    }
}

/// Runs `work` as one walk over a page.
pub fn for_page<T>(work: impl FnOnce() -> T) -> T {
    let _scope = page_scope();
    work()
}

/// Runs a step over the whole document that holds something of its own, such
/// as what it found out about each stream. The memory it charged is given back
/// at its end, but for what was kept.
pub fn for_step<T>(work: impl FnOnce() -> T) -> T {
    let memory = Limit::Memory as usize;
    let before = with_meter(|meter| meter.map(|meter| (meter.spent[memory], meter.kept)));
    let result = work();
    with_meter(|meter| {
        if let (Some(meter), Some((spent, kept))) = (meter, before) {
            meter.most[memory] = meter.most[memory].max(meter.spent[memory]);
            meter.spent[memory] = spent + (meter.kept - kept);
        }
    });
    result
}

/// Runs a piece of work that is a part of a walk over a page when there is
/// one, and stands for itself otherwise: decoding or parsing one stream. A
/// step that looks at every page of a document would otherwise count them all
/// as one.
pub fn part_of_page<T>(work: impl FnOnce() -> PdfResult<T>) -> PdfResult<T> {
    within(&ResourceLimits::default(), || {
        let is_part = with_meter(|meter| meter.is_some_and(|meter| meter.in_page));
        let _scope = (!is_part).then(page_scope);
        work()
    })
}

/// Pays for what a filter made, and for the time it took.
pub fn charge_decoded(limit: Limit, length: usize) -> PdfResult<()> {
    charge(limit, length)?;
    charge(Limit::Steps, length / DECODED_BYTES_PER_STEP)
}

/// Pays for `amount` of what `limit` counts, and for the memory it takes,
/// before it is made.
#[inline(never)]
pub fn charge(limit: Limit, amount: usize) -> PdfResult<()> {
    if pay(limit, amount) {
        return Ok(());
    }
    exceeded().map_or(Ok(()), Err)
}

/// Pays for memory that stays until the call ends: an object that becomes a
/// part of the document. Says whether there is as much.
#[inline(never)]
pub fn keep(bytes: usize) -> bool {
    with_meter(|meter| {
        if let Some(meter) = meter {
            meter.kept = meter.kept.saturating_add(bytes as u64);
        }
    });
    pay(Limit::Memory, bytes)
}

/// Allows the steps of an apply that has targets on `count` pages.
pub fn allow_pages(count: usize) {
    with_meter(|meter| {
        if let Some(meter) = meter {
            let more = meter.limits[Limit::PageSteps as usize].saturating_mul(count as u64);
            let steps = &mut meter.limits[Limit::Steps as usize];
            *steps = steps.saturating_add(more);
        }
    });
}

/// Pays for the steps of saving a document. The call that saves it has those of
/// one page of an apply, however many this one has, so that an apply does not
/// end with a document that cannot be saved.
pub(crate) fn charge_save(steps: usize) -> PdfResult<()> {
    with_meter(|meter| {
        if let Some(meter) = meter {
            let limit = &mut meter.limits[Limit::Steps as usize];
            *limit = (*limit).max(meter.save_steps);
            if steps as u64 > meter.save_steps && meter.exceeded.is_none() {
                meter.exceeded = Some(Limit::Steps);
            }
        }
    });
    charge(Limit::Steps, steps)
}

/// Pays for steps where no error can be returned. The call fails all the same
/// once they are used up, so whoever hears `false` may stop with any answer.
pub fn spend(steps: usize) -> bool {
    pay(Limit::Steps, steps)
}

#[inline(never)]
fn pay(limit: Limit, amount: usize) -> bool {
    with_meter(|meter| {
        let Some(meter) = meter else { return true };
        let memory = amount.saturating_mul(ENTRIES[limit as usize].bytes);
        for (limit, amount) in [(limit, amount), (Limit::Memory, memory)] {
            let at = limit as usize;
            meter.spent[at] = meter.spent[at].saturating_add(amount as u64);
            if meter.spent[at] > meter.limits[at] && meter.exceeded.is_none() {
                meter.exceeded = Some(limit);
            }
        }
        meter.exceeded.is_none()
    })
}

/// What a filter makes. It takes no more than is left of a limit, and is
/// refused by that limit before it holds a byte beyond.
pub(crate) struct Output {
    bytes: Vec<u8>,
    limit: Limit,
    allowed: usize,
}

impl Output {
    /// Pays for nothing: that is for whoever knows how long it became.
    pub(crate) fn new(limit: Limit) -> Self {
        Self {
            bytes: Vec::new(),
            limit,
            allowed: usize::try_from(left(limit)).unwrap_or(usize::MAX),
        }
    }

    /// Makes room for `more`. It grows by a quarter and not to the double: an
    /// image can take most of the memory there is.
    fn reserve(&mut self, more: usize) -> PdfResult<()> {
        let length = self.bytes.len();
        if more > self.allowed.saturating_sub(length) {
            charge(self.limit, length.saturating_add(more))?;
        }
        if self.bytes.capacity() - length < more {
            let room = (length / 4)
                .max(1 << 10)
                .min(self.allowed.saturating_sub(length));
            self.bytes.reserve_exact(more.max(room));
        }
        Ok(())
    }

    pub(crate) fn push(&mut self, bytes: &[u8]) -> PdfResult<()> {
        self.reserve(bytes.len())?;
        self.bytes.extend_from_slice(bytes);
        Ok(())
    }

    pub(crate) fn repeat(&mut self, byte: u8, count: usize) -> PdfResult<()> {
        self.reserve(count)?;
        self.bytes.resize(self.bytes.len() + count, byte);
        Ok(())
    }

    pub(crate) fn finish(mut self) -> Vec<u8> {
        self.bytes.shrink_to_fit();
        self.bytes
    }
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

/// The same for a dictionary.
pub fn dictionary_memory(dictionary: &PdfDictionary) -> usize {
    dictionary_cost(dictionary) * VALUE_SIZE
}

/// Whether `limit` allows `amount` at all, whatever was spent of it.
pub(crate) fn allows(limit: Limit, amount: usize) -> bool {
    with_meter(|meter| meter.is_none_or(|meter| amount as u64 <= meter.limits[limit as usize]))
}

/// Fails with `limit` when it does not allow `amount`.
pub(crate) fn demand(limit: Limit, amount: usize) -> PdfResult<()> {
    if !allows(limit, amount) {
        with_meter(|meter| {
            if let Some(meter) = meter {
                meter.exceeded = meter.exceeded.or(Some(limit));
            }
        });
    }
    exceeded().map_or(Ok(()), Err)
}

/// How much more of `limit` there is.
pub fn left(limit: Limit) -> u64 {
    let of = |limit: Limit| {
        let at = limit as usize;
        with_meter(|meter| match meter {
            Some(meter) => meter.limits[at].saturating_sub(meter.spent[at]),
            None => Counts::from(ResourceLimits::default())[at],
        })
    };
    match ENTRIES[limit as usize].bytes as u64 {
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

/// [`value_cost`] of a value that was just read. The bytes of a string are
/// paid for before it is made.
pub fn read_cost(value: &PdfValue) -> usize {
    match value {
        PdfValue::String(_) => 2,
        value => value_cost(value),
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
    fn what_stays_is_held_when_the_page_ends() {
        let (result, most) = measured(&ResourceLimits::default(), || {
            for _ in 0..3 {
                for_page(|| {
                    assert!(keep(100));
                    for_page(|| assert!(keep(10)));
                    charge(Limit::Memory, 5)
                })?;
            }
            Ok(())
        });
        assert_eq!((result, most.memory), (Ok(()), 335));
    }

    #[test]
    fn a_step_gives_back_what_it_does_not_keep() {
        let (result, most) = measured(&ResourceLimits::default(), || {
            for _ in 0..3 {
                for_step(|| {
                    assert!(keep(100));
                    charge(Limit::Memory, 5)
                })?;
            }
            Ok(())
        });
        assert_eq!((result, most.memory), (Ok(()), 305));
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

    /// A limit of `u64::MAX` for bytes became the longest `usize` in wasm, and
    /// one more than that is none.
    #[test]
    fn no_limit_is_one_that_a_length_can_say() {
        let none = ResourceLimits::from([u64::MAX; COUNT]);
        let result = within(&none, || {
            allow_pages(usize::MAX);
            assert_eq!(left(Limit::Steps), u64::MAX);
            Ok([Limit::Memory, Limit::DecodedBytes, Limit::ImageBytes].map(left))
        });
        assert_eq!(result, Ok([isize::MAX as u64; 3]));
    }

    #[test]
    fn each_page_of_a_plan_brings_steps() {
        let limits = ResourceLimits {
            page_steps: 10,
            ..limits()
        };
        let run = |steps| {
            within(&limits, || {
                allow_pages(3);
                charge(Limit::Steps, steps)
            })
        };
        assert_eq!(run(130), Ok(()));
        let error = run(131).unwrap_err().to_string();
        assert_eq!(
            error,
            "resource limit exceeded: more than 130 steps of work (steps)"
        );
        assert!(within(&limits, || charge(Limit::Steps, 101)).is_err());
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
