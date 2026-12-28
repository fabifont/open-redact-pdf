# Security and Correctness Model

## 1. Core security principle

A visible black rectangle is not a redaction unless the underlying content is removed or neutralized at the byte level.

## 2. What this engine guarantees

- Targeted text bytes are physically removed from or replaced in the content stream
- In **Redact** mode: kern compensation preserves layout, and an overlay covers the resulting gap
- In **Strip/Erase** modes: bytes are removed without overlay
- Text and vector content inside a Form XObject that intersects a target is redacted through a copy for the one placement that was targeted, so other placements and pages are unaffected; nested Forms recurse up to `MAX_FORM_REDACTION_DEPTH = 16`, after which apply fails explicitly
- What an apply took away is not left behind as an object: an original image with its soft mask, a rewritten Form, a replaced content stream, a removed annotation with its form field and value. One that a page still draws at a place that was not redacted stays, and the report says so
- An overlay label, when the plan sets one, is stamped only after the targeted content is removed, clipped and oriented inside a concrete target quad, and its text is never derived from the removed content
- Metadata and attachments can be stripped
- Output is a single-revision PDF — no old content is accessible via a `Prev` chain
- `FileAttachment` annotations are always removed regardless of their position
- The output of every apply is checked before it is returned, by a second walk over the page with a graphics state of its own. It shares the parser, the tokenizer, the font tables and the rule for which glyph a target takes with the steps it checks, and a fault there is not found. It looks at text that is left, its place, what lies under a target, the mark, references, originals left in the file, and copies of removed text. What is wrong fails the apply with `VerificationFailed` (see `09-redaction-pipeline.md` §9b)
- A document carrying a digital signature that still protects bytes is refused before any mutation, so no apply silently emits a file whose signature markers survive a rewrite that destroyed what they cover
- Under `allow_invalidating_signatures`, every structure listed in `ApplyReport.signatures_removed` is verified absent from `file.objects` before the apply returns. A signature the strip could not fully remove fails the apply naming the surviving object, rather than reporting a removal that did not happen

## 3. What this engine does NOT guarantee

- Complete redaction of all copies of targeted content (text may appear in bookmarks, outlines, or destinations not parsed by this engine)
- Redaction of content in unsupported font encodings, which is refused rather than partially applied
- Image redaction inside a Form XObject: an intersecting inner image is rejected explicitly because nested-resource copy-on-write masking/removal is not implemented
- Protection against PDF recovery or forensics on the original file

### Digital signatures survive nothing

A full-save rewrite invalidates **every** signature in the document, unconditionally, for every `/SubFilter`, whether or not anything was redacted. This is not a gap to be closed later: it is what a full-save writer is.

Three independent mechanisms each destroy a signature on their own, so closing any one of them changes nothing:

- **Offsets move.** A `/ByteRange` names absolute file offsets. The writer re-emits every object in `BTreeMap` order with fresh offsets, so the spans stop describing the file they live in.
- **The gap width changes.** `PdfString` (`types.rs`) carries no hex flag and `serialize_string` always emits `(...)` with octal escapes, so a hex `/Contents` token is re-emitted as a literal string of a different length. The gap the `/ByteRange` brackets is therefore wrong independently of the offsets. See `13-limitations.md`.
- **Revisions are flattened.** `/Prev` and `/XRefStm` are always stripped, which is a security requirement in its own right (§9). Objects that a later revision deleted or replaced are not loaded, so they are not in the output either. The signed byte image of an incrementally-signed document ceases to exist as a consequence.

Preserving a signature would need an incremental-update writer that appends a revision and touches nothing before it, which is the opposite of the leak-prevention property this writer exists to provide. There is no reconciliation, only a choice, and the engine makes the caller make it: refuse by default, or remove under `allow_invalidating_signatures`.

`save()` is the one hole left open on purpose. It is permitted on a signed document and invalidates it exactly as an apply would, with no plan to opt into and no report to warn through. Refusing there would make the engine unable to round-trip a signed document for inspection and would break the save-before / save-after byte-identity idiom the refusal tests rest on. `signatures()` is the documented pre-check; `signed_document_save_without_a_plan_is_permitted` locks the behaviour so a future change to it is deliberate.

