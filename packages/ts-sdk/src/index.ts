import { toPdfError } from "./errors.js";
import { checkPageIndex, checkPlan, checkSearchOptions } from "./input.js";
import type {
  ApplyReport,
  DocumentSignatures,
  Glyph,
  PageSize,
  PageText,
  PdfHandle,
  RedactionPlan,
  RemovedSignature,
  ResourceLimits,
  SearchOptions,
  TextItem,
  TextMatch,
} from "./types.js";
import type {
  RawApplyReport,
  RawGlyph,
  RawPageText,
  RawPoint,
  RawQuad,
  RawTextMatch,
  WasmModule,
} from "./wire.js";

export {
  PdfCorruptError,
  PdfError,
  PdfInputError,
  PdfLimitError,
  PdfMissingObjectError,
  PdfOptionError,
  PdfPageIndexError,
  PdfParseError,
  PdfPasswordError,
  PdfUnsupportedError,
  PdfVerificationError,
} from "./errors.js";
export type * from "./types.js";

let wasmModule: WasmModule | null = null;
let initPromise: Promise<void> | null = null;

/**
 * Loads the generated WebAssembly module used by the browser-facing SDK.
 *
 * Call this once before opening PDFs. Safe to call concurrently — the module
 * is loaded only once.
 */
export function initWasm(): Promise<void> {
  if (!initPromise) {
    initPromise = import("../vendor/pdf-wasm/pdf_wasm.js").then((module) => {
      wasmModule = module as unknown as WasmModule;
    });
  }
  return initPromise;
}

function requireWasm(): WasmModule {
  if (!wasmModule) {
    throw new Error("WASM module is not initialized. Call initWasm() first.");
  }
  return wasmModule;
}

function call<T>(run: (wasm: WasmModule) => T): T {
  const wasm = requireWasm();
  try {
    return run(wasm);
  } catch (thrown) {
    throw toPdfError(thrown);
  }
}

function callForPage<T>(pageIndex: number, run: (wasm: WasmModule) => T): T {
  return call((wasm) => {
    checkPageIndex(pageIndex);
    return run(wasm);
  });
}

/**
 * Opens an unencrypted PDF from raw bytes, or an encrypted PDF whose user
 * password is empty. For encrypted PDFs that require a non-empty user- or
 * owner-supplied password, use {@link openPdfWithPassword}.
 */
export function openPdf(input: Uint8Array): PdfHandle {
  return call((wasm) => wasm.openPdf(input));
}

/**
 * Opens an encrypted PDF from raw bytes using the supplied password.
 *
 * The password is tried first as the user password, then as the owner
 * password. If neither authenticates, the call throws. For unencrypted
 * documents the password is ignored.
 *
 * @param input - Raw PDF bytes.
 * @param password - User or owner password, UTF-8 encoded.
 */
export function openPdfWithPassword(input: Uint8Array, password: string): PdfHandle {
  return call((wasm) => wasm.openPdfWithPassword(input, password));
}

/**
 * Opens an Adobe.PubSec-encrypted PDF using a recipient certificate.
 *
 * Both buffers must be DER-encoded: `certDer` is a standard X.509 v3
 * certificate; `privateKeyDer` is its matching RSA private key in PKCS#8
 * `PrivateKeyInfo` form (the typical output of WebCrypto
 * `subtle.exportKey("pkcs8", ...)` or OpenSSL `-outform DER`). PEM and
 * PKCS#12 inputs must be converted by the caller before invocation.
 *
 * The SDK never stores, persists, or transmits either buffer — they are
 * passed through to the WASM decryption path and dropped on completion.
 *
 * Throws a {@link PdfPasswordError} when no recipient blob in the PDF
 * unwraps with the supplied private key, and a {@link PdfUnsupportedError}
 * when the PDF needs a password (use {@link openPdfWithPassword}). For
 * unencrypted documents the certificate is ignored.
 *
 * @param input - Raw PDF bytes.
 * @param certDer - DER-encoded X.509 certificate.
 * @param privateKeyDer - DER-encoded PKCS#8 RSA private key.
 */
export function openPdfWithCertificate(
  input: Uint8Array,
  certDer: Uint8Array,
  privateKeyDer: Uint8Array
): PdfHandle {
  return call((wasm) => wasm.openPdfWithCertificate(input, certDer, privateKeyDer));
}

