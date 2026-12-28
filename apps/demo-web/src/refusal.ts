import { PdfError, type RectTarget, type Remedy } from "@fabifont/open-redact-pdf";

/** What went wrong, in words for the person in front of the page. */
export type Refusal = {
  text: string;
  /** The engine's own sentence, for whoever wants to know more. */
  detail: string | null;
  /** A target that would complete the plan. */
  place: RectTarget | null;
};

/** The setting of the sidebar that lifts a refusal, by its label there. */
export const remedyLabels: Record<Remedy, string> = {
  allowInvalidatingSignatures: "Allow invalidating signatures (removes them)",
  sanitizeHiddenOcgs: "Strip hidden Optional Content Groups",
  unsupportedImageFallback: "Remove unsupported images instead of failing",
};

const remedyReasons: Record<Remedy, string> = {
  allowInvalidatingSignatures:
    "This document is digitally signed, and no signature survives a redaction.",
  sanitizeHiddenOcgs:
    "This document has hidden layers. They can hold text you do not see and cannot mark.",
  unsupportedImageFallback:
    "A box covers a part of an image in a format that cannot be changed in part.",
};

export const stripNavigationLabel = "Remove bookmarks and names of link targets";

/**
 * A sentence of the engine for the page. It counts pages and targets from 0
 * and names plan options, where people count from 1 and see settings.
 */
export function inPlainWords(message: string): string {
  const named = message.replace("set stripNavigation", `tick "${stripNavigationLabel}"`);
  return named.replace(
    /\b(page|target) (\d+)/g,
    (_, noun: string, index: string) => `${noun === "target" ? "box" : noun} ${Number(index) + 1}`
  );
}

export function explain(caught: unknown): Refusal {
  const message = caught instanceof Error ? caught.message : String(caught);
  if (!(caught instanceof PdfError)) {
    if (caught instanceof WebAssembly.RuntimeError) {
      return {
        text: "The engine stopped, most likely because the document needs more memory than a tab has. Reload this page before you go on.",
        detail: message,
        place: null,
      };
    }
    return { text: message, detail: null, place: null };
  }

  const say = (text: string, place: RectTarget | null = null): Refusal => ({
    text,
    detail: inPlainWords(message),
    place,
  });
  const details = caught.toJSON();
  switch (details.kind) {
    case "parse":
    case "corrupt":
    case "missingObject":
      return say("This file is damaged, or it is not a PDF.");
    case "invalidPassword":
      return say("The password does not open this document.");
    case "unsupported":
      return details.remedy
        ? say(
            `${remedyReasons[details.remedy]} To go ahead, tick "${remedyLabels[details.remedy]}".`
          )
        : say("This needs something the engine cannot do, so it does nothing.");
    case "verificationFailed": {
      const { area, check, pageIndex } = details;
      if (check === "residue" && area && pageIndex !== undefined) {
        return say(
          `A comment or form field on page ${pageIndex + 1} says the removed text as well. It is marked in red there. Nothing was changed yet.`,
          { kind: "rect", pageIndex, ...area }
        );
      }
      return say(
        "The engine checked its own result, found it wrong and dropped it. The document is unchanged. Try other boxes, and please report the file if you can share it."
      );
    }
    case "limitExceeded":
      return say("This document is too large or too complex to be redacted in a browser.");
    default:
      return say("These settings do not work for this document.");
  }
}
