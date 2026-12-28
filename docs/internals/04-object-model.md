# Object Model and Serialization

This document is a deep dive into the core data types used to represent a parsed PDF in memory, the object resolution API, stream decoding, and the deterministic serialization pass. It explains the design choices behind each decision and identifies the failure modes that would result from changing them.

---

## 1. Core types

### `ObjectRef`

```rust
pub struct ObjectRef {
    pub object_number: u32,
    pub generation: u16,
}
```

`ObjectRef` is the PDF indirect object identifier. The `object_number` uniquely identifies the logical object slot; `generation` is incremented each time that slot is freed and reallocated (in practice almost always 0 in non-incremental PDFs).

`ObjectRef` derives `Ord` and `Eq`, which makes it usable as a `BTreeMap` key. The derived ordering is lexicographic on `(object_number, generation)`, which matches the natural ordering of PDF object numbers.

### `PdfValue`

```rust
pub enum PdfValue {
    Null,
    Bool(bool),
    Integer(i64),
    Number(f64),
    Name(String),
    String(PdfString),
    Array(Vec<PdfValue>),
    Dictionary(BTreeMap<String, PdfValue>),
    Reference(u32, u16),
}
```

Eight variants covering every PDF value type. Notable design choices:

- `Integer` and `Number` are separate variants rather than a single numeric type. PDF distinguishes them syntactically (no decimal point vs. decimal point), and several dictionary entries are required to be integers (e.g., `Length`, object numbers). Keeping them separate avoids silent precision loss and makes type mismatches detectable.
- `Dictionary` uses `BTreeMap<String, PdfValue>` rather than `HashMap`. See section 5 for the full rationale.
- `Reference` carries the raw `(object_number, generation)` pair rather than resolving eagerly. Resolution is explicit and on-demand (see section 2).

### `PdfString`

```rust
pub struct PdfString(pub Vec<u8>);
```

A PDF string is a raw byte sequence — not UTF-8, not Latin-1, not any specific encoding. PDF strings can carry arbitrary binary data (e.g., font glyph indices, encrypted payloads, raw Unicode in UTF-16BE). Storing them as `Vec<u8>` is correct; any encoding interpretation is the responsibility of the consumer, not the type.

### `PdfStream`

```rust
pub struct PdfStream {
    pub dict: BTreeMap<String, PdfValue>,
    pub data: StreamData,
}
```

`data` contains the raw, still-encoded bytes as read from the file. `StreamData` reads like a `[u8]` and is made from a `Vec<u8>`; its clones share the bytes. Filters listed in the stream dictionary (e.g., `FlateDecode`) have not been applied. Decoding is done on demand via `decode_stream` (section 3).

### `PdfObject`

```rust
pub enum PdfObject {
    Value(PdfValue),
    Stream(PdfStream),
}
```

Every indirect object in the PDF file is either a plain value or a stream. This enum makes the distinction explicit at the type level, so callers that need a stream can pattern-match and get a compile error if they receive a value, and vice versa.

### `PdfFile`

```rust
pub struct PdfFile {
    pub version: String,
    pub objects: ObjectTable,
    pub trailer: BTreeMap<String, PdfValue>,
    pub max_object_number: u32,
}
```

The top-level document container. `objects` is the flat merged object table (all revisions collapsed), with at most one generation of an object number. An `ObjectTable` is a `BTreeMap` whose clones share the objects: `get_mut` copies the one object that is changed. It has no iterator over mutable objects, because that would copy all of them. `change_each` hands out each object and keeps those shared that come back equal. `trailer` is the newest trailer dictionary (note: `Prev` and `XRefStm` keys are retained in memory but stripped at serialization time by `serialize_pdf` — see `10-writer.md`). `max_object_number` tracks the highest object number allocated so far, used by `allocate_object_ref`.

---

## 2. Object resolution

### Basic lookups

```rust
fn get_object(&self, r: ObjectRef) -> PdfResult<&PdfObject>
fn get_value(&self, r: ObjectRef) -> PdfResult<&PdfValue>
fn get_dictionary(&self, r: ObjectRef) -> PdfResult<&PdfDictionary>
```

These look up an `ObjectRef` in `self.objects` and return the result (or the inner variant) without any resolution. They return `PdfError::MissingObject` if the object is absent or `PdfError::Corrupt` if the type does not match. They are the building blocks for callers that already have a concrete `ObjectRef`.

