/** Two-dimensional point in normalized page-space PDF units. */
export type Point = { x: number; y: number };

/** Rectangle redaction target. */
export type RectTarget = {
  kind: "rect";
  pageIndex: number;
  x: number;
  y: number;
  width: number;
  height: number;
  /**
   * Optional per-target overlay label, stamped inside this target's concrete quad in
   * `"redact"` mode. Falls back to the plan-level `overlayText` when absent.
   * Rejected with `UnsupportedOption` under `"strip"` and `"erase"`, which
   * paint no overlay, so a label there would be dropped without a trace.
   */
  label?: string;
};

/** Single quad redaction target. */
export type QuadTarget = {
  kind: "quad";
  pageIndex: number;
  points: [Point, Point, Point, Point];
  /**
   * Optional per-target overlay label, stamped inside this target's quad in
   * `"redact"` mode. The quad must be a non-degenerate parallelogram. Falls
   * back to the plan-level `overlayText` when absent.
   * Rejected with `UnsupportedOption` under `"strip"` and `"erase"`, which
   * paint no overlay, so a label there would be dropped without a trace.
   */
  label?: string;
};

/** Multi-quad redaction target for visual text selections or grouped matches. */
export type QuadGroupTarget = {
  kind: "quadGroup";
  pageIndex: number;
  quads: Array<[Point, Point, Point, Point]>;
  /**
   * Optional per-target overlay label, stamped inside the largest
   * non-degenerate parallelogram quad in this group in `"redact"` mode.
   * Falls back to the plan-level `overlayText` when absent.
   * Rejected with `UnsupportedOption` under `"strip"` and `"erase"`, which
   * paint no overlay, so a label there would be dropped without a trace.
   */
  label?: string;
};

/** Canonical redaction target union accepted by the engine. */
export type RedactionTarget = RectTarget | QuadTarget | QuadGroupTarget;

/**
 * Controls the visual output of text redaction.
 *
 * - `"strip"` — physically remove bytes; surviving text shifts, no overlay.
 * - `"redact"` — replace bytes with blank space, draw colored overlay. **(default)**
 * - `"erase"` — replace bytes with blank space, no overlay.
 */
export type RedactionMode = "strip" | "redact" | "erase";

/** Redaction plan passed to the apply pipeline. */
export type RedactionPlan = {
  targets: RedactionTarget[];
  mode?: RedactionMode;
  fillColor?: { r: number; g: number; b: number };
  /**
   * Fallback label for targets without their own label. Every target must
   * contain a non-degenerate parallelogram quad when this is set.
   */
  overlayText?: string | null;
  removeIntersectingAnnotations?: boolean;
  stripMetadata?: boolean;
  stripAttachments?: boolean;
  /**
   * When `true`, remove the outline, named destinations, page labels and the
   * information about article threads: text about the pages that can repeat
   * what a page says. Links by name get their destination instead, so they
   * still work. By default they stay, and the report has a warning when they
   * quote removed text. The warning does not repeat the text.
   */
  stripNavigation?: boolean;
  /**
   * When `true`, opt in to taking out what the document's hidden layers
   * cover. By default, documents that hide Optional Content are rejected,
   * because hidden layers may carry content the user never saw and cannot
   * safely target. With this flag set, the content of layers that are off,
   * or not shown on the screen, leaves pages, Forms, patterns, masks and
   * annotations before redaction runs, and all layers are shown after it.
   */
  sanitizeHiddenOcgs?: boolean;
  /**
   * What happens when a target partially overlaps an image whose format
   * the mask path cannot rewrite. `"error"` (the default) refuses the
   * apply: the blockers readable from the image dictionaries (filter
   * chain, colour space, bit depth, `/Decode`, the `/DecodeParms`
   * shape, and the same checks on an alpha) are caught before any page
   * is rewritten. A JPEG that only fails once decoded, or a fax stream
   * whose parameters contradict the image's own dimensions, is reported
   * later. Either way the document is unchanged.
   * `"remove"` drops each such image invocation entirely and records a
   * warning.
   */
  unsupportedImageFallback?: "error" | "remove";
  /**
   * When `true`, opt in to redacting a document that carries digital
   * signatures, destroying them in the process. By default such a document
   * is rejected before anything is modified.
   *
   * A full-save rewrite relocates every byte the signatures' `/ByteRange`
   * digests cover, so no signature can survive redaction: the only choice
   * is between refusing and removing, and there is no third outcome in
   * which the document comes back both redacted and signed. Setting this on
   * a document that carries no signature is a no-op rather than an error,
   * and it does not reach an unsigned signature field or a
   * signing-in-progress placeholder, because neither protects anything.
   * What it destroyed is listed in {@link ApplyReport.signaturesRemoved}.
   */
  allowInvalidatingSignatures?: boolean;
};

