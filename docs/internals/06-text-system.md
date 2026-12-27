# Text System and Text Extraction

This document describes how this engine loads fonts, tracks text state, computes glyph geometry, and assembles the final `Glyph` and `TextItem` output. Read `05-graphics-state.md` first; this document assumes familiarity with the matrix model and coordinate spaces described there.

---

## 1. Font loading

A font is loaded when `Tf` or `gs` selects it. `ResourceScopes` (`font/scope.rs`) holds the resource dictionaries of the page and of the Forms being drawn, and finds the font a name means at that point. Each font dictionary is loaded once per page, whatever names and references lead to it.

The text state then holds the font itself (`SelectedFont`), not its name, because `/F1` of a Form and `/F1` of the page can be different fonts. A font that cannot be loaded is held as its error. The error is raised when text is shown with the font, so an unsupported font that shows nothing does not refuse the page. Browsers write Type3 fonts into the resources of pages that hardly use them, so refusing on load would refuse pages the engine can redact.

### Simple fonts (Type1, MMType1, TrueType)

Simple fonts use a single byte per glyph code. `simple_widths` works out the advance of all 256 codes when the font loads and stores them as `Option<f64>`. `None` means the advance is not known, and showing such a code is an `Unsupported` error that names the font. No advance is ever guessed: a wrong one moves every later glyph of the line, and a box drawn on a word then removes its neighbours and leaves the word.

| The font dictionary has | Advance of a code |
|---|---|
| `/Widths`, code inside `/FirstChar`..`/LastChar` | that element; unknown if it is null or not a number |
| `/Widths`, code outside | the descriptor's `/MissingWidth`, 0 without one (PDF 32000-1 § 9.8.1), also for a standard font |
| `/Widths` that runs past `/LastChar`, code in the excess | `/MissingWidth` if the element says the same, else unknown: Ghostscript and poppler go by `/LastChar`, pdf.js by the array |
| no `/Widths` array, a standard 14 font, no embedded program | the AFM width of the glyph the encoding names (§ 9.6.2.2) |
| no `/Widths` array, anything else | unknown |

The AFM widths are in `crates/pdf_text/src/font/std14.rs`, which records where they come from. The glyph is found through `/Differences` by name, else through the base encoding; without `/Encoding` a Latin standard font uses `StandardEncoding`. The aliases (`Arial`, `TimesNewRoman`, `CourierNew` and their style and `PS`/`MT` spellings) are listed name by name: only names that Ghostscript, poppler and pdf.js were all seen to lay out like the standard font, under every form of `/Encoding`, are there, so `Times`, `ArialNarrow` or `Symbol,Bold` is an unknown font. The unused codes of `WinAnsiEncoding` above 32 are bullets (Annex D.2).

In a standard font without `/Widths` the renderers do not always agree. The engine then takes the width that pdf.js shares with Ghostscript or poppler, and calls the width unknown where pdf.js stands alone:

| Case | Ghostscript | poppler | pdf.js | Engine |
|---|---|---|---|---|
| code without a glyph (tab, CR, LF, a code the encoding leaves out), Helvetica and Times | 278 or 250 | 0 | 0 | 0 |
| the same in Courier | 600 | 0 | 600 | 600 |
| the same in Symbol and ZapfDingbats | 250 or 278 | 0 | 0 | 0 |
| `/Differences` name that the font does not have, on a code that has a glyph without it | `.notdef` | 0 | that glyph | unknown (Courier: 600) |
| Symbol, `/Encoding` is the name of a Latin encoding | built-in code | by Latin name, mostly 0 | built-in code | built-in code; unknown above 126 where Symbol has no glyph |
| Symbol, a Latin `/BaseEncoding` in a dictionary | by Latin name | by Latin name | built-in code | unknown, except the space and `/Differences` names |
| ZapfDingbats, a `/BaseEncoding` in a dictionary | `.notdef` | built-in code | built-in code | built-in code; unknown for 0x80 to 0x8D |

The first row and the Symbol row are not corner cases: PyMuPDF and fpdf2 write a tab into a string as it is, and PyMuPDF puts `/WinAnsiEncoding` on Symbol. MuPDF advances the tab like Ghostscript and reads Symbol like Ghostscript and pdf.js. A box drawn on a picture from the renderer that disagrees is off by the difference.

Byte-to-Unicode decoding checks four sources, in order:

1. **`ToUnicode` CMap.** Many real-world simple fonts ship a `ToUnicode` stream even though the spec only mandates one for composite fonts. When present, the same CMap parser used for composite fonts produces a `BTreeMap<u16, String>` keyed by the byte value.
2. **`/Differences` overrides.** When `/Encoding` is a dictionary with a `/Differences` array, the array is walked to produce a `BTreeMap<u8, String>` of byte → PDF glyph name overrides. Matching bytes are looked up through a compact Adobe Glyph List subset: every glyph of Symbol and every Latin glyph of the other standard fonts, the common Latin ligatures, and, in a font named ZapfDingbats, `a1` to `a206`. A name outside it is read by the rules of the glyph list: `uni0414` and `u1F600` spell the code point, `f_f_i` is its parts, `a.sc` is `a`. `Eacutesmall` and `sevenoldstyle` read as the plain character, because that is what a reader types. A name that still says nothing decodes to `U+FFFD`.
3. **The font program's built-in encoding.** PDF 32000-1 § 9.6.6.2 says a simple font whose dictionary names no base encoding — no `/Encoding` name, and no `/BaseEncoding` inside an `/Encoding` dictionary — uses the encoding built into the font program itself. For a bare CFF embedded as `/FontDescriptor /FontFile3` with `/Subtype /Type1C`, `crates/pdf_text/src/cff_encoding.rs` reads that program's header, top-level INDEXes, Top DICT, charset and `Encoding` table to answer code → GID → SID → glyph name, resolving SIDs through the 391 predefined standard strings plus the font's own String INDEX. Names then go through the same AGL subset as `/Differences`, with one deliberate asymmetry: a name the subset does not know falls *through* to the base encoding rather than short-circuiting to `U+FFFD`, because this map is best-effort recovery rather than an author-declared override. A predefined CFF Standard Encoding simply sets the base encoding to `StandardEncoding`. Nothing else in the program is parsed, and a CID-keyed CFF, the predefined Expert encoding, a non-Type1C program, or any malformed buffer leaves decoding exactly as it was.
4. **Named base encoding.** The remaining bytes decode through the named base encoding. `WinAnsiEncoding` — by far the most common real-world case — covers the full Windows-1252 repertoire, including the Euro sign (`0x80`), smart quotes (`0x91..=0x94`), the bullet (`0x95`), en/em dashes (`0x96`, `0x97`), and ISO-8859-1 accented letters (`0xA0..=0xFF`). `MacRomanEncoding` covers the full Mac Roman repertoire (e.g. `0xD2`/`0xD3` = `U+201C`/`U+201D`, `0xD0`/`0xD1` = en/em dash, `0xCA` = non-breaking space, `0xF0` = the Apple logo mapped to `U+F8FF`). `StandardEncoding` covers Adobe's original PostScript encoding, including its historical treatment of `0x27` as `quoteright` (U+2019) and `0x60` as `quoteleft` (U+2018). `MacExpertEncoding` reads small capitals as capitals and old-style, superior and inferior figures as figures.

Three rules stand beside the named encodings:

- **A symbolic font has its own encoding.** Symbol and ZapfDingbats, told by `/BaseFont` (also with a subset tag, a style, or as `SymbolMT`, `StandardSymL`, `D050000L`), read through their built-in encoding when none is named, so the code of `a` is `α`. The standard ones, whose program is not in the file, do so under a Latin `/Encoding` too, which is how Ghostscript, pdf.js and MuPDF draw them; poppler goes by the Latin names there.
- **A Latin standard font without `/Encoding` has `StandardEncoding`** (Annex D.1), so `0x27` is `’`, as its width always was. Search folds the quotes, so `Don't` still finds it.
- **A tab, a line feed or a carriage return is a space** in the named encodings, which give it no glyph. Any other code without a glyph is `U+FFFD`.

The table of Symbol is a string of characters parallel to the glyph names that the widths needed already, and the one of ZapfDingbats is arithmetic, because Unicode laid its Dingbats block out by the font.

This covers the large majority of Latin-script PDFs generated by standard tools, including Italian bank statements that rely on `°`, `€`, `’`, and accented letters, as well as PDFs that use `/Encoding` dictionaries with `/Differences` arrays to subset a built-in font.

### Composite fonts (Type0)

Composite fonts select a CID per character code, mostly of two bytes. `/Encoding` is required; a font without one is refused. The supported encodings are:

- `Identity-H` — every two bytes form a big-endian CID. Unicode comes from the optional `ToUnicode` CMap on the Type 0 font dict; CIDs without a mapping fall back to ASCII (CID ≤ 0x7F) or `U+FFFD`.
- An embedded CMap stream (§ 9.7.5.3). `CodeMap` holds its codespace ranges, `cidrange` and `cidchar` entries, reads codes of one to four bytes and looks widths up by CID. `usecmap` may name `Identity-H` only. `WMode 1`, any other base CMap, and a shown code that the CMap does not map are refused; for the last, Ghostscript and poppler advance by CID 0 and pdf.js by the default width. Unicode comes from `ToUnicode`, else `U+FFFD`, unless the CID equals the code.
- `UniGB-UCS2-H`, `UniKS-UCS2-H` — Adobe predefined CMaps where each two-byte code is itself a UCS-2 BE Unicode scalar. Decoding bypasses the CID step entirely: the bytes are interpreted directly as a BMP code point (surrogate halves yield `U+FFFD`).
- `UniJIS-UTF16-H`, `UniCNS-UTF16-H` — same idea, but the byte stream is UTF-16 BE, so a high-surrogate code unit consumes the next two bytes as the low half and composes a single SMP scalar (4 bytes per glyph). Orphaned low surrogates yield `U+FFFD`; truncated high surrogates return a `Corrupt` error.

For all four predefined CMaps a `ToUnicode` map, when present, takes precedence for BMP code units (PDF spec §9.10.2). It is not consulted for surrogate-pair glyphs because the in-tree `ToUnicode` parser only accepts 1- or 2-byte keys; ToUnicode entries with 4-byte source codes (e.g. `<D840DC00>`) are silently skipped during parsing, and the SMP scalar is composed directly from the raw UTF-16 bytes instead. Skipping (rather than failing) keeps the BMP entries usable inside the same map.

`read_cmap` in `font/cmap.rs` tokenizes both kinds of CMap. Line ends mean nothing to it, so entries may share a line or an array may span several. A `bfrange` destination is UTF-16BE text whose last unit counts up. The ranges of one CMap may write 1,048,576 UTF-16 units together; a map that asks for more is refused, because a range repeats its text for up to 65,536 codes and a small file could otherwise fill the memory. `/ToUnicode` given as the name `Identity-H` says no more than leaving it out; any other value that is not a stream is refused.

