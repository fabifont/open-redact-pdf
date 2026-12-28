// Written by tests/integration/sdk_types.rs from the engine's own types. Do not edit.
// UPDATE_SDK_TYPES=1 cargo test -p open-redact-pdf --test sdk_types
import type {
  DocumentSignatures,
  PageSize,
  PdfErrorDetails,
  RedactionMode,
  RedactionPlan,
  RedactionTarget,
  Remedy,
  ResourceLimits,
  SearchOptions,
  SignatureField,
  SignatureKind,
  VerificationCheck,
} from "../src/types";
import type {
  RawApplyReport,
  RawGlyph,
  RawPageText,
  RawTextItem,
  RawTextMatch,
} from "../src/wire";

export const plan = {
  "targets": [
    {
      "kind": "rect",
      "pageIndex": 1,
      "x": 1.5,
      "y": 2.5,
      "width": 2.0,
      "height": 2.0,
      "label": "[NAME]"
    },
    {
      "kind": "quad",
      "pageIndex": 1,
      "points": [
        {
          "x": 1.5,
          "y": 2.5
        },
        {
          "x": 3.5,
          "y": 2.5
        },
        {
          "x": 3.5,
          "y": 4.5
        },
        {
          "x": 1.5,
          "y": 4.5
        }
      ],
      "label": "[NAME]"
    },
    {
      "kind": "quadGroup",
      "pageIndex": 1,
      "quads": [
        [
          {
            "x": 1.5,
            "y": 2.5
          },
          {
            "x": 3.5,
            "y": 2.5
          },
          {
            "x": 3.5,
            "y": 4.5
          },
          {
            "x": 1.5,
            "y": 4.5
          }
        ]
      ],
      "label": "[NAME]"
    }
  ],
  "mode": "redact",
  "fillColor": {
    "r": 1,
    "g": 2,
    "b": 3
  },
  "overlayText": "[REDACTED]",
  "removeIntersectingAnnotations": true,
  "stripMetadata": true,
  "stripAttachments": true,
  "sanitizeHiddenOcgs": true,
  "unsupportedImageFallback": "remove",
  "allowInvalidatingSignatures": true,
  "minGlyphOverlap": 0.2,
  "stripNavigation": true
} satisfies Required<RedactionPlan>;

export const targets = {
  "quad": {
    "kind": "quad",
    "label": "[NAME]",
    "pageIndex": 1,
    "points": [
      {
        "x": 1.5,
        "y": 2.5
      },
      {
        "x": 3.5,
        "y": 2.5
      },
      {
        "x": 3.5,
        "y": 4.5
      },
      {
        "x": 1.5,
        "y": 4.5
      }
    ]
  },
  "quadGroup": {
    "kind": "quadGroup",
    "label": "[NAME]",
    "pageIndex": 1,
    "quads": [
      [
        {
          "x": 1.5,
          "y": 2.5
        },
        {
          "x": 3.5,
          "y": 2.5
        },
        {
          "x": 3.5,
          "y": 4.5
        },
        {
          "x": 1.5,
          "y": 4.5
        }
      ]
    ]
  },
  "rect": {
    "height": 2.0,
    "kind": "rect",
    "label": "[NAME]",
    "pageIndex": 1,
    "width": 2.0,
    "x": 1.5,
    "y": 2.5
  }
} satisfies { [K in RedactionTarget["kind"]]: Required<Extract<RedactionTarget, { kind: K }>> };

export const searchOptions = {
  "wordBoundary": true
} satisfies Required<SearchOptions>;

export const limits = {
  "memory": 1,
  "fileBytes": 2,
  "objects": 3,
  "xrefRows": 4,
  "decodedBytes": 5,
  "imageBytes": 6,
  "operators": 7,
  "pathSegments": 8,
  "glyphs": 9,
  "formDraws": 10,
  "fontEntries": 11,
  "steps": 12,
  "pageSteps": 13
} satisfies Required<ResourceLimits>;

export const report = {
  "pages_touched": 1,
  "text_glyphs_removed": 2,
  "path_paints_removed": 3,
  "image_draws_removed": 4,
  "image_draws_masked": 5,
  "image_draws_removed_unsupported": 6,
  "annotations_removed": 7,
  "form_xobjects_rewritten": 8,
  "overlay_labels_applied": 9,
  "overlay_labels_clipped": [
    {
      "page_index": 1,
      "target_index": 2
    }
  ],
  "signatures_removed": [
    {
      "field_name": "Signature1",
      "kind": "approval",
      "sub_filter": "adbe.pkcs7.detached",
      "widgets_removed": 1
    }
  ],
  "targets": [
    {
      "plan_index": 0,
      "glyphs_removed": 1,
      "removed_text": "Nora",
      "paths_removed": 2,
      "images_removed": 3,
      "annotations_removed": 4
    }
  ],
  "warnings": [
    "a warning"
  ]
} satisfies Required<RawApplyReport>;