/** Concrete fill color type derived from the plan shape. */
export type FillColor = NonNullable<RedactionPlan["fillColor"]>;

/** Normalized page size in PDF user-space units. */
export type PageSize = { width: number; height: number };

/** Extracted text item with geometry. */
export type TextItem = {
  text: string;
  bbox: { x: number; y: number; width: number; height: number };
  quad?: [Point, Point, Point, Point];
  /**
   * Byte offset of the item's first character in the visual-order page
   * text, measured in UTF-8 bytes and not in JavaScript string units.
   * Slice with a UTF-8 view of the text, or use the offsets purely as
   * ordering keys.
   */
  byteStart: number;
  /**
   * Byte offset one past the item's last character in the visual-order
   * page text. Equals `byteStart` plus the item's own UTF-8 length when
   * visual ordering kept the item's glyphs adjacent. When it did not, the
   * range widens to the smallest span holding all of the item's
   * characters, which can swallow synthetic word breaks and other items
   * entirely. Two items' ranges can therefore overlap, so the slice is
   * an extent and not a substring to attribute to this item.
   */
  byteEnd: number;
};

/**
 * Geometry for a single laid-out glyph, in normalized page-space units.
 *
 * Returned by {@link getPageGlyphs}, never as part of {@link PageText}: a
 * dense page produces thousands of these objects, so glyph geometry is
 * opt-in and should be requested for the pages that need it rather than
 * for every page up front.
 */
export type Glyph = {
  /**
   * The glyph's decoded text, a single character in the supported subset.
   * Empty when the font says the code has no text, and for the second
   * place of a glyph that renderers draw in two; a target there still
   * removes the glyph.
   */
  text: string;
  /**
   * Axis-aligned bounds of the glyph. As wide as the font's advance:
   * character and word spacing after the glyph are not in it.
   */
  bbox: { x: number; y: number; width: number; height: number };
  /** The glyph's four corners, which unlike `bbox` keep rotation and skew. */
  quad: [Point, Point, Point, Point];
  /**
   * False when the glyph was drawn in text rendering mode 3 (invisible),
   * as in the text layer of a scanned page. Invisible glyphs are reported
   * because redaction still has to remove them, but they never appear in
   * extracted text or in search results.
   */
  visible: boolean;
  /**
   * Raw advance width in 1/1000 em font units, before the text matrix,
   * font size, and horizontal scaling are applied.
   */
  widthUnits: number;
};

/** Extracted text and geometry for a page. */
export type PageText = {
  pageIndex: number;
  text: string;
  items: TextItem[];
};

/**
 * Caller-facing knobs for a single {@link searchText} or
 * {@link searchRegex} call.
 */
export type SearchOptions = {
  /**
   * When `true`, a match is kept only where it is not glued to a
   * surrounding word: the character immediately before the match, and the
   * one immediately after it, must not be alphanumeric. Searching `eta` on
   * a page reading `Beta Gamma` then finds nothing, while `beta` still
   * finds the word.
   *
   * Each side is tested only when the query's own edge character on that
   * side is alphanumeric. A query ending in `)` already carries its own
   * separator, so it does not additionally demand a non-alphanumeric
   * character after the paren, and `(secret)` matches inside `a(secret)b`.
   *
   * The test runs on the same normalized text the match was found in, so a
   * line break, a hyphenation join, and a run of spaces all read as the
   * single space they normalize to.
   *
   * For {@link searchRegex} the edges tested are the matched text's own,
   * and the test is defined over alphanumeric characters rather than the
   * regex crate's `\b`, which counts `_` as a word character.
   *
   * @defaultValue `false`
   */
  wordBoundary?: boolean;
};

