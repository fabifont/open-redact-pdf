import type { PdfErrorDetails, PdfErrorKind, Remedy, VerificationCheck } from "./types.js";

type Details<K extends PdfErrorKind> = Extract<PdfErrorDetails, { kind: K }>;

/**
 * What every function of this package throws when the engine refuses.
 *
 * Branch on `instanceof` or on {@link PdfError.kind}; `message` is for people
 * and can change with any release. The document of the handle is what it was
 * before the call.
 *
 * An error that crosses `postMessage` keeps only its message. Post
 * `error.toJSON()` from a worker instead.
 */
export class PdfError<K extends PdfErrorKind = PdfErrorKind> extends Error {
  readonly #details: Details<K>;

  constructor(details: Details<K>) {
    super(details.message);
    this.name = "PdfError";
    this.#details = details;
  }

  get kind(): K {
    return this.#details.kind as K;
  }

  /** The error as plain data, with the fields of its kind. */
  toJSON(): Details<K> {
    return { ...this.#details };
  }
}

/** The bytes are no PDF, or a part of it cannot be read. Never about the plan. */
export class PdfParseError extends PdfError<"parse"> {
  override name = "PdfParseError";
}

/** The file contradicts itself. */
export class PdfCorruptError extends PdfError<"corrupt"> {
  override name = "PdfCorruptError";
}

/** The file, or the place a target covers, needs something the engine does not do. */
export class PdfUnsupportedError extends PdfError<"unsupported"> {
  override name = "PdfUnsupportedError";
  /** What is not supported, in words. */
  readonly feature: string;
  /**
   * The plan option that lets the apply go ahead. Each removes more than was
   * asked for, so offer it, and do not set it by yourself. Absent when no
   * option is known to help.
   */
  readonly remedy: Remedy | undefined;

  constructor(details: Details<"unsupported">) {
    super(details);
    this.feature = details.feature;
    this.remedy = details.remedy;
  }
}

/** The document has no page with this index. */
export class PdfPageIndexError extends PdfError<"invalidPageIndex"> {
  override name = "PdfPageIndexError";
  readonly pageIndex: number;

  constructor(details: Details<"invalidPageIndex">) {
    super(details);
    this.pageIndex = details.pageIndex;
  }
}

/** The file refers to something it does not contain. */
export class PdfMissingObjectError extends PdfError<"missingObject"> {
  override name = "PdfMissingObjectError";
}

/** A value in the plan, or a search pattern, that cannot be used. */
export class PdfOptionError extends PdfError<"unsupportedOption"> {
  override name = "PdfOptionError";
}

/** The password or certificate does not open the document. */
export class PdfPasswordError extends PdfError<"invalidPassword"> {
  override name = "PdfPasswordError";
}

/**
 * The engine found its own result wrong and dropped it.
 *
 * For the check `"residue"` with an `area`, a comment or form field at that
 * place says the removed text: offer to redact it as well, with a target
 * `{ kind: "rect", pageIndex: error.pageIndex, ...error.area }`. Otherwise it
 * is a fault of the engine, or a file it does not get right.
 */
export class PdfVerificationError extends PdfError<"verificationFailed"> {
  override name = "PdfVerificationError";
  readonly check: VerificationCheck;
  /** Absent when it is not about one page. */
  readonly pageIndex: number | undefined;
  /** One of a fixed set of sentences, which never quote the document. */
  readonly reason: string;
  /** Where on the page, in page space. */
  readonly area: Details<"verificationFailed">["area"];

  constructor(details: Details<"verificationFailed">) {
    super(details);
    this.check = details.check;
    this.pageIndex = details.pageIndex;
    this.reason = details.reason;
    this.area = details.area;
  }
}

/** The document asks for more memory or work than the limits allow. */
export class PdfLimitError extends PdfError<"limitExceeded"> {
  override name = "PdfLimitError";
  /** The name of the limit, such as `"glyphs"`. */
  readonly limit: string;
  readonly allowed: number;

  constructor(details: Details<"limitExceeded">) {
    super(details);
    this.limit = details.limit;
    this.allowed = details.allowed;
  }
}

/**
 * The plan, the options or a page index are not of the expected shape. Also for
 * a name that does not exist, such as `stripAttachment`.
 */
export class PdfInputError extends PdfError<"invalidInput"> {
  override name = "PdfInputError";
}

const classes: { [K in PdfErrorKind]: new (details: Details<K>) => PdfError<K> } = {
  parse: PdfParseError,
  corrupt: PdfCorruptError,
  unsupported: PdfUnsupportedError,
  invalidPageIndex: PdfPageIndexError,
  missingObject: PdfMissingObjectError,
  unsupportedOption: PdfOptionError,
  invalidPassword: PdfPasswordError,
  verificationFailed: PdfVerificationError,
  limitExceeded: PdfLimitError,
  invalidInput: PdfInputError,
};

/**
 * Makes an error of what the wasm module threw. What the engine did not throw,
 * such as a `WebAssembly.RuntimeError`, comes back as it is.
 */
export function toPdfError(thrown: unknown): unknown {
  if (typeof thrown !== "object" || thrown === null || thrown instanceof Error) return thrown;
  const details = thrown as PdfErrorDetails;
  if (typeof details.message !== "string") return thrown;
  const PdfErrorClass = Object.hasOwn(classes, details.kind) ? classes[details.kind] : PdfError;
  return new (PdfErrorClass as new (details: PdfErrorDetails) => PdfError)(details);
}