export const errors = {
  "corrupt": {
    "kind": "corrupt",
    "message": "corrupt pdf: reason"
  },
  "invalidInput": {
    "kind": "invalidInput",
    "message": "reason"
  },
  "invalidPageIndex": {
    "kind": "invalidPageIndex",
    "message": "invalid page index: 7",
    "pageIndex": 7
  },
  "invalidPassword": {
    "kind": "invalidPassword",
    "message": "invalid password: the supplied password does not authenticate as the user or owner password for this document"
  },
  "limitExceeded": {
    "allowed": 1000,
    "kind": "limitExceeded",
    "limit": "glyphs",
    "message": "resource limit exceeded: more than 1000 glyphs on a page (glyphs)"
  },
  "missingObject": {
    "kind": "missingObject",
    "message": "missing object: 4 0"
  },
  "parse": {
    "kind": "parse",
    "message": "parse error: reason"
  },
  "unsupported": {
    "feature": "documents with /OCProperties /D /BaseState /OFF are not supported",
    "kind": "unsupported",
    "message": "unsupported feature: documents with /OCProperties /D /BaseState /OFF are not supported",
    "remedy": "sanitizeHiddenOcgs"
  },
  "unsupportedOption": {
    "kind": "unsupportedOption",
    "message": "unsupported option: reason"
  },
  "verificationFailed": {
    "area": {
      "height": 21.0,
      "width": 20.0,
      "x": 200.0,
      "y": 20.0
    },
    "check": "residue",
    "kind": "verificationFailed",
    "message": "verification failed (residue): page 1: reason (from 200, 20 to 220, 41)",
    "pageIndex": 1,
    "reason": "reason"
  }
} satisfies { [K in PdfErrorDetails["kind"]]: Required<Extract<PdfErrorDetails, { kind: K }>> };

export const pageSize = {
  "width": 1.5,
  "height": 2.5
} satisfies Required<PageSize>;

export const pageText = {
  "page_index": 1,
  "text": "Nora",
  "items": []
} satisfies Required<RawPageText>;

export const textItem = {
  "text": "Nora",
  "bbox": {
    "x": 1.5,
    "y": 2.5,
    "width": 2.0,
    "height": 2.0
  },
  "quad": {
    "points": [
      {
        "x": 1.5,
        "y": 2.5
      },
      {
        "x": 3.5,
        "y": 2.5
      },
      {
        "x": 3.5,
        "y": 4.5
      },
      {
        "x": 1.5,
        "y": 4.5
      }
    ]
  },
  "byte_start": 0,
  "byte_end": 4
} satisfies Required<RawTextItem>;

export const glyph = {
  "text": "N",
  "bbox": {
    "x": 1.5,
    "y": 2.5,
    "width": 2.0,
    "height": 2.0
  },
  "quad": {
    "points": [
      {
        "x": 1.5,
        "y": 2.5
      },
      {
        "x": 3.5,
        "y": 2.5
      },
      {
        "x": 3.5,
        "y": 4.5
      },
      {
        "x": 1.5,
        "y": 4.5
      }
    ]
  },
  "visible": true,
  "widthUnits": 722.0
} satisfies Required<RawGlyph>;

export const textMatch = {
  "text": "Nora",
  "page_index": 1,
  "quads": [
    {
      "points": [
        {
          "x": 1.5,
          "y": 2.5
        },
        {
          "x": 3.5,
          "y": 2.5
        },
        {
          "x": 3.5,
          "y": 4.5
        },
        {
          "x": 1.5,
          "y": 4.5
        }
      ]
    }
  ]
} satisfies Required<RawTextMatch>;

export const signatures = {
  "signedCount": 1,
  "unsignedFieldCount": 0,
  "fields": [],
  "sigFlags": 3,
  "hasPermsDocMdp": false,
  "hasPermsUr3": false,
  "hasDss": false,
  "hasXfa": false
} satisfies Required<DocumentSignatures>;

export const signatureField = {
  "name": "Signature1",
  "signed": true,
  "kind": "approval",
  "subFilter": "adbe.pkcs7.detached",
  "docMdpPermissions": 2,
  "pageIndex": 0,
  "bbox": {
    "x": 1.5,
    "y": 2.5,
    "width": 2.0,
    "height": 2.0
  }
} satisfies Required<SignatureField>;

export const modes = {
  "erase": true,
  "redact": true,
  "strip": true
} satisfies Record<RedactionMode, true>;

export const imageFallbacks = {
  "error": true,
  "remove": true
} satisfies Record<NonNullable<RedactionPlan["unsupportedImageFallback"]>, true>;

export const signatureKinds = {
  "approval": true,
  "certification": true,
  "docTimeStamp": true,
  "placeholder": true,
  "unsigned": true,
  "usageRights": true
} satisfies Record<SignatureKind, true>;

export const remedies = {
  "allowInvalidatingSignatures": true,
  "sanitizeHiddenOcgs": true,
  "unsupportedImageFallback": true
} satisfies Record<Remedy, true>;

export const verificationChecks = {
  "emptiness": true,
  "layers": true,
  "ledger": true,
  "mark": true,
  "references": true,
  "residue": true,
  "stillness": true
} satisfies Record<VerificationCheck, true>;