/** Search result returned in visual glyph order. */
export type TextMatch = {
  text: string;
  pageIndex: number;
  quads: Array<[Point, Point, Point, Point]>;
};

/**
 * What a signature-bearing structure is.
 *
 * - `"approval"`: an ordinary signature over the document.
 * - `"certification"`: the author signature named by the catalog's
 *   `/Perms /DocMDP`, which also declares how much later change is allowed.
 * - `"docTimeStamp"`: an RFC 3161 document timestamp.
 * - `"usageRights"`: a Reader-enabling signature, usually reached through
 *   `/Perms /UR3` rather than through a form field.
 * - `"placeholder"`: a signing-in-progress reservation. A value is present
 *   but it covers no bytes, so nothing is protected.
 * - `"unsigned"`: a signature field carrying no value at all.
 */
export type SignatureKind =
  | "approval"
  | "certification"
  | "docTimeStamp"
  | "usageRights"
  | "placeholder"
  | "unsigned";

/**
 * One signature-bearing structure of a document.
 *
 * Every optional field is absent (`undefined`) rather than `null` when the
 * document does not carry it, because the wasm boundary serializes a
 * missing Rust value as `undefined`.
 */
export type SignatureField = {
  /**
   * Fully-qualified field name, the `/T` chain joined with `.`. Absent when
   * the field carries no name, which is legal, and for a signature reached
   * only through the catalog's `/Perms`, which has no field at all.
   */
  name?: string;
  /** True when this structure covers bytes a save would relocate. */
  signed: boolean;
  kind: SignatureKind;
  /**
   * The signature's `/SubFilter`, which names the format of the blob rather
   * than anything about its validity.
   */
  subFilter?: string;
  /**
   * A certification signature's `/DocMDP` permission level: 1, 2 or 3,
   * saying how much change the certifier permitted.
   */
  docMdpPermissions?: number;
  /**
   * The page the signature's first widget is on. Absent when it has no
   * widget or when no page lists it.
   */
  pageIndex?: number;
  /**
   * The widget's rectangle in normalized page space, the same frame
   * {@link Glyph.bbox} and {@link TextMatch} quads use. Present only when
   * `pageIndex` is: a widget no page lists has no page box to normalize
   * against.
   *
   * Never treat its absence as "not signed". A signature with a zero-sized
   * widget, or with no widget at all, protects exactly as much as one that
   * draws a stamp.
   */
  bbox?: { x: number; y: number; width: number; height: number };
};

/** What a document carries in the way of digital signatures. */
export type DocumentSignatures = {
  /**
   * Signature structures a save would invalidate. Zero means nothing in the
   * document is currently protected.
   */
  signedCount: number;
  /**
   * Signature fields that have never been signed. A `"placeholder"` is not
   * counted here: it has a value, it is simply a reservation.
   */
  unsignedFieldCount: number;
  /**
   * One entry per signature structure, signed or not, including the ones
   * reachable only through the catalog's `/Perms`.
   */
  fields: SignatureField[];
  /**
   * Raw `/AcroForm /SigFlags`. Evidence only: never the reason a document is
   * refused.
   */
  sigFlags?: number;
  hasPermsDocMdp: boolean;
  hasPermsUr3: boolean;
  hasDss: boolean;
  hasXfa: boolean;
};

/**
 * One signature structure destroyed by an apply that ran under
 * {@link RedactionPlan.allowInvalidatingSignatures}.
 *
 * What was removed is listed rather than counted because a bare number
 * could not tell a destroyed certification from an approval, nor an
 * unnamed field from a `/Perms` signature that has no field at all.
 */