### `resolve`

```rust
fn resolve<'a>(&'a self, value: &'a PdfValue) -> PdfResult<&'a PdfValue>
```

Single-step indirect dereference. If `value` is `PdfValue::Reference(n, g)`, it looks up `ObjectRef { n, g }` in the object table and returns a reference to the stored value. If `value` is any other variant, it is returned unchanged.

`resolve` intentionally does **not** follow chains. If object A references object B which references object C, `resolve(A_ref)` returns the `Reference` to C, not the final value at C. PDF disallows reference chains (a reference must point to a direct object or a stream, never to another reference), so a single dereference is always sufficient for well-formed documents. Recursive resolution would silently tolerate malformed documents and would be vulnerable to infinite loops (section 6).

### `resolve_dict`

```rust
fn resolve_dict<'a>(&'a self, value: &'a PdfValue)
    -> PdfResult<&'a PdfDictionary>
```

Convenience wrapper: `resolve` followed by an assertion that the resolved value is a `Dictionary`. This is the most common lookup pattern in the rest of the engine — nearly every named structure in a PDF (page, font, resources, annotation) is a dictionary stored as an indirect object.

### `allocate_object_ref`

```rust
fn allocate_object_ref(&mut self) -> ObjectRef
```

Increments `max_object_number` by 1 and returns `ObjectRef { object_number: max_object_number, generation: 0 }`. This is used by the redaction and writer stages when new objects (e.g., replacement content streams) must be added to the document. Generation 0 is always used for newly allocated objects, consistent with PDF convention.

---

## 3. Stream decoding (`decode_stream`)

```rust
pub fn decode_stream(stream: &PdfStream) -> Result<Vec<u8>, PdfError>
```

Applies the filters listed in the stream dictionary to decode `stream.data` into the raw uncompressed content.

### Supported filters

`decode_stream` handles `FlateDecode` (zlib/deflate, with TIFF `/Predictor 2` and PNG predictors 10–15), `ASCII85Decode`, `ASCIIHexDecode`, `LZWDecode` (with `DecodeParms /EarlyChange` 0 or 1, default 1), and `RunLengthDecode`. These cover every text-oriented filter encountered in practice and can be chained (e.g. `[/ASCII85Decode /FlateDecode]`).

`CCITTFaxDecode` is handled too, through `hayro-ccitt`, in Group 4, Group 3 1D, and Group 3 2D modes, and it must terminate the chain because it turns coded runs into pixels rather than into bytes another filter could read. It is the one filter whose failures are reported as `Unsupported` rather than `Corrupt`, so a bad fax stream routes into the image fallback policy instead of aborting the apply. An array-valued (per-filter) `/DecodeParms` is rejected with `Unsupported` on every filter.

Any other filter, `JBIG2Decode` and `JPXDecode` in particular, causes `decode_stream` to return `Err(PdfError::Unsupported)`. Both need a decoder the wasm bundle does not carry, and the bundle has a gzip budget, so adding one is a size decision as much as an engineering one.

`DCTDecode` (JPEG) is the deliberate exception to the "one decoder entry point" rule: it is never decoded here, because the image mask path needs the decoder's own component space and drives `jpeg-decoder` over the raw stream bytes itself. Nothing else in the engine reads a JPEG, so no other caller can be surprised by `decode_stream` refusing one.

### Decompression bomb protection