The `ToUnicode` CMap is parsed to build a `BTreeMap<u16, String>` used at decode time. Glyph widths come from the descendant `/DW` and `/W` entries; under `Identity-H` and an embedded CMap the `/W` table is keyed by the CID and is consulted as usual. Under the predefined CMaps no real CID is computed, so every glyph reports `default_width` (the descendant font's `/DW`, typically 1000 = full-em). To avoid silently mis-positioning glyphs when the descendant `/W` would override a CID's width away from `default_width`, the loader rejects predefined-CMap fonts whose `/W` array contains any non-uniform entry (per AGENTS.md: unsupported features must fail explicitly). Empty or all-`DW`-equal `/W` arrays are accepted because they cannot change geometry.

Vertical-mode CMaps (`-V` variants) and registry-keyed CMaps such as `90ms-RKSJ-H` are rejected with an explicit `Unsupported` error rather than silently degrading.

### ExtGState fonts

An ExtGState entry can carry a `/Font` array with a font and a size, and `gs` then selects both. An entry without `/Font` leaves the current font alone. An entry whose font is missing, unsupported or malformed selects an unusable font: text shown with it is refused. Ghostscript and poppler keep the previous font in some of these cases and pdf.js uses a substitute, so there is no position the engine could rely on.

### Form XObjects

When the interpreter hits a `Do` operator naming an XObject with `/Subtype /Form`, it runs the Form's content stream with a copy of the graphics state, the Form's `/Matrix` in front of the CTM, and a save stack of its own. Nothing the Form changes reaches the caller, and an unbalanced `q` or `Q` on either side stays there (ISO 32000-1 §8.10.1). Text the Form shows without a `Tf` uses the font the caller selected.

Names are looked up in the Form's `/Resources` first and then in its callers'. A Form's own entry hides the caller's, even when it lacks the part that is asked for. The fallback is not legal (§7.8.3), but Ghostscript and poppler draw what it finds; pdf.js does not. A Form without `/Resources` uses the caller's.

Each glyph records the Form that shows it (`source_form`) and the placement: `invocation` lists the operation index of every `Do` on the way, outermost first.

Cycles — a Form `Do`-ing itself, or two Forms referencing each other — are broken by a `BTreeSet<ObjectRef>` of Forms currently being rendered. Forms nested more than `MAX_FORM_XOBJECT_DEPTH = 16` deep are refused with an `Unsupported` error, because text that was skipped could be neither found nor removed.

Image XObjects and XObjects with an unknown subtype are skipped silently at this layer — they carry no text.

### Indirect references on the extraction path

Every entry the extraction walk reads may be spelled as a direct object or as an indirect reference, and the choice between them is a writer's habit that says nothing about the page. So the walk resolves each one through the file before reading it: the `Resources.XObject` map and a Form stream dictionary's `/Subtype` and `/Matrix`; a font dictionary's `/Subtype`, `/BaseFont`, `/FirstChar`, `/LastChar`, `/Widths`, `/FontDescriptor` with its `/MissingWidth`, `/Ascent`, `/Descent` and `/FontBBox`, and `/Encoding` (a name and a dictionary are both legal there, behind a reference or not), an encoding dictionary's `/BaseEncoding` and `/Differences`, an ExtGState `/Font` array and the size inside it, a Type 0 font's `/DescendantFonts` and the descendant's `/Subtype`, `/DW`, and `/W`, and a `/FontFile3` program's `/Subtype`.

Resolution reaches inside three arrays as well. A `/Widths` element behind a reference is legal, and one that is not resolved would refuse a page every viewer shows. `/Differences` is worse: the array is positional, so an unreadable element that left the running code untouched would hand every later name to the wrong code and extract a byte the page draws as one character as a different, perfectly searchable one. An element that is still unreadable after resolution therefore ends the run there rather than shifting it.

`/W` is the third: its CIDs, its widths, the inner arrays and their elements may all be references. It differs in what happens to an entry that cannot be read. A present `/W` that is not a width array, and any element of it that is not the number or array due in its place, is an error rather than silently uniform default widths. A CID outside 0 to 65535 names no glyph, so its width is passed over. One `/W` may set 1,048,576 widths, repeated ones included; more is `Unsupported`.

Everywhere else, a reference that does not resolve reads as an absent entry, which is the answer these readers already gave any reference. The exception is the `/XObject` map itself: a map that is present but unreadable is an error, because answering "this scope has no XObjects" would drop every Form behind it out of extraction and search silently.

This matters beyond extraction. The redaction pass resolves the same entries through the file, so an entry only extraction failed to resolve produced a Form that was found, copied, and counted as rewritten while none of its glyphs were ever attributed to it: an overlay painted over text that still shipped underneath. The reverse divergence is just as unsafe, so `pdf_redact` resolves the Form stream dictionary's `/Subtype`, `/BBox`, and `/Matrix` the same way extraction does; those three decide which Forms the apply pass treats as intersecting a target.

Redaction of pages that invoke a Form XObject is supported for text and vector content. Rewriting a Form's content stream in place would change it everywhere else it is drawn, so the redaction pipeline follows the same `Do` paths as extraction (`Glyph::invocation`) and gives each placement that meets a target a copy of its own. Nested Forms recurse the same way, to the depth at which extraction stops too (`MAX_FORM_REDACTION_DEPTH = 16`). An intersecting Image XObject inside a Form fails explicitly until its raster stream can be removed or masked. See `09-redaction-pipeline.md §6`.

`form_matrix` and `form_resources` in `form.rs` read a Form's `/Matrix` and `/Resources` for both sides. An XObject whose object is not in the file is null (ISO 32000-1 7.3.10): it draws nothing, and neither extraction nor redaction refuses the page for it.

---

## 2. Text state tracking (`RuntimeTextState`)

The `RuntimeTextState` struct holds all text-related parameters that affect glyph rendering:

| Field | Type | Description |
|---|---|---|
| `text_matrix` | `Matrix` | Current text position and orientation |
| `line_matrix` | `Matrix` | Start of current line (used by `Td`/`TD`/`T*`) |
| `font_size` | `f64` | Current font size in user space units |
| `character_spacing` | `f64` | Extra spacing added after each glyph |
| `word_spacing` | `f64` | Extra spacing added after space characters (0x20) |
| `text_rise` | `f64` | Baseline shift for superscripts/subscripts |
| `horizontal_scaling` | `f64` | Horizontal stretch factor, percent (default 100) |
| `leading` | `f64` | Line spacing used by `T*` and `TD` |
| `font` | `Option<SelectedFont>` | Current font, or the error that loading it gave |
| `text_render_mode` | `i64` | Rendering mode (3 = invisible) |

### Operator effects on text state

**`BT` (Begin Text):** Resets `text_matrix` and `line_matrix` to the identity matrix. **Does not reset font, size, spacing, or any other field.** This is the behavior specified in ISO 32000. Many implementations incorrectly reset the full text state on `BT`; this engine does not, because fonts set via `gs` before `BT` must survive into the text block.

**`Tf /FontName size`:** Sets `font` to the font `FontName` means in the current scope and `font_size` to `size`.

**`Tm a b c d e f`:** Sets both `text_matrix` and `line_matrix` to the given matrix. This is an absolute assignment, not a relative advance. Both matrices become equal.

**`Td tx ty`:** Advances the line matrix by the translation `(tx, ty)`, then sets `text_matrix = line_matrix`. Relative to the current line origin.

**`TD tx ty`:** Same as `Td` but also sets `leading = -ty`.

**`T*`:** Equivalent to `Td 0 -leading`.

**`Tc value`:** Sets `character_spacing`.

**`Tw value`:** Sets `word_spacing`.

**`Tz percent`:** Sets `horizontal_scaling`.

**`TL value`:** Sets `leading`.

**`Ts value`:** Sets `text_rise`.

**`Tr mode`:** Sets `text_render_mode`.

**`gs name`:** Looks up the ExtGState entry. If it contains a font reference, sets `font` and `font_size` accordingly.

---

## 3. Glyph geometry computation

For each decoded glyph, the engine computes a quad in normalized page space. The steps are:

**1. Compute glyph advance.**

For simple fonts:
```
advance = ((width_units / 1000.0) * font_size + char_spacing + word_spacing_if_space)
          * (horizontal_scaling / 100.0)
```

`width_units` is the advance of the code (in 1/1000 of a text unit), worked out as section 1 describes. For composite fonts, widths come from the `DW`/`W` entries in the CIDFont dictionary.

`word_spacing` is added only for the single-byte character code 32, per PDF 32000-1 §9.3.3. The rule keys on the *code*, not on the decoded character: a simple font whose `/Differences` array remaps code 32 to some other glyph still receives word spacing, and a composite glyph does only when an embedded CMap reads the one byte 32 as a code, because the predefined CMaps (`Identity-H`, `*-UCS2-H`, `*-UTF16-H`) are all two-byte. Each `DecodedGlyph` carries this as an `applies_word_spacing` flag set at decode time, so the advance expression never has to inspect the decoded text.

**2. Build the boxes.** `place_glyph` keeps three things apart that look like one rectangle.

| Field | Question it answers | Extent along the writing direction |
|---|---|---|
| `quad` | Where is the letter, for search, line clustering and callers? | the font's advance width, without `Tc` and `Tw` |
| `selection` | Does a target remove it? | the same, or 0.5 em to each side of the origin when the advance width is under 0.1 em |
| `trailing_gap` | Where is the pen afterwards? | from the end of `quad` to the next pen position: `Tc`, `Tw`, and the whole advance of a glyph without a usable width. Zero when a negative `Tc` leaves the pen inside `quad`, because a word break is measured from the ink |

`quad` covers the band from 12% below to 68% above the baseline. The band keeps the boxes of adjacent rows apart without needing the font's metrics.

`selection` is as high as the ink can be. `ink_band` tells the height by the character: the tail of a `g` reaches 24% below the baseline, a capital 76% above it, an accented capital 100%, an underscore 35% below. The figures come from the outlines of 98 Latin text fonts; what still sticks out of them does so by less than 10%, apart from the swashes of script fonts. One band for the whole font would have to hold all of these, and a target would then remove letters from the rows above and below. Two cases get more:

- A character outside the Latin repertoire, or a code without a character, gets 30% below to 100% above, widened to the font's `/Descent` and `/Ascent` when they are known.
- Every glyph of a font of large delimiters and integrals gets the font's whole extent, because the character says nothing there: the integrals of the TeX font CMEX10 hang 2.2 em below the baseline, and its sum has the code of a "P". `FontExtent::tall_ink` knows such a font by its line metrics: a `/Descent` or `/Ascent` beyond -0.5 or 1.2 em, or an `/Ascent` under 0.4 em (pdfTeX writes 0.04). Without these entries a `/FontBBox` beyond -1.0 or 1.5 em decides.

`/FontBBox` alone is not enough. It is the union over all glyphs, and one odd glyph sets it: text fonts with many symbols or scripts, CJK fonts among them, state 2 em and more. When their line metrics are those of a text font, only sums, integrals, radicals and pieces of brackets, told by their character, reach over the whole box.

The signs of the font size and of `Tz` are kept. A negative size turns the glyph around, so its box lies on the other side of the origin, and the first edge of `quad` still runs in the writing direction.

An advance width of zero or less says nothing about the ink. Accents have one, and so do fonts that leave all movement to `TJ`. Such a glyph gets a hairline `quad` that ends at its origin, which has a direction and can be hit by a target made from it, and a wide `selection`. A selection box also has a minimum extent of 0.1 pt in page space, so text of size 0 can be removed: it draws nothing, but other readers still extract it.

A code whose `/ToUnicode` entry is empty gets one glyph with `has_text: false`. Display and search leave it out. Redaction removes it, because it still draws. The second glyph for text after a `Q` inside `BT … ET` is of the same kind (see `05-graphics-state.md §5`).

**3. Transform to page space.**

The corners go through `text_matrix × ctm × page_transform`. They are not normalized, so rotation, skew and mirroring survive.

**4. Advance the text matrix.**

```rust
text_state.text_matrix = text_state.text_matrix.multiply(Matrix::translate(advance, 0.0));
```

The text matrix accumulates horizontal advances. For `TJ` arrays with numeric kern adjustments, the advance is reduced by `(kern / 1000.0) * font_size` before the translation.

---

## 4. Invisible text (Tr=3)

Text render mode 3 (`Tr 3`) causes glyphs to be drawn with no fill and no stroke — they are invisible on the page. This mode is used extensively in OCR-scanned PDFs, where the original scanned image provides the visual appearance and the invisible text layer provides search and copy/paste capability.

Invisible glyphs are assigned `visible: false` in the `Glyph` struct. They are:

- **Included** in the full glyph array returned by the extraction pass, and in the `GlyphInfo` projection of it that `PdfDocument::page_glyphs` returns, where the same flag is exposed to callers.
- **Excluded** from the visual-order pass, so they contribute no character to `text` and no `display_to_glyph` entry.
- **Excluded** from visual display in the demo UI.
- **Excluded** from search results shown to the user.
- **Included** in redaction processing, because redacting a region of a scanned PDF requires neutralizing the invisible text layer as well as covering the image.

Failing to redact invisible text would leave searchable, selectable text under a black rectangle — a security violation under this engine's threat model.

---

## 5. Page assembly: visual order and text items

The interpreter emits two flat sequences per page: the glyphs, in the order the content stream drew them, and one pending item per text-showing operation. `ExtractedPageText::assemble` turns those into the page's final form, computing the visual-order artefacts exactly once so extraction and search cannot drift apart.

### Visual ordering (`build_visual_display`)

Content-stream order is not reading order. A two-column layout may interleave the columns; a layout engine that positions every word itself emits no space glyphs at all. Extraction therefore reconstructs reading order from geometry:

1. **Cluster glyphs into lines.** Only visible glyphs participate. Each glyph derives its own writing direction from the first edge of its quad, which is the advance in page space, so the clustering works at any rotation. A glyph joins an existing cluster when it is written along the same axis (unit-vector dot product above 0.999, roughly 2.6 degrees), its perpendicular coordinate sits within `height_ref × 0.10` of the cluster's fixed first-glyph anchor, and, when it is measurably off that anchor, its along-baseline start has not fallen more than a 1pt kerning slack behind the most recently placed glyph's. The slack is there because aggressive `TJ` kerning makes successive glyph boxes overlap, so a strict comparison would split compressed text blocks. That last restart guard is what separates two rows closer together than the tolerance; it is skipped for glyphs whose perpendicular coordinates agree to within `SAME_ROW_PERP_EPSILON = 1e-6`, because on an off-axis line the projections mix x and y and the feeder order is then decided by floating-point residue rather than by position.
2. **Sort within each line** by along-baseline start, measured in the line's own direction.
3. **Order the lines against each other in one common frame.** A line's own perpendicular coordinate means nothing outside its own writing direction: for upright text it is a y, for a quarter-turn run it is a signed x. The frame is `dominant_line_direction`, the direction carrying the most glyphs *in total* across the page, bucketed with the same 0.999 tolerance. Choosing by total weight rather than by the longest single line keeps a rotated watermark or a vertical margin stamp, routinely longer than any one body line, from ranking the whole page on its axis. A page with no glyphs, or one written entirely upright, yields the page's own axes, so cross-line ordering reduces to "topmost first" exactly as it did before rotation was handled.
4. **Insert synthetic separators.** A newline goes between consecutive lines. Within a line, a gap between the previous glyph's along-baseline end and the next glyph's start inserts a space when it exceeds `min(previous_height, glyph_height).max(1.0) × WORD_GAP_HEIGHT_RATIO`. `Tc` and `Tw` are not part of the gap, unless a pair of glyphs has a `Tc` that the pairs around it do not have. A run of glyphs that stand alone at a regular distance, kerned pairs aside, is letter spacing and gets no space inside its words. `07-search-geometry.md §2` has the rules.
5. **Put accents on their letters.** An accent drawn as a glyph of its own over a letter comes out as the combining mark after that letter, so `´` + `e` reads `e` + U+0301. `07-search-geometry.md §2` has the rules of both.

`WORD_GAP_HEIGHT_RATIO` is `0.12`. It is derived from glyph height, not from the font's space advance, and it was measured against poppler on a real-document corpus: the usable plateau runs from 0.08 to 0.18, and words begin joining above 0.20.

The pass returns `display_chars` (the visually ordered characters, including the synthetic spaces and newlines), `display_to_glyph` (one entry per display character, holding the originating glyph index, or `None` for a synthetic character) and `maybe_space` (whether a gap can be letter spacing or a space). All are stored on `ExtractedPageText`; `text` is `display_chars` collected into a `String`. The raw content-stream string is kept alongside it as `content_order_text` and is reachable through `extract_text_with_options` with `TextOrder::ContentStream`, for debugging producer quirks.

### Text items

A `TextItem` represents the output of a single text-showing operation (`Tj`, one element of a `TJ` array, `'`, or `"`). It contains:

- **`text`**: the coalesced Unicode string for the entire operation.
- **`bbox`** and **`quad`**: the geometry enclosing all glyphs in the operation, in normalized page space.
- **`byte_start` / `byte_end`**: byte offsets into the visual-order page text.

The offsets are resolved during assembly, not by the interpreter, because where a run's glyphs land visually is not knowable until every glyph on the page has been placed. Assembly inverts `display_to_glyph` into a glyph-to-display scatter, builds a prefix array of display byte offsets, and maps each item's half-open glyph range to the span between the first and last display position its glyphs occupy. Both arrays turn a lookup into an index, so resolving an item costs one pass over that item's own glyphs and two array reads, rather than a walk from the start of the page string.

Visual ordering can move a run's glyphs apart, so the resulting range is the *smallest span containing* all of the item's characters, not necessarily a run of exactly those characters. In the common case, where the run's glyphs stayed adjacent, the slice equals `TextItem::text`; where a word break or another item's glyphs landed inside, it widens. Ranges are therefore allowed to overlap, and sorting items by `byte_start` recovers approximate, not exact, reading order.

Items themselves are never reordered. They are emitted one per show operator as the interpreter walks the content stream, and assembly only fills in their byte ranges, so `PageText::items` stays in draw order while `PageText::text` is in reading order. Callers that want reading order should read `text`, or sort the items by `byte_start`.

### What search builds on top

`display_chars` and `display_to_glyph` are where the text system hands off to search. Search never rebuilds them; it folds them into normalized indexes and keeps a byte-indexed map back from each. Three properties of that fold matter from this side, and `07-search-geometry.md §3` is the full account:

- **A search tries every reading the page leaves open** and reports the union: a doubtful gap as a space and as none, a line-end hyphen as text and as a break mark, the page's own characters and their plain spelling (ligatures as letters, accents composed, quotes and dashes folded). The indexes of a literal search are lowercased. Those of a regex are not, because a pattern spells its own case and `[A-Z]` on a folded haystack would match nothing, silently. Offsets are never carried between indexes.
- **A join mask runs before emission.** It marks the display characters that are line-break artefacts rather than text: a soft hyphen always, a word-internal hyphen plus its break when both sides are alphabetic, and the dash alone when a spaced dash sits at a line end. `Over-` / `flow` is therefore indexed as `overflow` while `Cantabile -` / `Andante` is indexed as two words. A second mask keeps such a dash. The masks live entirely in the search index. Extraction is untouched, so `PageText::text` still prints every mark the page draws.
- **`SearchOptions { word_boundary }` filters both searches** through one predicate over `char::is_alphanumeric`, reading the matched text's own edges against the normalized haystack.

---

## 6. Content stream interpretation loop

The main function `interpret_page_text` iterates over content stream operations in document order. The key operator handlers are:

| Operator | Action |
|---|---|
| `q` | Push `(ctm, text_state.clone())` onto the stack |
| `Q` | Pop and restore both `ctm` and `text_state` |
| `cm` | Pre-multiply CTM: `ctm = matrix.multiply(ctm)` |
| `BT` | Reset `text_matrix` and `line_matrix` to identity only |
| `ET` | No-op (state is not reset; `BT` handles the reset) |
| `Tf` | Set `font` and `font_size` |
| `Tm` | Set `text_matrix = matrix` and `line_matrix = matrix` |
| `Td` | Advance line matrix, set `text_matrix = line_matrix` |
| `TD` | Same as `Td`, also set `leading = -ty` |
| `T*` | Equivalent to `Td 0 -leading` |
| `Tc` | Set `character_spacing` |
| `Tw` | Set `word_spacing` |
| `Tz` | Set `horizontal_scaling` |
| `TL` | Set `leading` |
| `Ts` | Set `text_rise` |
| `Tr` | Set `text_render_mode` |
| `Tj` | Decode and show a literal string |
| `TJ` | Decode and show an array of strings and kern adjustments |
| `'` | Advance one line (`T*`), then show string |
| `"` | Set `word_spacing` and `character_spacing`, advance one line, then show string |
| `gs` | Look up ExtGState; if it has a `Font` entry, update font state |

All other operators are ignored. Unknown operators do not produce errors; content streams routinely contain drawing operators (`m`, `l`, `S`, `f`, `Do`, etc.) that are irrelevant to text extraction.

---

## 7. Why it was coded this way

**`BT` resets only matrices, not font.** The PDF specification (ISO 32000-1 §9.4.1) is explicit: `BT` establishes the text object and initializes the text matrix and line matrix. It does not reset the text state parameters (font, size, spacing, etc.), which are part of the graphics state and persist across text objects. Many implementations get this wrong. The specific bug this avoids: `gs` sets a composite font before `BT`; if `BT` resets the font, the subsequent `Tj` has no font and produces no output.

**`q`/`Q` save and restore text state.** The PDF specification (ISO 32000-1 §8.4.2) includes the text state parameters as part of the graphics state saved by `q` and restored by `Q`. Not saving them means a font or size change inside a `q`/`Q` block leaks out, or a font set before `q` is lost after `Q`. Either corruption produces wrong glyphs or missing text in extraction output.

**A fixed band for layout, a band by character for removal.** Line clustering and search need boxes that stay apart, and removal needs boxes that miss no ink. No single band does both. The figures for removal were measured on common Latin text fonts, not on the embedded font program, which is not parsed.

**The text state holds a font and not a name.** A name means something only inside one resource dictionary. Looking it up again inside a Form gives another font, other widths, and a target that misses the text.

---

## 8. What would break

| Change | Consequence |
|---|---|
| `BT` resets full text state | Fonts set via `gs` before `BT` are lost. Composite-font PDFs with pre-BT `gs` calls produce no text output. |
| `Q` does not restore text state | Font state is corrupted across `q`/`Q` blocks. Glyphs after `Q` use whatever font was active inside the block, which may be wrong or absent. |
| An unknown advance width replaced by any number | Every later glyph of the line is somewhere else than the engine believes. A box on a word removes its neighbours and leaves the word extractable under the box. |
| Wrong ascent/descent values | Glyph quads extend into adjacent text lines. Search queries match the wrong line; redaction covers text above or below the intended target. |
| Invisible text (`Tr=3`) excluded from redaction | Searchable OCR text survives under a redaction rectangle. The redacted PDF appears clean visually but the text is extractable — a security defect. |
| `byte_start`/`byte_end` computed as character offsets instead of byte offsets | Search index byte positions do not align with text item positions. Matches on non-ASCII text point to the wrong items; the wrong quads are highlighted and redacted. This was a real bug fixed in commit `fc85fcf`. |
| Item offsets resolved against the content-stream string instead of the visual one | `text.get(byte_start..byte_end)` silently returns the wrong substring, or `None`, on every page whose two orders differ. The two strings have different lengths as soon as a word break is inferred. |
| Line clustering keyed on the axis-aligned bbox instead of the glyph's own baseline direction | Rotated and angled lines shatter into one cluster per glyph, and the text becomes unsearchable without any error. A quarter-turn line also comes back reversed. |
| Cross-line ordering measured in each line's own frame | A vertical margin stamp is ranked against horizontal lines on an unrelated axis and splices itself into the middle of the reading flow. |