export type RemovedSignature = {
  /**
   * Fully-qualified field name, the `/T` chain joined with `.`. Absent
   * for a field carrying no name, which is legal, and for a signature
   * reached only through the catalog's `/Perms`.
   */
  fieldName?: string;
  /**
   * The same {@link SignatureKind} {@link getSignatures} reports, so a
   * caller can line up what the document carried against what the apply
   * destroyed. `"placeholder"` and `"unsigned"` never appear here:
   * neither protects anything, so neither is stripped.
   */
  kind: SignatureKind;
  /** The signature's `/SubFilter`, naming the format of the removed blob. */
  subFilter?: string;
  /**
   * Widget annotations unlinked with it. Zero for a document timestamp
   * and for any other signature that never had a widget. Disjoint from
   * {@link ApplyReport.annotationsRemoved}: signature widgets are gone
   * before the per-page annotation sweep runs, so it never sees them.
   */
  widgetsRemoved: number;
};

/** Summary of work performed by a redaction apply pass. */
export type ApplyReport = {
  pagesTouched: number;
  textGlyphsRemoved: number;
  pathPaintsRemoved: number;
  imageDrawsRemoved: number;
  /**
   * Number of Image XObject draws whose underlying stream was rewritten in
   * place to mask only the targeted pixel region, instead of being dropped
   * entirely. Each masked image is copied on write, so images shared across
   * pages are not affected.
   */
  imageDrawsMasked: number;
  /**
   * Number of Image XObject draws removed entirely because a partial overlap
   * could not be masked: the image format is outside the supported masking
   * subset or its geometry could not be computed. Always accompanied by a
   * warning naming the XObject.
   */
  imageDrawsRemovedUnsupported: number;
  annotationsRemoved: number;
  /** Number of Form XObject per-page copies produced by copy-on-write redaction. */
  formXObjectsRewritten: number;
  /**
   * Number of overlay labels painted, counting both per-target `label` values
   * and the plan-level `overlayText` fallback.
   */
  overlayLabelsApplied: number;
  /**
   * Targets whose label did not fit inside its selected concrete quad even at
   * the smallest allowed font size. The label is painted clipped to that quad;
   * the full text still lands in the text layer. `targetIndex` refers to the
   * position in the plan's `targets` array.
   */
  overlayLabelsClipped: { pageIndex: number; targetIndex: number }[];
  /**
   * Signature structures destroyed under
   * {@link RedactionPlan.allowInvalidatingSignatures}. Empty on every
   * other apply, including on a document whose only signature fields were
   * never signed, so an empty array is never evidence that a signature
   * survived: a signed document without the opt-in is refused instead.
   */
  signaturesRemoved: RemovedSignature[];
  warnings: string[];
};

/**
 * What a document may ask of the engine. A call that passes one of them is
 * refused, and the message ends with the name of the limit in parentheses.
 *
 * Those "of a page" are counted anew for each page. The others hold for one
 * call, such as opening, or an apply with all its pages.
 */
export type ResourceLimits = {
  /** Bytes of memory held at the same time, estimated. Default 939,524,096. */
  memory: number;
  /** Length of the file. Default 402,653,184. */
  fileBytes: number;
  /** Indirect objects. Default 2,000,000. */
  objects: number;
  /** Rows of cross-reference tables. Default 16,777,216. */
  xrefRows: number;
  /** Decoded bytes of the streams of a page. Default 268,435,456. */
  decodedBytes: number;
  /** Decoded bytes of one image under a target. Default 536,870,912. */
  imageBytes: number;
  /** Operators of a page, those of a Form each time it is drawn. Default 1,000,000. */
  operators: number;
  /** Path segments of a page. Default 2,000,000. */
  pathSegments: number;
  /** Glyphs of a page. Default 500,000. */
  glyphs: number;
  /** How often a page draws a Form. Default 100,000. */
  formDraws: number;
  /** Entries in the tables of the fonts of a page. Default 2,097,152. */
  fontEntries: number;
  /** Steps of work, which bound the time. Default 60,000,000. */
  steps: number;
  /**
   * Steps that an apply gets on top for each page with targets, and with
   * `sanitizeHiddenOcgs` for each MiB of content. Default 40,000,000.
   */
  pageSteps: number;
};