/**
 * Opens a PDF under other limits than the defaults on the memory and work it
 * may take. Every later call on the handle keeps to them as well.
 *
 * With the defaults the wasm memory was measured to grow to 1.5 GB at most, of
 * the four a tab can have. `memory` is an estimate of
 * what the engine holds and not the size of that memory, which can be twice as
 * large.
 * Raise the limit a refusal names for a document that is known to be that
 * large; lower them where less memory is there. A field that does not exist
 * throws.
 *
 * @param input - Raw PDF bytes.
 * @param limits - The limits to change.
 * @param credential - For an encrypted document.
 * @throws {@link PdfLimitError} when the document passes one of them, here or
 * in a later call. {@link PdfInputError} for a limit that does not exist or is
 * no whole number from 0, and for a certificate without its key.
 */
export function openPdfWithLimits(
  input: Uint8Array,
  limits: Partial<ResourceLimits>,
  credential:
    | { password?: string; certDer?: never; privateKeyDer?: never }
    | { password?: never; certDer: Uint8Array; privateKeyDer: Uint8Array } = {}
): PdfHandle {
  const { password, certDer, privateKeyDer } = credential;
  // `{ glyphs: undefined }` is a limit left out.
  const given =
    limits && typeof limits === "object"
      ? Object.fromEntries(Object.entries(limits).filter(([, value]) => value !== undefined))
      : limits;
  return call((wasm) =>
    wasm.openPdfWithLimits(input, given, password, certDer, privateKeyDer)
  );
}

/** Returns the number of pages in the opened PDF. */
export function getPageCount(handle: PdfHandle): number {
  return call((wasm) => wasm.getPageCount(handle));
}

/** Returns the normalized page size for a zero-based page index. */
export function getPageSize(handle: PdfHandle, pageIndex: number): PageSize {
  return callForPage(pageIndex, (wasm) => wasm.getPageSize(handle, pageIndex));
}

/** Extracts page text and geometry for the supported subset. */
export function extractText(handle: PdfHandle, pageIndex: number): PageText {
  return normalizePageText(callForPage(pageIndex, (wasm) => wasm.extractText(handle, pageIndex)));
}

/**
 * Returns per-glyph geometry for a page, in content-stream draw order.
 *
 * Draw order is not the visual reading order {@link extractText} returns.
 * It is the order the glyphs exist in, which is why it can carry every
 * glyph including invisible ones. For reading order read
 * `extractText(...).text`, which is already in it, or sort
 * `extractText(...).items` by `byteStart`. The items are in draw order
 * too; only their offsets carry the visual order.
 *
 * Payload note: this returns one object per glyph, so a dense page yields
 * thousands of them. Treat it as opt-in: request it for the page a tool
 * is actually working on rather than for every page of a document.
 */
export function getPageGlyphs(handle: PdfHandle, pageIndex: number): Glyph[] {
  return callForPage(pageIndex, (wasm) => wasm.getPageGlyphs(handle, pageIndex)).map(
    normalizeGlyph
  );
}

/**
 * Reports the digital signatures the document carries.
 *
 * Computed on demand, not cached: {@link applyRedactions} can remove
 * signatures, so an answer kept from before it ran would be stale.
 *
 * `signedCount` is what a caller checks before saving. A full-save rewrite
 * renumbers every object and moves every byte offset, so no signature
 * survives a round trip through this engine, whether or not anything was
 * redacted.
 *
 * Detection is structural and independent of geometry: a signature with a
 * zero-sized widget, one with no widget at all, and one reachable only
 * through the catalog's `/Perms` are all reported, and all three protect
 * the file exactly as much as one that draws a visible stamp.
 */
export function getSignatures(handle: PdfHandle): DocumentSignatures {
  return call((wasm) => wasm.getSignatures(handle));
}

