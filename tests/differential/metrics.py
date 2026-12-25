"""Order-insensitive text metrics shared by every differential gate.

pdftotext reorders lines on dense pages, so every metric here is a bag or
set statistic. Never diff sequences against the oracle.
"""

import unicodedata

# U+FFFD REPLACEMENT CHARACTER, written as an escape so that an encoding
# mishap on this file cannot silently redefine what the gate counts.
REPLACEMENT_CHARACTER = "\ufffd"


def normalize(text):
    return unicodedata.normalize("NFKC", text)


def fold_query(text):
    """Fold text the way the engine's search index folds it.

    Mirrors `normalize_search_text` in `crates/pdf_text/src/search.rs`: runs of
    whitespace collapse to a single U+0020, every other character goes
    through per-character lowercasing, and the result is stripped.

    Deliberately not `normalize`, which applies NFKC that the engine does
    not: folding an oracle word with NFKC would paper over exactly the
    ligature divergence gate F exists to surface. Deliberately not
    `str.casefold` either, which maps U+00DF to "ss" while Rust's
    `char::to_lowercase` leaves it alone.
    """
    folded = []
    previous_was_whitespace = False
    for character in text:
        if character.isspace():
            if not previous_was_whitespace:
                folded.append(" ")
                previous_was_whitespace = True
        else:
            folded.append(character.lower())
            previous_was_whitespace = False
    return "".join(folded).strip()


def tokenize(text):
    return normalize(text).split()


def mean_len(tokens):
    if not tokens:
        return 0.0
    return sum(len(token) for token in tokens) / len(tokens)


def glued_rate(tokens, n=15):
    if not tokens:
        return 0.0
    return sum(1 for token in tokens if len(token) > n) / len(tokens)


def jaccard(orp_tokens, oracle_tokens):
    left, right = set(orp_tokens), set(oracle_tokens)
    if not left and not right:
        return 1.0
    union = left | right
    if not union:
        return 1.0
    return len(left & right) / len(union)


def recall(orp_tokens, oracle_tokens):
    oracle = set(oracle_tokens)
    if not oracle:
        return 1.0
    return len(set(orp_tokens) & oracle) / len(oracle)


def _nonspace(text):
    return "".join(character for character in normalize(text) if not character.isspace())


def nonspace_ratio(orp_text, oracle_text):
    oracle = _nonspace(oracle_text)
    if not oracle:
        return 1.0
    return len(_nonspace(orp_text)) / len(oracle)


def fffd_count(text):
    return text.count(REPLACEMENT_CHARACTER)
