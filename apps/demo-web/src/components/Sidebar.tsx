import type {
  ApplyReport,
  QuadGroupTarget,
  RectTarget,
  RedactionMode,
  TargetReport,
} from "@fabifont/open-redact-pdf";
import { inPlainWords, remedyLabels, stripNavigationLabel, type Refusal } from "../refusal";

type UiTextMatch = {
  text: string;
  pageIndex: number;
};

type SidebarProps = {
  hasHandle: boolean;
  searchQuery: string;
  onSearchQueryChange: (value: string) => void;
  onSearch: () => void;
  searchMatches: UiTextMatch[];
  manualTargets: RectTarget[];
  searchTargets: QuadGroupTarget[];
  redactionMode: RedactionMode;
  onRedactionModeChange: (mode: RedactionMode) => void;
  sanitizeHiddenOcgs: boolean;
  onSanitizeHiddenOcgsChange: (value: boolean) => void;
  removeUnsupportedImages: boolean;
  onRemoveUnsupportedImagesChange: (value: boolean) => void;
  allowInvalidatingSignatures: boolean;
  onAllowInvalidatingSignaturesChange: (value: boolean) => void;
  stripNavigation: boolean;
  onStripNavigationChange: (value: boolean) => void;
  minGlyphOverlap: number;
  onMinGlyphOverlapChange: (value: number) => void;
  onApply: () => void;
  onClear: () => void;
  onDownload: () => void;
  applyReport: ApplyReport | null;
  /** The page of each target the report speaks of. */
  reportPages: number[];
  downloadReady: boolean;
  refusal: Refusal | null;
  onAddTarget: (target: RectTarget) => void;
  pageTexts: Array<{ text: string; error: string | null }>;
};

