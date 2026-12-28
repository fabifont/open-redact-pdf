import { useRef, type ChangeEvent } from "react";
import { ZOOM_LEVELS } from "../App";

type ToolbarProps = {
  onFileChange: (event: ChangeEvent<HTMLInputElement>) => void;
  fileName: string | null;
  status: string;
  error: string | null;
  zoom: number;
  onZoomChange: (zoom: number) => void;
};

export function Toolbar({
  onFileChange,
  fileName,
  status,
  error,
  zoom,
  onZoomChange,
}: ToolbarProps) {
  const fileInputRef = useRef<HTMLInputElement | null>(null);

  return (
    <div className="toolbar">
      <span className="toolbar-title">Open Redact PDF</span>
      <button type="button" className="btn" onClick={() => fileInputRef.current?.click()}>
        Open PDF
      </button>
      <input
        ref={fileInputRef}
        type="file"
        accept="application/pdf"
        aria-label="PDF file"
        tabIndex={-1}
        className="file-input-hidden"
        onChange={onFileChange}
      />
      {fileName ? (
        <span className="toolbar-file" title={fileName}>
          {fileName}
        </span>
      ) : null}
      <div className="zoom-controls">
        <button
          type="button"
          className="btn btn-icon"
          aria-label="Zoom out"
          disabled={zoom <= ZOOM_LEVELS[0]}
          onClick={() => {
            const previous = ZOOM_LEVELS.filter((level) => level < zoom);
            if (previous.length > 0) onZoomChange(previous[previous.length - 1]);
          }}
        >
          -
        </button>
        <span className="zoom-label">{Math.round(zoom * 100)}%</span>
        <button
          type="button"
          className="btn btn-icon"
          aria-label="Zoom in"
          disabled={zoom >= ZOOM_LEVELS[ZOOM_LEVELS.length - 1]}
          onClick={() => {
            const next = ZOOM_LEVELS.filter((level) => level > zoom);
            if (next.length > 0) onZoomChange(next[0]);
          }}
        >
          +
        </button>
      </div>
      <div className="toolbar-spacer" />
      {error ? (
        <span className="toolbar-error" role="alert">
          {error}
        </span>
      ) : (
        <span className="toolbar-status" role="status">
          {status}
        </span>
      )}
    </div>
  );
}