Two further limits of the policy:

- Signature *validity* is never assessed. A document this engine calls signed is one whose structure says so. Nothing verifies a digest, a certificate chain, or a revocation status, and nothing is planned to.
- An `/AcroForm /XFA` document carrying a signature is refused even under the opt-in, because XFA keeps form and signature state in XML this engine does not rewrite. Stripping its field tree would emit a document still presenting as signed at the XFA layer.

## 4. Defensive design choices

- **Operator whitelist**: unknown operators on redacted pages cause hard errors rather than silently passing through
- **Explicit unsupported errors**: unsupported stream filters or predictors, nested object streams (`parser.rs`), text in a composite font whose encoding is not `Identity-H`, a horizontal embedded CMap or one of the four Unicode-keyed CJK CMaps, text in a Type3 font, text in a font whose advance widths cannot be known (an embedded program or an unknown font without `/Widths`, a null or non-numeric element, a code the standard font has no glyph for), over-depth Form recursion, Form-contained images that intersect targets, and documents that hide Optional Content all fail explicitly. The last of these fails explicitly unless the caller opts in with `sanitizeHiddenOcgs`, which takes the hidden content out instead of refusing the document. Encrypted documents are decrypted at parse time for the handlers listed in §6 and rejected explicitly otherwise; supported text/vector Form content is redacted via per-page copy-on-write
- **One budget**: everything whose size or number the file controls is charged to `ResourceLimits` before it is made: memory, decoded bytes, objects, operators, glyphs, path segments, Form draws, entries of font tables, and steps of work, which bound the time. Passing a limit is `LimitExceeded` and names it. See §9 of `03-parsing-model.md`
- **Nesting limit**: arrays and dictionaries nest at most `MAX_NESTING_DEPTH = 256` deep, in objects and in page content
- **Numbers**: a number with an exponent, an infinity or a `nan` is refused when the document is opened. Ghostscript reads `1e2` as 100, poppler and pdf.js as 1 followed by junk, so a target drawn in one viewer would miss the text where another one, or the engine, puts it
- **Page tree depth limit**: `MAX_PAGE_TREE_DEPTH = 64` prevents stack overflow from malformed trees
- **Field tree depth limit**: `MAX_FIELD_TREE_DEPTH = 64` bounds the signature scan's `/Kids` recursion the same way
- **Cycle detection**: applied in page tree traversal, `Prev` chain following, reachable-ref collection, and the signature field tree
- **Conservative annotation removal**: annotations without a `Rect` are removed (except Links)
- **All or nothing**: `apply_redactions` works on a copy of the document and puts it in the original's place at the end, so whatever fails, and whenever, the caller's document is what it was. The gates that need only read (overlay labels, the signature scan, the image pre-flight, optional content) still run first, because they are cheap
- **A malformed form is not an empty one**: `scan_signatures` returns `Corrupt` on a `/Fields` that is not an array, a `/Kids` entry that is not a reference, a cycle, or an over-deep tree, instead of the `Ok` on an unreadable catalog that the optional-content gate returns. Reading a broken `/AcroForm` as "no signatures" is the one wrong answer that fails silently

## 5. The "fail explicitly" philosophy

Every unsupported feature returns `PdfError::Unsupported` or `PdfError::UnsupportedOption`. This is critical for redaction: silent degradation could mean unredacted content passes through to the output file without the caller being aware.

## 6. Encrypted PDFs

The Standard Security Handler is parsed and consumed at parse time so every stage downstream operates on plaintext objects. Supported configurations:

| V | R | Method | Notes |
|---|---|---|---|
| 1 | 2 | RC4-40 | Algorithm 2 + 4 |
| 2 | 3 | RC4-128 | Algorithm 2 + 5 (50-round rehash) |
| 4 | 4 | RC4-128 via `/StdCF /CFM /V2` | Algorithm 1 per-object key, no `sAlT` suffix |
| 4 | 4 | AES-128-CBC via `/StdCF /CFM /AESV2` | Algorithm 1a per-object key with `sAlT` suffix, PKCS#7-padded, 16-byte IV prepended |
| 5 | 5 | AES-256-CBC via `/StdCF /CFM /AESV3` | Plain SHA-256 verifier (Extension Level 3 form); file key is AES-256-CBC unwrapped from `/UE` / `/OE` with intermediate = `SHA-256(password || key_salt [|| user_vector])` |
| 5 | 6 | AES-256-CBC via `/StdCF /CFM /AESV3` | ISO 32000-2 iterative Algorithm 2.B hash (64-round AES-128-CBC + SHA-256/384/512 cascade); otherwise identical to R=5 |

