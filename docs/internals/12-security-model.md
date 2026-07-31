# Security and Correctness Model

## 1. Core security principle

A visible black rectangle is not a redaction unless the underlying content is removed or neutralized at the byte level.

## 2. What this engine guarantees

- Targeted text bytes are physically removed from or replaced in the content stream
- In **Redact** mode: kern compensation preserves layout, and an overlay covers the resulting gap
- In **Strip/Erase** modes: bytes are removed without overlay
- Content inside a Form XObject that intersects a target is redacted through a per-page copy of that Form, so pages sharing the original are unaffected; nested Forms recurse to `MAX_FORM_REDACTION_DEPTH = 8`
- An overlay label, when the plan sets one, is stamped only after the targeted content is removed, and its text is never derived from the removed content
- Metadata and attachments can be stripped
- Output is a single-revision PDF — no old content is accessible via a `Prev` chain
- `FileAttachment` annotations are always removed regardless of their position

## 3. What this engine does NOT guarantee

- Complete redaction of all copies of targeted content (text may appear in bookmarks, outlines, or destinations not parsed by this engine)
- Redaction of content in unsupported font encodings, which is refused rather than partially applied
- Removal of the underlying stream for an Image XObject neutralized inside a Form XObject copy: the `Do` is rewritten to `n` so the image no longer renders, but the stream is not deleted (see §7)
- Protection against PDF recovery or forensics on the original file

## 4. Defensive design choices

- **Operator whitelist**: unknown operators on redacted pages cause hard errors rather than silently passing through
- **Explicit unsupported errors**: unsupported stream filters or predictors, nested object streams (`parser.rs`), composite font encodings outside `Identity-H` and the four Unicode-keyed CJK CMaps, Type3 fonts, and documents with off-by-default Optional Content Groups all fail explicitly. The last of these fails explicitly unless the caller opts in with `sanitizeHiddenOcgs`, which strips the hidden runs instead of refusing the document. Encrypted documents are decrypted at parse time for the handlers listed in §6 and rejected explicitly otherwise; Form XObjects that intersect targets are redacted via per-page copy-on-write rather than rejected
- **Decompression bomb protection**: 256 MiB limit on decoded stream size
- **Page tree depth limit**: `MAX_PAGE_TREE_DEPTH = 64` prevents stack overflow from malformed trees
- **Cycle detection**: applied in page tree traversal, `Prev` chain following, and reachable-ref collection
- **Conservative annotation removal**: annotations without a `Rect` are removed (except Links)

## 5. The "fail explicitly" philosophy

Every unsupported feature returns `PdfError::Unsupported` or `PdfError::UnsupportedOption`. The engine never silently degrades, with the exception of the gaps §7 lists, chiefly image work inside a Form XObject copy, which is neither counted nor warned about and leaves the image stream in the output. This is critical for redaction: silent degradation could mean unredacted content passes through to the output file without the caller being aware.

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

- **Image streams neutralized inside a Form XObject copy are retained**: when the redaction pipeline rewrites a Form's content stream, an intersecting Image `Do` inside it becomes `n`, but `redact_form_xobject` discards the returned `neutralized_names`, so the page path's `remove_neutralized_xobjects` never runs for it and the Form copy's `Resources.XObject` still names the image. The image stops rendering, and its raster bytes, including the targeted region, remain in the saved file and are recoverable by anything that walks the object graph. The page-level path does delete the stream. This is the most serious open gap on this page
- **Image work inside Form XObjects is not reported**: the same path updates none of the `image_draws_*` counters and pushes no warning, so `ApplyReport` accounts only for page-level image work and cannot be read as a complete inventory
- **Quad intersection uses AABB approximation**: for rotated quads, narrow slivers may be missed
- **Glyph names outside the Adobe Glyph List subset**: a `/Differences` entry naming a glyph the in-tree AGL subset does not carry decodes to `U+FFFD`, so that character cannot be found by text search. Geometry-based targeting still covers it
- **Text in invisible mode (`Tr=3`)**: included in glyphs for redaction but excluded from search results — this is correct behavior, since you must be able to redact what you cannot see

## 8. Why it was coded this way

- **Whitelist over blacklist**: an unknown operator might carry redactable content; passing it through blindly is unsafe
- **Fail-explicit over fail-soft**: for a redaction tool, silent failure is a security vulnerability, not a graceful degradation
- **Conservative annotation removal**: an annotation without geometric overlap may still contain sensitive information in its metadata

## 9. What would break

| Change | Consequence |
|---|---|
| Switching to an operator blacklist | Unknown operators pass through; potential data leak |
| Rewriting a shared Form XObject in place instead of copying it per page | Every other page that invokes the same Form loses the content too |
| Not recursing into a redacted Form's own Form invocations | Content nested one level deeper escapes redaction |
| Not stripping `Prev` from saved files | Entire pre-redaction document accessible via `Prev` chain |
| Not removing `FileAttachment` annotations | Attached files survive redaction intact |
