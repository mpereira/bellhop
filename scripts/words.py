#!/usr/bin/env python3
"""Finds words that docs/glossary.md replaced, in what a developer reads.

Code, links and addresses do not count. comparison.md speaks of other projects.
"""

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
AVOID = {
    r"vaults?": "account",
    r"slots?": "pairing",
    r"join(s|ed)? again": "pair again",
    r"24 words(?! that your user)": "24 recovery words",
    r"(to|of|gives|when) the (store|storage)|the (store|storage) (keeps|never|has)": "the file store",
    r"(old|new) copies": "old versions, new versions",
    r"shuts? .{0,30}devices? out": "removes the device",
    r"lost account back": "recovers an account",
    r"the person(?! who)": "your user",
}
PAGES = [ROOT / page for page in ("README.md", "ARCHITECTURE.md", "FORMAT.md", "THREAT_MODEL.md", "site/index.html")]
PAGES += [page for page in ROOT.glob("docs/*.md") if page.name != "comparison.md"]
PAGES += ROOT.glob("crates/*/README.md")
# What an app says to its user.
PAGES += [ROOT / "crates/bellhop-sync/src" / name for name in ("sentences.rs", "status.rs")]

CODE = r"(?ms)^ *```(\w*)$.*?^ *```$|<(code|pre)\b.*?</\2>"


def without_code(block: re.Match) -> str:
    """Empty lines, so that the numbers stay. People read a diagram's labels."""
    return block[0] if block[1] == "mermaid" else "\n" * block[0].count("\n")


found = 0
for page in sorted(PAGES):
    text = re.sub(CODE, without_code, page.read_text())
    for number, line in enumerate(text.splitlines(), 1):
        line = re.sub(r"`[^`]*`|\]\([^)]*\)|https?://\S+", "", line)
        for word, better in AVOID.items():
            if match := re.search(rf"\b({word})\b", line, re.I):
                found += 1
                print(f'{page.relative_to(ROOT)}:{number}: "{match[0]}", say "{better}"')
sys.exit(bool(found))