export function Sidebar({
  hasHandle,
  searchQuery,
  onSearchQueryChange,
  onSearch,
  searchMatches,
  manualTargets,
  searchTargets,
  redactionMode,
  onRedactionModeChange,
  sanitizeHiddenOcgs,
  onSanitizeHiddenOcgsChange,
  removeUnsupportedImages,
  onRemoveUnsupportedImagesChange,
  allowInvalidatingSignatures,
  onAllowInvalidatingSignaturesChange,
  stripNavigation,
  onStripNavigationChange,
  minGlyphOverlap,
  onMinGlyphOverlapChange,
  onApply,
  onClear,
  onDownload,
  applyReport,
  reportPages,
  downloadReady,
  refusal,
  onAddTarget,
  pageTexts,
}: SidebarProps) {
  const targetCount = manualTargets.length + searchTargets.length;

  return (
    <aside className="sidebar">
      {/* Search */}
      <div className="sidebar-section">
        <h2 className="section-title">Search</h2>
        <div className="input-row">
          <input
            className="input"
            value={searchQuery}
            onChange={(event) => onSearchQueryChange(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter") onSearch();
            }}
            placeholder="Text to redact..."
            aria-label="Text to redact"
          />
          <button
            type="button"
            className="btn btn-primary"
            onClick={onSearch}
            disabled={!hasHandle || !searchQuery.trim()}
          >
            Find
          </button>
        </div>
      </div>

      {/* Plan */}
      <div className="sidebar-section">
        <h2 className="section-title">Plan</h2>
        <div className="stat-row">
          <span className="stat-pill">
            <strong>{manualTargets.length}</strong> rect
          </span>
          <span className="stat-pill">
            <strong>{searchTargets.length}</strong> search
          </span>
          <span className="stat-pill">
            <strong>{targetCount}</strong> total
          </span>
        </div>
        <label className="field">
          <span className="field-label">Mode</span>
          <select
            className="select"
            value={redactionMode}
            onChange={(event) => onRedactionModeChange(event.target.value as RedactionMode)}
          >
            <option value="redact">Redact (black overlay)</option>
            <option value="erase">Erase (blank space)</option>
            <option value="strip">Strip (remove bytes)</option>
          </select>
        </label>
        <label className="field">
          <span className="field-label">Letters of the rows above and below a box</span>
          <select
            className="select"
            value={minGlyphOverlap}
            onChange={(event) => onMinGlyphOverlapChange(Number(event.target.value))}
          >
            <option value={0}>Remove if touched</option>
            <option value={0.1}>Spare if under 10% hit</option>
            <option value={0.2}>Spare if under 20% hit</option>
          </select>
        </label>
        <label className="field field-checkbox">
          <input
            type="checkbox"
            checked={sanitizeHiddenOcgs}
            onChange={(event) => onSanitizeHiddenOcgsChange(event.target.checked)}
          />
          <span>{remedyLabels.sanitizeHiddenOcgs}</span>
        </label>
        <label className="field field-checkbox">
          <input
            type="checkbox"
            checked={removeUnsupportedImages}
            onChange={(event) => onRemoveUnsupportedImagesChange(event.target.checked)}
          />
          <span>{remedyLabels.unsupportedImageFallback}</span>
        </label>
        <label className="field field-checkbox">
          <input
            type="checkbox"
            checked={allowInvalidatingSignatures}
            onChange={(event) => onAllowInvalidatingSignaturesChange(event.target.checked)}
          />
          <span>{remedyLabels.allowInvalidatingSignatures}</span>
        </label>
        <label className="field field-checkbox">
          <input
            type="checkbox"
            checked={stripNavigation}
            onChange={(event) => onStripNavigationChange(event.target.checked)}
          />
          <span>{stripNavigationLabel}</span>
        </label>
        <div className="button-row">
          <button
            type="button"
            className="btn btn-primary"
            onClick={onApply}
            disabled={!hasHandle || targetCount === 0}
          >
            Apply Redactions
          </button>
          <button
            type="button"
            className="btn btn-danger"
            onClick={onClear}
            disabled={targetCount === 0}
          >
            Clear
          </button>
        </div>
        {refusal ? (
          <div className="sidebar-error" role="alert">
            <p>{refusal.text}</p>
            {refusal.place ? (
              <button
                type="button"
                className="btn btn-danger"
                onClick={() => refusal.place && onAddTarget(refusal.place)}
              >
                Add a box there
              </button>
            ) : null}
            {refusal.detail ? (
              <details>
                <summary>What the engine says</summary>
                {refusal.detail}
              </details>
            ) : null}
          </div>
        ) : null}
      </div>

      {/* Report */}
      {applyReport ? (
        <div className="sidebar-section">
          <h2 className="section-title">Report</h2>
          <div className="report-row">
            <span className="report-label">Pages touched</span>
            <span className="report-value">{applyReport.pagesTouched}</span>
          </div>
          <div className="report-row">
            <span className="report-label">Glyphs removed</span>
            <span className="report-value">{applyReport.textGlyphsRemoved}</span>
          </div>
          <div className="report-row">
            <span className="report-label">Vector paints</span>
            <span className="report-value">{applyReport.pathPaintsRemoved}</span>
          </div>
          <div className="report-row">
            <span className="report-label">Images removed</span>
            <span className="report-value">{applyReport.imageDrawsRemoved}</span>
          </div>
          <div className="report-row">
            <span className="report-label">Images masked in part</span>
            <span className="report-value">{applyReport.imageDrawsMasked}</span>
          </div>
          {applyReport.imageDrawsRemovedUnsupported > 0 ? (
            <div className="report-row">
              <span className="report-label">Images removed whole, not maskable</span>
              <span className="report-value">{applyReport.imageDrawsRemovedUnsupported}</span>
            </div>
          ) : null}
          <div className="report-row">
            <span className="report-label">Forms rewritten</span>
            <span className="report-value">{applyReport.formXObjectsRewritten}</span>
          </div>
          <div className="report-row">
            <span className="report-label">Annotations</span>
            <span className="report-value">{applyReport.annotationsRemoved}</span>
          </div>
          <div className="report-row">
            <span className="report-label">Signatures removed</span>
            <span className="report-value">{applyReport.signaturesRemoved.length}</span>
          </div>
          {applyReport.signaturesRemoved.length > 0 ? (
            <ul className="report-detail-list">
              {applyReport.signaturesRemoved.map((removed, index) => (
                <li key={index}>
                  {removed.kind}
                  {removed.fieldName ? ` (${removed.fieldName})` : ", unnamed"}
                  {removed.widgetsRemoved > 0
                    ? `, ${removed.widgetsRemoved} widget${removed.widgetsRemoved === 1 ? "" : "s"}`
                    : ""}
                </li>
              ))}
            </ul>
          ) : null}
          <h3 className="report-heading">What each box removed</h3>
          <p className="report-note">
            Compare it with what you wanted gone before you use the file.
          </p>
          <ol className="report-targets">
            {applyReport.targets.map((target) => (
              <li key={target.planIndex}>
                <div>
                  Box {target.planIndex + 1}, page {(reportPages[target.planIndex] ?? 0) + 1}:{" "}
                  {describeRemoved(target)}
                </div>
                {target.removedText ? <q>{target.removedText}</q> : null}
              </li>
            ))}
          </ol>
          {applyReport.warnings.length > 0 ? (
            <>
              <h3 className="report-heading">Check before you use the file</h3>
              <ul className="report-warnings">
                {applyReport.warnings.map((warning, index) => (
                  <li key={index}>{inPlainWords(warning)}</li>
                ))}
              </ul>
            </>
          ) : null}
          {downloadReady ? (
            <div className="button-row">
              <button type="button" className="btn btn-primary" onClick={onDownload}>
                Download PDF
              </button>
            </div>
          ) : null}
        </div>
      ) : null}

      {/* Search matches */}
      {searchMatches.length > 0 ? (
        <div className="sidebar-section">
          <h2 className="section-title">Matches ({searchMatches.length})</h2>
          <ul className="match-list">
            {searchMatches.map((match, index) => (
              <li key={index} className="match-item">
                <span className="match-page">p{match.pageIndex + 1}</span>
                <span className="match-text">{match.text}</span>
              </li>
            ))}
          </ul>
        </div>
      ) : null}

      {/* Extracted text */}
      {pageTexts.length > 0 ? (
        <div className="sidebar-section">
          <h2 className="section-title">Extracted Text</h2>
          {pageTexts.map((entry, index) => (
            <details key={index} className="text-panel">
              <summary>Page {index + 1}</summary>
              {entry.error ? (
                <div className="text-panel-content text-panel-error">{entry.error}</div>
              ) : (
                <div className="text-panel-content">{entry.text || "[empty]"}</div>
              )}
            </details>
          ))}
        </div>
      ) : null}
    </aside>
  );
}

function describeRemoved(target: TargetReport): string {
  const parts = [
    [target.glyphsRemoved, "character"],
    [target.pathsRemoved, "drawing"],
    [target.imagesRemoved, "image"],
    [target.annotationsRemoved, "annotation"],
  ] as const;
  const removed = parts
    .filter(([count]) => count > 0)
    .map(([count, noun]) => `${count} ${noun}${count === 1 ? "" : "s"}`);
  return removed.length > 0 ? removed.join(", ") : "nothing";
}