/**
 * Searches page text in visual order and returns page-space match quads.
 *
 * Matching is case-insensitive, and whitespace-insensitive in both
 * directions: the query's whitespace runs and the page's both collapse to
 * a single space, so a query matches across a line break without knowing
 * where the break fell. Ligatures match their letters, separate accents the
 * accented letter, and quotes and dashes each other. Letter-spaced words are
 * words. Accents count: `Muller` does not find `Müller`.
 *
 * An empty result is no proof that the text is nowhere on the page: scans,
 * outlined or invisible text and fonts with a wrong character map are missed.
 *
 * Pass {@link SearchOptions} to require whole-word matches. Omitting the
 * argument, or passing `undefined`, uses the defaults.
 */
export function searchText(
  handle: PdfHandle,
  pageIndex: number,
  query: string,
  options?: SearchOptions | null
): TextMatch[] {
  return callForPage(pageIndex, (wasm) => {
    checkSearchOptions(options ?? undefined);
    return wasm.searchText(handle, pageIndex, query, options ?? undefined);
  }).map(normalizeTextMatch);
}

/**
 * Searches page text with a regular expression and returns page-space
 * match quads.
 *
 * The pattern is Rust `regex` syntax, not JavaScript's: no
 * backreferences, no lookaround, and no Unicode property classes
 * (`\p{...}` and `\P{...}`, whose tables are compiled out of the wasm
 * bundle to keep it down). An unsupported construct throws rather than
 * matching nothing, and so does a pattern whose compiled form is
 * oversized, such as a huge bounded repetition.
 *
 * Unlike {@link searchText}, which folds case on both sides, the pattern
 * runs against the page's text in its own case, so `[A-Z]` matches the
 * capitals the page draws and `(?i)` is how case-insensitive matching is
 * asked for.
 *
 * The page is one line by the time the pattern sees it: line breaks and
 * whitespace runs are collapsed to single spaces, so `\s` only ever
 * matches one space. Page text therefore contains no newline at all, and
 * a pattern that can *only* match text containing one throws instead of
 * silently finding nothing. That is decided from what the pattern
 * compiled to, not from how it was typed, so `\n`, `\x0a`, `[\n]` and
 * `foo\nbar` throw, while everything that has a newline-free match is
 * accepted: `[^\n]+` (which takes the whole page), `.`, `(?s).`, `\s`,
 * `\S`, `\d`, `\D`, `\w` and `\W`.
 *
 * The collapsing pass rewrites every whitespace character, not only the
 * line break, so a tab, a carriage return, a form feed or a no-break
 * space spelled literally in a pattern compiles and then finds nothing.
 * Only the newline is refused outright. Should a construct evade the
 * analysis, the only consequence is likewise that it finds nothing.
 *
 * {@link SearchOptions.wordBoundary} filters the matches the pattern
 * found. It is defined over alphanumeric characters rather than the regex
 * crate's `\b`, which counts `_` as a word character, so the two disagree
 * on underscored text.
 *
 * The oversize check is on the compiled program, not on how long the
 * search runs: a twelve-character pattern such as `[\s\S]{5000}` compiles
 * well under the cap and then takes seconds on a large page. This call is
 * synchronous and blocks whichever thread makes it, so run it in a web
 * worker when the tab has to stay responsive.
 *
 * @throws when the pattern does not compile, compiles to an oversized
 * program, or has no match that is free of newlines.
 */
export function searchRegex(
  handle: PdfHandle,
  pageIndex: number,
  pattern: string,
  options?: SearchOptions | null
): TextMatch[] {
  return callForPage(pageIndex, (wasm) => {
    checkSearchOptions(options ?? undefined);
    return wasm.searchRegex(handle, pageIndex, pattern, options ?? undefined);
  }).map(normalizeTextMatch);
}

/**
 * Applies a redaction plan to the opened handle in place.
 *
 * It succeeds as a whole or changes nothing. After a throw the document is
 * what it was, and can be saved, read or redacted with another plan. The
 * engine checks its own result first and throws a
 * {@link PdfVerificationError} when it finds it wrong.
 *
 * Show {@link ApplyReport.targets} and {@link ApplyReport.warnings} to the
 * person before the result is used: the first says what each box removed, the
 * second what may still be there.
 *
 * A document carrying a signature that still protects bytes is refused
 * before anything is modified, because a full-save rewrite moves every
 * byte the signature covers. Set
 * {@link RedactionPlan.allowInvalidatingSignatures} to redact it anyway;
 * the signatures the apply then destroyed are listed in
 * {@link ApplyReport.signaturesRemoved}. Check {@link getSignatures}
 * first to know which of the two a document needs.
 *
 * @throws {@link PdfError} in one of its subclasses.
 */
