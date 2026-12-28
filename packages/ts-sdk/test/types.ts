// Checked by tsc, never run. engine-samples.ts holds the engine's side.
import type { ApplyReport, RedactionPlan } from "../src/types";
import type { RawApplyReport } from "../src/wire";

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
