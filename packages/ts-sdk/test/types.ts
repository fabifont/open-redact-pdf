// Checked by tsc, never run. engine-samples.ts holds the engine's side.
import type { ApplyReport, Glyph, PageText, RedactionPlan, TextMatch } from "../src/types";
import type { RawApplyReport, RawGlyph, RawPageText, RawQuad, RawTextMatch } from "../src/wire";

type Assert<T extends true> = T;

/** Only the targets are required: `sdk_types.rs` says the same of the engine. */
export const smallestPlan: RedactionPlan = { targets: [] };

/** A bundle older than a report field still gives a report. */
export type AddedFieldsStayOptional = Assert<
  Omit<RawApplyReport, "signatures_removed" | "targets"> extends RawApplyReport ? true : false
>;

/** A caller of the SDK never has to ask whether a list of the report is there. */
export type ReportIsComplete = Assert<
  undefined extends ApplyReport[keyof ApplyReport] ? false : true
>;

/** `form_xobjects_rewritten` and `formXObjectsRewritten` are one name here. */
type Plain<S extends string> = S extends `${infer Head}_${infer Tail}`
  ? `${Lowercase<Head>}${Plain<Tail>}`
  : Lowercase<S>;

/** Every name of a type at any depth, without how it is spelled. */
type Names<T> = T extends RawQuad
  ? "quad"
  : T extends readonly (infer Entry)[]
    ? Names<Entry>[]
    : T extends object
      ? { [K in keyof T & string as Plain<K>]-?: Names<NonNullable<T[K]>> }
      : "value";

type SameNames<A, B> = [Names<A>, Names<B>] extends [Names<B>, Names<A>] ? true : false;

/**
 * The samples of the engine are checked against the wire's types. These check
 * those against the types a caller sees, so that a field cannot be dropped in
 * between.
 */
export type NothingIsDropped = [
  Assert<SameNames<RawApplyReport, ApplyReport>>,
  Assert<SameNames<RawPageText, PageText>>,
  Assert<SameNames<RawGlyph, Glyph>>,
  Assert<SameNames<RawTextMatch, TextMatch>>,
];
