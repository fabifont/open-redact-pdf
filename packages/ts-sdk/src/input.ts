import { PdfInputError } from "./errors.js";
import type { RedactionPlan, RedactionTarget, SearchOptions } from "./types.js";

// The engine passes over names it does not know, and a misspelled
// `stripAttachments` would leave the attachments in the file without a word.
// The types below keep these lists complete.
type NamesOf<T> = Record<keyof T, true>;

const planNames: NamesOf<RedactionPlan> = {
  targets: true,
  mode: true,
  fillColor: true,
  overlayText: true,
  removeIntersectingAnnotations: true,
  stripMetadata: true,
  stripAttachments: true,
  stripNavigation: true,
  minGlyphOverlap: true,
  sanitizeHiddenOcgs: true,
  unsupportedImageFallback: true,
  allowInvalidatingSignatures: true,
};
const colorNames: NamesOf<NonNullable<RedactionPlan["fillColor"]>> = { r: true, g: true, b: true };
const targetNames: {
  [K in RedactionTarget["kind"]]: NamesOf<Extract<RedactionTarget, { kind: K }>>;
} = {
  rect: { kind: true, pageIndex: true, x: true, y: true, width: true, height: true, label: true },
  quad: { kind: true, pageIndex: true, points: true, label: true },
  quadGroup: { kind: true, pageIndex: true, quads: true, label: true },
};
const searchNames: NamesOf<SearchOptions> = { wordBoundary: true };

function refuse(reason: string): never {
  throw new PdfInputError({ kind: "invalidInput", message: `invalid input: ${reason}` });
}

/** Everything else that can be wrong with a value the engine finds itself. */
function checkNames(value: unknown, names: object, what: string): void {
  if (typeof value !== "object" || value === null) return;
  const unknown = Object.keys(value).find((name) => !Object.hasOwn(names, name));
  if (unknown !== undefined) refuse(`${what} has no \`${unknown}\``);
}

export function checkPlan(plan: RedactionPlan): void {
  checkNames(plan, planNames, "a redaction plan");
  checkNames(plan?.fillColor, colorNames, "a fill colour");
  if (!Array.isArray(plan?.targets)) return;
  for (const [index, target] of plan.targets.entries()) {
    const kind = target?.kind;
    if (Object.hasOwn(targetNames, kind)) {
      checkNames(target, targetNames[kind], `target ${index}, a ${kind},`);
    }
  }
}

export function checkSearchOptions(options: SearchOptions | undefined): void {
  checkNames(options, searchNames, "a search");
}

/** WebAssembly makes a whole number of anything: 0 of `undefined`, `NaN` and 2^32. */
export function checkPageIndex(pageIndex: number): void {
  if (!Number.isInteger(pageIndex) || pageIndex < 0 || pageIndex >= 2 ** 32) {
    const given = typeof pageIndex === "string" ? JSON.stringify(pageIndex) : String(pageIndex);
    refuse(`a page index is a whole number from 0 to 2^32 - 1, not ${given}`);
  }
}