What each filter of a chain makes is paid for from `ResourceLimits` (`decoded_bytes`, and `image_bytes` for the samples of an image, which `decode_samples` reads), see [§9 of the parsing model](03-parsing-model.md#9-what-a-file-may-cost). A filter reads at most one byte more than is left. If it makes that many, the stream passes the limit and the error comes before the full expansion is allocated, so a stream that expands to gigabytes takes no more than one at the limit.

The buffer grows by a quarter and predictors are undone in place, because an image can take most of the memory there is.

---

## 4. Serialization (`serialize_pdf`)

```rust
pub fn serialize_pdf(file: &PdfFile) -> Vec<u8>
```

Produces a complete, valid PDF byte sequence from a `PdfFile`. The output is a full-save rewrite — no incremental updates, no `Prev` pointer, no revision history. This is the only serialization path.

### Determinism

The serializer produces byte-for-byte identical output for identical input. This is achieved by:
- Iterating `BTreeMap` (objects and dictionaries), which yields entries in a stable sorted order.
- Using no random number generators or hash-seed-dependent data structures anywhere in the output path.
- Applying the same number formatting rules unconditionally (see below).

Deterministic output is critical for testing: a round-trip test can assert exact byte equality rather than approximate structural equivalence.

### Trailer cleanup

Before serializing the trailer, two keys are unconditionally removed:
- `Prev` — the byte offset of the previous xref section. After a full-save rewrite the previous xref no longer exists, so a reader following `Prev` would jump to an invalid offset.
- `XRefStm` — a reference to an xref stream used in hybrid-reference PDFs. After rewriting, there is no xref stream.

The `Size` entry is updated to reflect the current number of objects.

### Stream length update

Before writing each stream object, the `Length` entry in the stream dictionary is updated to the current byte length of `stream.data`. This ensures that the serialized `Length` value is always accurate and never a stale reference to the original source offset.

### Number formatting

```
if value.fract() == 0.0:
    write as integer (no decimal point)
else:
    write with up to 6 decimal places, plus one for each zero that
    follows the point (at most 15 in all), trailing zeros removed
```

Examples:
- `1.0` → `1`
- `72.5` → `72.5`
- `0.333333...` → `0.333333`
- `612.000000` → `612`
- `0.00048828125` → `0.000488281`

This matches the convention used by most PDF producers and keeps output compact.

### Name encoding

PDF names are written with a leading `/`. Any byte that is not printable ASCII (bytes 0x00–0x20 or 0x7F–0xFF) or that is syntactically significant (`#`, `/`, `(`, `)`, `<`, `>`, `[`, `]`, `{`, `}`, `%`) is encoded as `#XX` where `XX` is the uppercase hexadecimal representation of the byte value.

### String encoding

Literal strings are written with `(` and `)` delimiters. Within the string:
- `(` and `)` are escaped as `\(` and `\)`.
- `\` is escaped as `\\`.
- CR (0x0D) → `\r`, LF (0x0A) → `\n`, tab (0x09) → `\t`, backspace (0x08) → `\b`, form feed (0x0C) → `\f`.
- Other non-printable bytes are escaped as `\ddd` (octal).

Printable ASCII bytes that are not syntactically significant are written as-is.

---

## 5. Why `BTreeMap` everywhere

All maps in the object model — the object table, dictionary values, and the trailer — use `BTreeMap` rather than `HashMap`. The reasons:

**Deterministic iteration order.** `BTreeMap` iterates keys in sorted order. `HashMap` iterates in an order that depends on the hash seed, which is randomized at program startup (since Rust 1.0) to prevent hash-flooding denial-of-service attacks. The same input processed by `HashMap` will produce different output byte sequences on different runs.

**Testability.** Deterministic output means that integration tests can assert `output == expected_bytes` rather than parsing the output and comparing it structurally. Structural comparison is harder to write, harder to read, and more likely to miss regressions in fields that are present but have wrong values.

**No external seed.** In a WASM environment, seeding a `HashMap` from the OS entropy source may behave differently than in a native environment. `BTreeMap` has no seed dependency and behaves identically everywhere.

The performance cost of `BTreeMap` (O(log n) vs. O(1) average for `HashMap`) is negligible for PDF object counts, which are typically in the hundreds to low thousands.

---

## 6. The signature field tree (`signatures.rs`)

A PDF's interactive form fields live in a second tree, rooted at the catalog's `/AcroForm /Fields` rather than at `/Pages`. `crates/pdf_objects/src/signatures.rs` walks it the way `collect_pages` (see `03-parsing-model.md §5`) walks the page tree, and for a related reason: a signature is the one structure a full-file rewrite necessarily destroys, so the pipeline must be able to find every one of them before it changes a byte.

```rust
pub const MAX_FIELD_TREE_DEPTH: usize = 64;

pub fn scan_signatures(file: &PdfFile, pages: &[PageInfo])
    -> PdfResult<SignatureScan>
```

The scan is read-only. It returns a `SignatureScan`: a `Vec<SignatureEntry>` plus the document-level evidence (`acroform_ref`, `sig_flags`, `has_xfa`, `perms_doc_mdp`, `perms_ur3`, `dss_ref`) and three queries (`signed_count()`, `unsigned_field_count()`, and `is_signed()`, which is the refusal predicate).

### The walk

Recursive over `/Kids`, cycle-guarded with a `BTreeSet<ObjectRef>` and depth-capped at `MAX_FIELD_TREE_DEPTH = 64`, mirroring the page tree exactly.

**`/FT` is inheritable** (ISO 32000-1 § 12.7.3.1). A terminal signature field may carry no `/FT` of its own and take it from an ancestor through `/Parent`, so the walk carries the effective `/FT` downward instead of reading it per node. A walk that only looked at each node's own `/FT` would miss every nested signature.

**Both field/widget shapes** (§ 12.5.6.19). In the *merged* shape one dictionary is both the field and its widget annotation, and its own `ObjectRef` is its widget ref. In the *split* shape the field has `/Kids` holding widget dictionaries that point back with `/Parent`. A kid counts as a widget of its parent when it has `/Subtype /Widget` and none of `/T`, `/FT`, `/Kids`; otherwise it is a field in its own right and the walk recurses into it.

**The name** is the `/T` chain joined with `.`, so a field `Alice` under a parent `Sigs` is `Sigs.Alice`. `/T` is optional at every level, so the name is `Option<String>`.

**`page_index` and `bbox`** come from matching the entry's widget refs against `PageInfo.annotation_refs`. The first widget a page lists decides both, and its `/Rect` is pushed through that page's `normalized_transform`, so `bbox` is in **normalized page space** (the same frame as `GlyphInfo::bbox`, match quads, and redaction targets). A widget no page lists has no page box to normalize against, so it reports neither rather than mixing two coordinate systems in one field.

Both are decoration: detection is field-tree driven and geometry-independent. A widget with `/Rect [0 0 0 0]`, one detached from the page tree, or a `/DocTimeStamp` with no widget at all, is detected exactly like one that draws a visible stamp.

### The predicate

An entry is `signed` when it is a field with an effective `/FT /Sig` whose `/V` resolves to a dictionary that covers bytes, or when it is a catalog `/Perms /DocMDP` or `/UR3` dictionary that does. `/FT /Sig` with no `/V` is `SignatureKind::Unsigned` and never counts as signed.

Covering bytes is decided by reading `/ByteRange` and `/Contents` **together**, because either one alone can be a reservation and either one alone can be a contradiction:

| `/ByteRange` \ `/Contents` | present, non-zero | all-zero | absent |
|---|---|---|---|
| malformed | signed | signed | signed |
| all-zero | signed | placeholder | placeholder |
| well-formed | signed | placeholder | unverifiable / signed |
| absent | signed | placeholder | placeholder |

**Well-formed `/ByteRange`** means exactly four non-negative integers with `b > 0` and `c > b`; the natural fifth check, `c + d <= filesize`, is not implementable here because `PdfFile` keeps objects, not the bytes they came from.

The reasoning behind the three regions:

- **The whole first column is signed.** A present, non-zero `/Contents` is a real PKCS#7 blob: affirmative evidence of a signature, and PII in its own right, since it carries the signer's certificate chain. A `/ByteRange` that is missing or self-contradicting beside it is the same "claims to be signed and contradicts itself" case that makes a **malformed** `/ByteRange` (wrong arity, negative, `c <= b`) signed on its own. Refusing is what explicit failure is for.
- **A placeholder is an affirmative shape, never a fallthrough for "not signed".** It requires a `/Contents` that is absent or all-zero, so a real blob can never be labelled a reservation and slip through the gate. A signing-in-progress reservation protects nothing, so refusing on it would be a false positive.
- **Unverifiable** is the one cell that is neither: a well-formed coverage map with no blob under it. D3 asks a field's `/V` for a present `/Contents`, so it is not signed, but it is not a reservation either, so it keeps its real kind and reports `signed: false`. On the `/Perms` path, where a `/ByteRange` is the whole test, that same cell is signed.

`/SigFlags` is recorded as evidence and is never the trigger: `/SigFlags 3` with an empty `/Fields` is a real producer artifact, and a genuinely signed document may omit the key entirely.

### Leniency, and why it differs from the optional-content gate

`reject_hidden_optional_content` returns `Ok(())` when it cannot read the catalog. That is safe for layers and dangerous for signatures, because a malformed form that reads as "no signatures" silently loses the refusal. So:

| Input | Result |
|---|---|
| No `/AcroForm`, or no `/Fields` | Empty scan, no error |
| `/Fields` present but not an array after resolve | `Corrupt` |
| A `/Fields` or `/Kids` entry that is not a reference | `Corrupt` |
| A field reference that does not resolve | `MissingObject` (propagated) |
| Cycle in `/Kids`, or depth past the cap | `Corrupt` |
| `/Perms` present but not a dictionary | `Corrupt` |
| A missing or non-reference trailer `/Root` | `Corrupt` |

Any of the resolving rows becomes `MissingObject` instead when the entry is a reference to an object that is not in the file: `/AcroForm`, `/Perms /DocMDP`, `/Perms /UR3`, and a field's `/V` all go through `resolve`, which fails on a dangling reference rather than skipping it.

The evidence-only reads (`/SigFlags`, `/XFA`, `/DSS`, a widget `/Rect`) are the exception and stay lenient, because none of them can turn a signature into a non-signature.

### Kinds

`SignatureKind` serializes as camelCase (`approval`, `certification`, `docTimeStamp`, `usageRights`, `placeholder`, `unsigned`). A `/Type /DocTimeStamp` or `/SubFilter /ETSI.RFC3161` value is a `DocTimeStamp`; a value carrying a `/Reference` with `/TransformMethod /DocMDP`, or named by catalog `/Perms /DocMDP`, is a `Certification` and reports its `/TransformParams /P` in `doc_mdp_permissions`; `/UR` or `/UR3` is `UsageRights`; anything else signed is an `Approval`.

A `/Perms` signature and a field's `/V` routinely name the same object (that is the normal shape of a certification signature), so a `/Perms` entry is only added when no field entry already reports that object. A `/Perms` signature with no field anywhere (the Reader-enabling `/UR3` case) yields an entry with `field_ref: None`, which is why walking `/AcroForm /Fields` alone is not sufficient.

---

## 7. What breaks if you change this carelessly

| Change | Consequence |
|---|---|
| Replace `BTreeMap` with `HashMap` for objects or dictionaries | Non-deterministic output byte order; round-trip tests become flaky or must be rewritten as structural comparisons |
| Replace `BTreeMap` with `HashMap` for the object table | Object serialization order becomes non-deterministic; xref byte offsets in the output are still correct but testing is harder |
| Remove `Prev` from the serialized trailer | No immediate failure, but readers following the stale `Prev` offset will land in the middle of an unrelated object; some readers reject the document |
| Remove `XRefStm` from the serialized trailer | Readers may attempt to locate a compressed xref stream that does not exist in the rewritten file |
| Make `resolve` follow reference chains recursively | Infinite loop on any PDF where object A's value is `Reference(B)` and object B's value is `Reference(A)` — forbidden by spec, easily constructed by an adversary |
| Decode without a charge to `ResourceLimits` | A single compressed stream in a malicious PDF can allocate gigabytes of memory, causing OOM or process termination in the browser tab |
| Change `take(limit + 1)` to `take(limit)` | A stream of exactly `limit` bytes returns without error even if the decompressor has more data to produce; the cap becomes silent truncation rather than an error |
| Not updating `Length` before serializing streams | The serialized `Length` value may be stale (e.g., after redaction shrinks a content stream); readers that trust `Length` exactly will misparse subsequent objects |
| Eager resolution in `resolve` (follow chains) | Breaks on any compliant PDF where the spec would require a direct reference (e.g., `Length` must resolve to an integer, not to a reference to an integer); also enables infinite loop on adversarial input |
| Make `scan_signatures` read `/FT` per node instead of inheriting it | Every signature in a nested field tree becomes invisible, and a signed document reads as unsigned |
| Make a malformed `/AcroForm` return an empty scan instead of `Corrupt` | A document can hide its signatures behind one broken key and pass the refusal gate |
| Key detection on `/SigFlags`, or on a widget's `/Rect` being non-empty | False positives on the `/SigFlags 3` with empty `/Fields` producer artifact, and false negatives on invisible and widget-less signatures |
| Make `SignatureKind::Placeholder` the fallthrough for "not signed" | A signature blob with a broken or missing `/ByteRange` is labelled a reservation, passes the gate, and its certificate chain survives into the output |
| Report `bbox` in raw PDF user space | The facade hands consumers a rectangle in a different frame from every other geometry it exposes, and nothing in the type says so |
| Drop the `/Perms` half of the scan | `/UR3` and `/DocMDP` documents with no signature field at all read as unsigned |
