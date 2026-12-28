import { useCallback, useEffect, useState, type ChangeEvent, type FormEvent } from "react";
import {
  applyRedactions,
  extractText,
  freePdf,
  getPageCount,
  getPageSize,
  getSignatures,
  initWasm,
  openPdf,
  openPdfWithPassword,
  savePdf,
  searchText,
  PdfPasswordError,
  type PdfHandle,
  type Point,
  type QuadGroupTarget,
  type RectTarget,
  type RedactionMode,
  type RedactionPlan,
  type ApplyReport,
  type DocumentSignatures,
} from "@fabifont/open-redact-pdf";
import { GlobalWorkerOptions, getDocument, type PDFDocumentProxy } from "pdfjs-dist";
import { Toolbar } from "./components/Toolbar";
import { Sidebar } from "./components/Sidebar";
import { PageView } from "./components/PageView";
import { explain, type Refusal } from "./refusal";

GlobalWorkerOptions.workerSrc = new URL(
  "pdfjs-dist/build/pdf.worker.min.mjs",
  import.meta.url
).toString();

export const ZOOM_LEVELS = [0.5, 0.75, 1, 1.25, 1.5, 2] as const;

type UiTextMatch = {
  text: string;
  pageIndex: number;
  quads: Array<[Point, Point, Point, Point]>;
};