Either the user password or the owner password authenticates. For V=1/2/4, the owner password is recovered to the user password via Algorithm 7 and the file key is always derived from the user password. For V=5, owner and user authenticate independently: the owner path's hash inputs additionally include the first 48 bytes of `/U`, so the same file key is recovered through either `/UE` (user) or `/OE` (owner).

`/Identity` crypt filters are pass-through — bytes are returned unchanged without touching the cipher.

When a V=4 document sets `/EncryptMetadata false`:

- file-key derivation appends `0xFFFFFFFF` after the `/ID[0]` bytes (Algorithm 2 step 5)
- streams with `/Type /Metadata` skip decryption so they stay readable as plaintext XMP

V=5 content decryption uses the 32-byte file key directly: there is no per-object key mixing, no `sAlT` suffix, and no `/ID[0]` input — the per-stream IV in the first 16 ciphertext bytes is the only randomness. Passwords are truncated to 127 bytes before hashing, matching the spec.

### Public-key handler (`/Filter /Adobe.PubSec`)

Authenticates with a recipient X.509 certificate (DER) plus its matching RSA private key (DER, PKCS#8). The crate's `parse_pdf_with_certificate` and `PdfDocument::open_with_certificate` entry points (`openPdfWithCertificate` in the TS SDK) take both buffers as separate `&[u8]` / `Uint8Array` arguments.

Supported configurations:

| SubFilter | V | Inner cipher | Notes |
|---|---|---|---|
| `adbe.pkcs7.s4` | 4 | AES-128-CBC (per-object via `/StdCF /CFM /AESV2`) | File key = `SHA-1(seed ‖ all_recipient_blobs ‖ perms)[..16]` |
| `adbe.pkcs7.s5` | 5 | AES-256-CBC via `/CFM /AESV3` | File key = `SHA-256(seed ‖ all_recipient_blobs ‖ perms)[..32]` |

Unwrap procedure:

1. Locate `/Recipients` — top-level array for V=4, inside the active `/CF` crypt filter (named by `/StmF`) for V=5.
2. Each recipient blob is a CMS `ContentInfo` (`id-envelopedData`) wrapping an `EnvelopedData` whose `recipientInfos` are `KeyTransRecipientInfo` entries.
3. Match the recipient by `RecipientIdentifier` against the caller's certificate: `IssuerAndSerialNumber` (issuer DN + serial number equality) or `SubjectKeyIdentifier` (octet-string equality against the cert's `subjectKeyIdentifier` extension, when present).
4. RSA-decrypt the matched `encryptedKey` with the caller's private key. Algorithm OID `1.2.840.113549.1.1.1` selects PKCS1v15; `1.2.840.113549.1.1.7` selects OAEP.
5. The recovered value is the CMS content-encryption key (CEK). Use the CEK to AES-CBC decrypt the inner `encryptedContent` (IV is embedded in the algorithm parameters, not prepended). Strip PKCS#7 padding.
6. The plaintext is `seed (20 bytes) || perms (4 bytes)`.
7. Concatenate every recipient blob's raw DER bytes, in array order, into `recipients_buffer`.
8. Hash `seed || recipients_buffer || perms` with SHA-1 (s4) or SHA-256 (s5); truncate to 16 or 32 bytes for the file key.
9. The rest of the per-object decryption pipeline is identical to the Standard handler with the same V/R combination.

Unsupported PubSec features (rejected with `PdfError::Unsupported`):

- `adbe.pkcs7.s3` (V=1 RC4-40)
- `KeyAgreeRecipientInfo` (ECDH-based recipients)
- Non-AES-CBC inner content ciphers
- Non-RSA key-encryption algorithms

