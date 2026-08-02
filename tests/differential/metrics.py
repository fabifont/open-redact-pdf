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