export function App() {
  const [status, setStatus] = useState("Load a PDF to start.");
  const [error, setError] = useState<string | null>(null);
  const [fileName, setFileName] = useState<string | null>(null);
  const [pdfBytes, setPdfBytes] = useState<Uint8Array | null>(null);
  const [pdfPassword, setPdfPassword] = useState<string | null>(null);
  const [handle, setHandle] = useState<PdfHandle | null>(null);
  const [pageSizes, setPageSizes] = useState<Array<{ width: number; height: number }>>([]);
  const [manualTargets, setManualTargets] = useState<RectTarget[]>([]);
  const [searchTargets, setSearchTargets] = useState<QuadGroupTarget[]>([]);
  const [searchMatches, setSearchMatches] = useState<UiTextMatch[]>([]);
  const [searchQuery, setSearchQuery] = useState("");
  const [downloadBytes, setDownloadBytes] = useState<Uint8Array | null>(null);
  const [applyReport, setApplyReport] = useState<ApplyReport | null>(null);
  // The page of each target the report speaks of. The targets themselves are
  // cleared when the redacted file is opened.
  const [reportPages, setReportPages] = useState<number[]>([]);
  const [refusal, setRefusal] = useState<Refusal | null>(null);
  const [redactionMode, setRedactionMode] = useState<RedactionMode>("redact");
  const [pageTexts, setPageTexts] = useState<Array<{ text: string; error: string | null }>>([]);
  const [renderErrors, setRenderErrors] = useState<Record<number, string>>({});
  const [previewDocument, setPreviewDocument] = useState<PDFDocumentProxy | null>(null);
  const [zoom, setZoom] = useState(1);
  const [collapsedPages, setCollapsedPages] = useState<Set<number>>(new Set());
  const [sanitizeHiddenOcgs, setSanitizeHiddenOcgs] = useState(false);
  const [removeUnsupportedImages, setRemoveUnsupportedImages] = useState(false);
  const [stripNavigation, setStripNavigation] = useState(false);
  const [minGlyphOverlap, setMinGlyphOverlap] = useState(0);
  const [allowInvalidatingSignatures, setAllowInvalidatingSignatures] = useState(false);
  const [signatures, setSignatures] = useState<DocumentSignatures | null>(null);
  // A signature scan can fail on its own (a malformed /ByteRange, say)
  // without the document being unreadable, so the failure is shown in the
  // banner instead of aborting the open.
  const [signatureScanError, setSignatureScanError] = useState<string | null>(null);
  // When opening an encrypted PDF fails with PdfError::InvalidPassword we
  // stash the bytes here so the user can enter a password and retry.
  const [pendingEncryptedBytes, setPendingEncryptedBytes] = useState<Uint8Array | null>(null);
  const [pendingFileName, setPendingFileName] = useState<string | null>(null);
  const [passwordInput, setPasswordInput] = useState("");

  useEffect(() => {
    if (!pdfBytes) {
      setPreviewDocument(null);
      return;
    }
    let cancelled = false;
    let documentRef: PDFDocumentProxy | null = null;
    setRenderErrors({});
    getDocument({
      data: Uint8Array.from(pdfBytes),
      password: pdfPassword ?? undefined,
    })
      .promise.then((document) => {
        documentRef = document;
        if (!cancelled) setPreviewDocument(document);
      })
      .catch((caught) => {
        if (!cancelled) {
          setError(explain(caught).text);
          setStatus("PDF.js preview failed.");
          setPreviewDocument(null);
        }
      });
    return () => {
      cancelled = true;
      setPreviewDocument((current) => (current === documentRef ? null : current));
      void documentRef?.destroy();
    };
  }, [pdfBytes, pdfPassword]);

  async function loadPdfBytes(bytes: Uint8Array, password: string | null = null) {
    setError(null);
    setRefusal(null);
    setStatus("Initializing WebAssembly...");
    await initWasm();
    // First, so that the document before it stays whole when this one does not
    // open.
    const input = Uint8Array.from(bytes);
    const nextHandle = password === null ? openPdf(input) : openPdfWithPassword(input, password);
    if (handle) freePdf(handle);
    const pageCount = getPageCount(nextHandle);
    const sizes = Array.from({ length: pageCount }, (_, pageIndex) =>
      getPageSize(nextHandle, pageIndex)
    );
    setHandle(nextHandle);
    setPdfBytes(Uint8Array.from(bytes));
    setPdfPassword(password);
    setPageSizes(sizes);
    setRenderErrors({});
    setManualTargets([]);
    setSearchTargets([]);
    setSearchMatches([]);
    setApplyReport(null);
    setDownloadBytes(null);
    setCollapsedPages(new Set());
    try {
      setSignatures(getSignatures(nextHandle));
      setSignatureScanError(null);
    } catch (caught) {
      setSignatures(null);
      setSignatureScanError(explain(caught).text);
    }
    const texts = Array.from({ length: pageCount }, (_, pageIndex) => {
      try {
        return { text: extractText(nextHandle, pageIndex).text, error: null };
      } catch (caught) {
        const { text, detail } = explain(caught);
        return { text: "", error: detail ?? text };
      }
    });
    setPageTexts(texts);
    const failureCount = texts.filter((entry) => entry.error !== null).length;
    if (failureCount > 0) {
      setStatus(
        `Loaded ${pageCount} page${pageCount === 1 ? "" : "s"}; text extraction unsupported on ${failureCount} page${failureCount === 1 ? "" : "s"}.`
      );
    } else {
      setStatus(`Loaded ${pageCount} page${pageCount === 1 ? "" : "s"}.`);
    }
  }

  /**
   * Called when the person has opened another document. What they agreed to
   * lose was asked for the one before: its signatures, its hidden layers, its
   * images. The reload after an apply is the same document and does not count.
   */
  function beginDocument(name: string | null) {
    setFileName(name);
    setSanitizeHiddenOcgs(false);
    setRemoveUnsupportedImages(false);
    setAllowInvalidatingSignatures(false);
    setPendingEncryptedBytes(null);
    setPendingFileName(null);
    setPasswordInput("");
  }

  /** What a file that did not open leaves: the document before it, if any. */
  function reportUnopened(caught: unknown) {
    setError(explain(caught).text);
    setStatus(fileName ? `${fileName} is still open.` : "Failed to load PDF.");
  }

  async function onFileChange(event: ChangeEvent<HTMLInputElement>) {
    const file = event.target.files?.[0];
    if (!file) return;
    let bytes: Uint8Array;
    try {
      bytes = new Uint8Array(await file.arrayBuffer());
    } catch (caught) {
      setError(explain(caught).text);
      setStatus("Failed to read file.");
      return;
    }
    try {
      await loadPdfBytes(bytes);
      beginDocument(file.name);
    } catch (caught) {
      setPendingEncryptedBytes(null);
      setPasswordInput("");
      if (caught instanceof PdfPasswordError) {
        setPendingEncryptedBytes(bytes);
        setPendingFileName(file.name);
        setStatus(`Enter the password to open ${file.name}.`);
        setError(null);
      } else {
        reportUnopened(caught);
      }
    }
  }

  async function submitPasswordAttempt(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!pendingEncryptedBytes) return;
    try {
      await loadPdfBytes(pendingEncryptedBytes, passwordInput);
      beginDocument(pendingFileName);
    } catch (caught) {
      if (caught instanceof PdfPasswordError) {
        setError("Password did not authenticate. Try again.");
      } else {
        reportUnopened(caught);
        setPendingEncryptedBytes(null);
        setPasswordInput("");
      }
    }
  }

  function cancelPasswordPrompt() {
    setPendingEncryptedBytes(null);
    setPasswordInput("");
    setStatus(fileName ? `${fileName} is still open.` : "Load a PDF to start.");
    setError(null);
  }

  function addManualTarget(target: RectTarget) {
    setManualTargets((current) => [...current, target]);
    setRefusal(null);
  }

  function clearTargets() {
    setManualTargets([]);
    setSearchTargets([]);
    setSearchMatches([]);
    setApplyReport(null);
    setRefusal(null);
  }

  function togglePageCollapsed(pageIndex: number) {
    setCollapsedPages((current) => {
      const next = new Set(current);
      if (next.has(pageIndex)) next.delete(pageIndex);
      else next.add(pageIndex);
      return next;
    });
  }

  function runSearch() {
    if (!handle || !searchQuery.trim()) return;
    try {
      const matches: UiTextMatch[] = [];
      const failures: string[] = [];
      for (let pageIndex = 0; pageIndex < pageSizes.length; pageIndex++) {
        try {
          for (const match of searchText(handle, pageIndex, searchQuery)) {
            const normalized = normalizeSearchMatch(match);
            if (normalized) {
              matches.push(normalized);
            } else {
              failures.push(`Page ${pageIndex + 1}: search result geometry was invalid`);
            }
          }
        } catch (caught) {
          const { text, detail } = explain(caught);
          failures.push(`Page ${pageIndex + 1}: ${detail ?? text}`);
        }
      }
      const targets = matches.map<QuadGroupTarget>((match) => ({
        kind: "quadGroup",
        pageIndex: match.pageIndex,
        quads: match.quads,
      }));
      setSearchMatches(matches);
      setSearchTargets(targets);
      setError(failures.length > 0 ? failures.join(" | ") : null);
      if (matches.length === 0 && failures.length > 0) {
        setStatus("Search unavailable on one or more pages.");
      } else {
        setStatus(`Found ${matches.length} match${matches.length === 1 ? "" : "es"}.`);
      }
    } catch (caught) {
      setError(explain(caught).text);
      setStatus("Search failed.");
    }
  }

  async function applyPlan() {
    if (!handle || !pdfBytes) return;
    const plan: RedactionPlan = {
      targets: [...manualTargets, ...searchTargets],
      mode: redactionMode,
      removeIntersectingAnnotations: true,
      stripMetadata: true,
      stripAttachments: true,
      sanitizeHiddenOcgs,
      stripNavigation,
      minGlyphOverlap,
      // Omitted rather than sent as "error" when the box is unchecked, so
      // the plan carries the engine's own default instead of restating it.
      ...(removeUnsupportedImages ? { unsupportedImageFallback: "remove" as const } : {}),
      // Same reasoning: an unchecked box sends nothing, so the refusal that
      // protects a signed document is the engine's default and not a value
      // this demo happens to pass.
      ...(allowInvalidatingSignatures ? { allowInvalidatingSignatures: true } : {}),
    };
    setRefusal(null);
    setError(null);
    try {
      const report = applyRedactions(handle, plan);
      const nextBytes = savePdf(handle);
      const stableBytes = Uint8Array.from(nextBytes);
      setApplyReport(report);
      setStatus("Redactions applied. Reopening sanitized PDF...");
      await loadPdfBytes(stableBytes);
      setApplyReport(report);
      setReportPages(plan.targets.map((target) => target.pageIndex));
      setDownloadBytes(stableBytes);
      setStatus("Sanitized PDF ready for download.");
    } catch (caught) {
      const refused = explain(caught);
      setRefusal(refused);
      setStatus("Not redacted. The reason is beside the plan.");
      if (refused.place) showPage(refused.place.pageIndex);
    }
  }

  function showPage(pageIndex: number) {
    setCollapsedPages((current) => new Set([...current].filter((page) => page !== pageIndex)));
    window.document.getElementById(`page-${pageIndex}`)?.scrollIntoView({ block: "center" });
  }

  function downloadSanitizedPdf() {
    if (!downloadBytes) return;
    const url = URL.createObjectURL(
      new Blob([Uint8Array.from(downloadBytes)], { type: "application/pdf" })
    );
    const anchor = window.document.createElement("a");
    anchor.href = url;
    anchor.download = "sanitized.pdf";
    anchor.style.display = "none";
    window.document.body.appendChild(anchor);
    anchor.click();
    anchor.remove();
    window.setTimeout(() => URL.revokeObjectURL(url), 0);
  }

  const setRenderError = useCallback((pageIndex: number, message: string | null) => {
    setRenderErrors((current) => {
      const next = { ...current };
      if (message) next[pageIndex] = message;
      else delete next[pageIndex];
      return next;
    });
  }, []);

  return (
    <div className="app">
      <Toolbar
        onFileChange={onFileChange}
        fileName={fileName}
        status={status}
        error={error}
        zoom={zoom}
        onZoomChange={setZoom}
      />
      {pendingEncryptedBytes && (
        <form className="password-prompt" onSubmit={submitPasswordAttempt}>
          <label className="password-prompt-label">
            <span>Password</span>
            <input
              type="password"
              value={passwordInput}
              autoFocus
              onChange={(event) => setPasswordInput(event.target.value)}
              placeholder="User or owner password"
            />
          </label>
          <button type="submit" className="password-prompt-submit">
            Open
          </button>
          <button type="button" className="password-prompt-cancel" onClick={cancelPasswordPrompt}>
            Cancel
          </button>
        </form>
      )}
      {signatureScanError !== null ? (
        <div className="signature-banner">
          <strong>Signature scan failed.</strong> {signatureScanError} Treat this document as signed
          until that is understood.
        </div>
      ) : signatures !== null && signatures.signedCount > 0 ? (
        <div className="signature-banner">
          <strong>
            {signatures.signedCount} signature{signatures.signedCount === 1 ? "" : "s"} still
            protect{signatures.signedCount === 1 ? "s" : ""} this document.
          </strong>{" "}
          Saving rewrites every byte the digests cover, so redaction destroys the signatures rather
          than preserving them. Apply refuses until "Allow invalidating signatures" is checked.
          <div className="signature-banner-detail">{describeSignatures(signatures)}</div>
          {signatures.hasXfa ? (
            <div className="signature-banner-detail">
              This form also carries XFA, which the engine cannot rewrite: the apply refuses even
              with the box checked.
            </div>
          ) : null}
        </div>
      ) : null}
      <div className="main-layout">
        <Sidebar
          hasHandle={handle !== null}
          searchQuery={searchQuery}
          onSearchQueryChange={setSearchQuery}
          onSearch={runSearch}
          searchMatches={searchMatches.map((match) => ({
            text: match.text,
            pageIndex: match.pageIndex,
          }))}
          manualTargets={manualTargets}
          searchTargets={searchTargets}
          redactionMode={redactionMode}
          onRedactionModeChange={setRedactionMode}
          sanitizeHiddenOcgs={sanitizeHiddenOcgs}
          onSanitizeHiddenOcgsChange={setSanitizeHiddenOcgs}
          removeUnsupportedImages={removeUnsupportedImages}
          onRemoveUnsupportedImagesChange={setRemoveUnsupportedImages}
          allowInvalidatingSignatures={allowInvalidatingSignatures}
          onAllowInvalidatingSignaturesChange={setAllowInvalidatingSignatures}
          stripNavigation={stripNavigation}
          onStripNavigationChange={setStripNavigation}
          minGlyphOverlap={minGlyphOverlap}
          onMinGlyphOverlapChange={setMinGlyphOverlap}
          onApply={applyPlan}
          onClear={clearTargets}
          onDownload={downloadSanitizedPdf}
          applyReport={applyReport}
          reportPages={reportPages}
          downloadReady={downloadBytes !== null}
          refusal={refusal}
          onAddTarget={addManualTarget}
          pageTexts={pageTexts}
        />
        <div className="page-stage">
          {!pdfBytes ? (
            <div className="page-stage-empty">Open a PDF file to get started.</div>
          ) : (
            pageSizes.map((size, pageIndex) => (
              <PageView
                key={pageIndex}
                document={previewDocument}
                pageIndex={pageIndex}
                size={size}
                zoom={zoom}
                collapsed={collapsedPages.has(pageIndex)}
                onToggleCollapsed={() => togglePageCollapsed(pageIndex)}
                manualTargets={manualTargets.filter((target) => target.pageIndex === pageIndex)}
                searchTargets={searchTargets.filter((target) => target.pageIndex === pageIndex)}
                refusedPlace={refusal?.place?.pageIndex === pageIndex ? refusal.place : null}
                onCreateRectTarget={addManualTarget}
                onRenderError={setRenderError}
                renderError={renderErrors[pageIndex] ?? null}
              />
            ))
          )}
        </div>
      </div>
    </div>
  );
}