The SDK never persists, stores, or transmits the certificate or private key buffers; they are passed through to the unwrap path and dropped on completion.

Unsupported encryption configurations (`adbe.pkcs7.s3`, key-agreement recipients, `/CFM` methods other than `/V2`, `/AESV2`, and `/AESV3`) fail explicitly with `PdfError::Unsupported`. Wrong passwords or unrelated certificates fail with `PdfError::InvalidPassword`.

Writing encrypted PDFs is out of scope: the save path always emits a plaintext, deterministic full-save rewrite.

## 7. Known security-relevant limitations

- **Image redaction inside Form XObjects is unsupported**: nested Form resources do not yet have the copy-on-write path needed to mask pixels or remove the referenced image stream. Any intersecting inner Image `Do` therefore returns `PdfError::Unsupported`; the engine does not return a visually redacted file with recoverable original raster bytes
- **Image counters are page-level**: `image_draws_removed`, `image_draws_masked`, and `image_draws_removed_unsupported` describe successful page-level work. Form-contained image intersections return an error, so no successful report silently omits that work
- **Glyph selection depends on the selection quad**: a target over nothing but the outer twentieth of a glyph's advance, or over the tips that stick out of the quad, does not remove it. With `minGlyphOverlap` above 0, a letter that is only touched from above or below and covered less than that stays too; punctuation and signs do not, unless the font's character map calls them letters
- **Glyph names outside the Adobe Glyph List subset**: a `/Differences` entry naming a glyph that neither the in-tree AGL subset nor the rules of the glyph list (`uni0414`, `f_i`) explain decodes to `U+FFFD`, so that character cannot be found by text search. Geometry-based targeting still covers it
- **Text in invisible mode (`Tr=3`)**: included in glyphs for redaction but excluded from search results — this is correct behavior, since you must be able to redact what you cannot see
- **`save()` invalidates signatures silently**: it is permitted on a signed document, carries no report, and emits a file whose `/ByteRange` spans no longer describe it. Call `signatures()` first; see §3
- **The signature strip can fail**: `verify_signatures_removed` runs after the unlink-and-sweep, and a reference from a structure this engine does not rewrite (a tagged document's `/StructTreeRoot` reaching a widget through an `/OBJR` is the ordinary case) keeps the signature alive and fails the apply. That is the safe direction, a refusal rather than a false report.
- **Signature detection is structural, never cryptographic**: no digest is checked, no certificate chain is built, and no revocation status is consulted. `signed` means the document's structure claims coverage, which is all a full-save writer needs to know and all the engine ever asks

## 8. Why it was coded this way

- **Whitelist over blacklist**: an unknown operator might carry redactable content; passing it through blindly is unsafe
- **Fail-explicit over fail-soft**: for a redaction tool, silent failure is a security vulnerability, not a graceful degradation
- **Conservative annotation removal**: an annotation without geometric overlap may still contain sensitive information in its metadata

## 9. What would break

| Change | Consequence |
|---|---|
| Switching to an operator blacklist | Unknown operators pass through; potential data leak |
| Rewriting a shared Form XObject in place, or once for all its placements | Every other place that draws the same Form loses the content too, or keeps the targeted text |
| Not recursing into a redacted Form's own Form invocations | Content nested one level deeper escapes redaction |
| Not stripping `Prev` from saved files | Entire pre-redaction document accessible via `Prev` chain |
| Not removing `FileAttachment` annotations | Attached files survive redaction intact |
| Letting a signed document through without refusing or stripping | Output carries signature markers over content they no longer describe: the file presents as signed, the signer's certificate chain and name ship inside it, and a reader reports tampering rather than absence |
| Deleting a signature's `/V` while leaving the field, or unlinking the field without sweeping the objects | The PKCS#7 blob stays in the saved bytes, because the writer emits every entry of `file.objects` with no reachability filter |
| Reporting `signatures_removed` without verifying the objects are gone | A caller told the certificate was destroyed stops looking for it, while it is still in the file |
| Refusing on `/SigFlags`, or on an unsigned `/FT /Sig` field | Every ordinary e-signature template is rejected, callers set `allowInvalidatingSignatures` unconditionally, and the option stops meaning anything |