export function applyRedactions(handle: PdfHandle, plan: RedactionPlan): ApplyReport {
  return normalizeApplyReport(
    call((wasm) => {
      checkPlan(plan);
      return wasm.applyRedactions(handle, plan);
    })
  );
}

/**
 * Saves the current document state as a new PDF byte array.
 *
 * This invalidates every digital signature the document carries, even
 * when nothing was redacted: the writer is a full save, so every byte a
 * signature's `/ByteRange` covers moves. It is permitted rather than
 * refused so a signed document can still be round-tripped for
 * inspection, but it returns bytes and no report, so nothing warns here.
 * Call {@link getSignatures} before saving to know whether that matters.
 * {@link applyRedactions} does refuse, because it has a plan to opt into
 * and a report to speak through.
 */
export function savePdf(handle: PdfHandle): Uint8Array {
  return call((wasm) => wasm.savePdf(handle));
}

/**
 * Frees the WASM memory backing a PdfHandle.
 *
 * After calling this, the handle must not be used again. Call this when
 * you are done with a document to avoid leaking memory.
 */
export function freePdf(handle: PdfHandle): void {
  (handle as unknown as { free(): void }).free();
}

/** What an optional field holds must be said, or it would be dropped unseen. */
type Complete<T> = { [K in keyof Required<T>]: T[K] };

function normalizePageText(raw: RawPageText): PageText {
  return {
    pageIndex: raw.page_index,
    text: raw.text,
    items: raw.items.map(
      (item): Complete<TextItem> => ({
        text: item.text,
        bbox: item.bbox,
        quad: item.quad ? normalizeQuad(item.quad) : undefined,
        byteStart: item.byte_start,
        byteEnd: item.byte_end,
      })
    ),
  };
}

function normalizeGlyph(raw: RawGlyph): Glyph {
  return {
    text: raw.text,
    bbox: raw.bbox,
    quad: normalizeQuad(raw.quad),
    visible: raw.visible,
    widthUnits: raw.widthUnits,
  };
}

function normalizeTextMatch(raw: RawTextMatch): TextMatch {
  return {
    text: raw.text,
    pageIndex: raw.page_index,
    quads: raw.quads.map(normalizeQuad),
  };
}

function normalizeQuad(quad: RawQuad): [RawPoint, RawPoint, RawPoint, RawPoint] {
  return Array.isArray(quad) ? quad : quad.points;
}

function normalizeApplyReport(raw: RawApplyReport): ApplyReport {
  return {
    pagesTouched: raw.pages_touched,
    textGlyphsRemoved: raw.text_glyphs_removed,
    pathPaintsRemoved: raw.path_paints_removed,
    imageDrawsRemoved: raw.image_draws_removed,
    imageDrawsMasked: raw.image_draws_masked ?? 0,
    imageDrawsRemovedUnsupported: raw.image_draws_removed_unsupported ?? 0,
    annotationsRemoved: raw.annotations_removed,
    formXObjectsRewritten: raw.form_xobjects_rewritten ?? 0,
    overlayLabelsApplied: raw.overlay_labels_applied ?? 0,
    overlayLabelsClipped: (raw.overlay_labels_clipped ?? []).map((clip) => ({
      pageIndex: clip.page_index,
      targetIndex: clip.target_index,
    })),
    signaturesRemoved: (raw.signatures_removed ?? []).map(
      (entry): Complete<RemovedSignature> => ({
        fieldName: entry.field_name ?? undefined,
        kind: entry.kind,
        subFilter: entry.sub_filter ?? undefined,
        widgetsRemoved: entry.widgets_removed,
      })
    ),
    targets: (raw.targets ?? []).map((target) => ({
      planIndex: target.plan_index,
      glyphsRemoved: target.glyphs_removed,
      removedText: target.removed_text,
      pathsRemoved: target.paths_removed,
      imagesRemoved: target.images_removed,
      annotationsRemoved: target.annotations_removed,
    })),
    warnings: raw.warnings,
  };
}