// --- Signature banner ---

/**
 * Names what the scan found, for a document the banner has already
 * decided is signed.
 *
 * `signedCount` is the only thing that decides that. `/SigFlags` reads
 * here as evidence and nothing more: a document can declare it and carry
 * no signature at all, and carry a real signature with no `/AcroForm` to
 * declare it in.
 */
function describeSignatures(signatures: DocumentSignatures): string {
  const signed = signatures.fields
    .filter((field) => field.signed)
    .map((field) => (field.name ? `${field.kind} (${field.name})` : `${field.kind}, unnamed`));
  const parts = [signed.length > 0 ? signed.join("; ") : "no named field"];
  if (signatures.unsignedFieldCount > 0) {
    parts.push(
      `${signatures.unsignedFieldCount} unsigned field${signatures.unsignedFieldCount === 1 ? "" : "s"} left alone, since an unsigned field protects nothing`
    );
  }
  if (signatures.sigFlags !== undefined) {
    parts.push(`/SigFlags ${signatures.sigFlags} (evidence only)`);
  }
  return parts.join(". ");
}

// --- Search match normalization ---

function normalizeSearchMatch(match: unknown): UiTextMatch | null {
  if (!match || typeof match !== "object") return null;
  const candidate = match as Record<string, unknown>;
  const pageIndex = readPageIndex(candidate);
  const quads = Array.isArray(candidate.quads)
    ? candidate.quads.filter(isQuadCandidate).map(readQuadPoints)
    : [];
  if (pageIndex === null || quads.length === 0 || typeof candidate.text !== "string") return null;
  return { text: candidate.text, pageIndex, quads };
}

function readPageIndex(candidate: Record<string, unknown>): number | null {
  const value = candidate.pageIndex ?? candidate.page_index;
  return typeof value === "number" && Number.isInteger(value) && value >= 0 ? value : null;
}

function isQuadPoints(value: unknown): value is [Point, Point, Point, Point] {
  return Array.isArray(value) && value.length === 4 && value.every(isPoint);
}

function isPoint(value: unknown): value is Point {
  if (!value || typeof value !== "object") return false;
  const candidate = value as Record<string, unknown>;
  return (
    typeof candidate.x === "number" &&
    Number.isFinite(candidate.x) &&
    typeof candidate.y === "number" &&
    Number.isFinite(candidate.y)
  );
}

function isQuadCandidate(
  value: unknown
): value is [Point, Point, Point, Point] | { points: [Point, Point, Point, Point] } {
  return (
    isQuadPoints(value) ||
    (!!value &&
      typeof value === "object" &&
      "points" in value &&
      isQuadPoints((value as { points?: unknown }).points))
  );
}

function readQuadPoints(
  quad: [Point, Point, Point, Point] | { points: [Point, Point, Point, Point] }
): [Point, Point, Point, Point] {
  return Array.isArray(quad) ? quad : quad.points;
}
