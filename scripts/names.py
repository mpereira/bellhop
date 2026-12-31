#!/usr/bin/env python3
"""Compares the test vectors with those of the last release: scripts/names.py [tag]

When a case has changed or is gone, the format or the protocol needs a new name.
New cases need none. docs/releasing.md says more.
"""

import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FOLDER = "crates/bellhop-protocol/tests/vectors"
# From other people's standards, or with a label that follows no name.
NAMELESS = {"hpke", "refused_keys", "rows", "row_hash", "entry"}


def git(*arguments: str) -> str:
    command = ["git", "-C", str(ROOT), *arguments]
    return subprocess.run(command, check=True, text=True, stdout=subprocess.PIPE).stdout


def names(source: str) -> dict[str, str | None]:
    format_ = re.search(r'format_name \{\s*\(\) => \{\s*"(.+?)"', source)
    protocol = re.search(r'PROTOCOL: &str = "(.+?)"', source)
    return {"format": format_ and format_[1], "protocol": protocol and protocol[1]}


def text(case: object) -> str:
    """In Python, 1 equals true."""
    return json.dumps(case, sort_keys=True)


def has(new: object, old: object) -> bool:
    """Whether each case of `old` is still in `new`, with nothing else in it. A file is
    a list of cases, or has a name for each one and for each list of them."""
    if isinstance(old, dict) and isinstance(new, dict):
        return all(
            name in new and (text(new[name]) == text(case) or (isinstance(case, list) and has(new[name], case)))
            for name, case in old.items()
        )
    if isinstance(old, list) and isinstance(new, list):
        return {text(case) for case in old} <= {text(case) for case in new}
    return False


def test() -> None:
    case = {"writes": [{"deleted": False}, {"id": 2}]}
    more = {"writes": [{"deleted": False, "new": 1}, {"id": 2}]}
    assert has([{}, case], [case]) and has({"cases": [{}, case], "new": 1}, {"cases": [case]})
    for wrong in more, {"writes": case["writes"][::-1]}, {"writes": [{"deleted": 0}, {"id": 2}]}:
        assert not has([wrong], [case]) and not has({"cases": [wrong]}, {"cases": [case]})
        assert not has({"one": wrong}, {"one": case})


test()
tags = sys.argv[1:] or git("tag", "--merged", "HEAD^", "--sort=-version:refname", "--list", "[0-9]*").split()
if not tags:
    sys.exit(print("This is the first release, so there is nothing to compare."))
last = tags[0]
source = "crates/bellhop-protocol/src/lib.rs"
before, now = names(git("show", f"{last}:{source}")), names((ROOT / source).read_text())
assert all(now.values()), f"{source} names no format or protocol"
print(f"{last}: {before}, now: {now}")
wrong = False
for path in git("ls-tree", "--name-only", last, f"{FOLDER}/").split():
    file = Path(path).stem
    what = "protocol" if file == "batch" else "format"
    if file not in NAMELESS and before[what] != now[what]:
        continue
    new = ROOT / path
    if not new.exists() or not has(json.loads(new.read_text()), json.loads(git("show", f"{last}:{path}"))):
        wrong = True
        why = "must never change" if file in NAMELESS else f"needs a new name of the {what}, not {now[what]}"
        print(f"{path} is not what it was in {last}. That {why}.", file=sys.stderr)
sys.exit(wrong)
