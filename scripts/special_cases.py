#!/usr/bin/env python3
"""Checks docs/special-cases.md: each row names a function and a test that exist, and each case with
a limit is in the list of limits."""

import re
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PAGE = ROOT / "docs/special-cases.md"
HEAD = "| Case | Smallest steps | What happens | In the code | Test |"


def functions() -> dict[str, set[str]]:
    """The functions in each file, by its path in `src` of a crate, or in the crate itself."""
    found: dict[str, set[str]] = {}
    for crate in ROOT.glob("crates/*"):
        for file in [*crate.glob("src/**/*.rs"), *crate.glob("examples/**/*.rs")]:
            path = file.relative_to(crate).as_posix().removeprefix("src/")
            found.setdefault(path, set()).update(re.findall(r"\bfn (\w+)", file.read_text()))
    return found


def main() -> None:
    code = functions()
    tests = [*ROOT.glob("crates/*/tests/**/*.rs"), *ROOT.glob("crates/*/src/**/*.rs")]
    is_test = r"#\[(?:tokio::)?test[^\n]*\]\n(?:#\[[^\n]*\]\n|\s*#\[[^\n]*\]\n)*\s*(?:async )?fn (\w+)"
    tested = {name for file in tests for name in re.findall(is_test, file.read_text())}
    # Those of the end-to-end tests, as `scripts/e2e.sh` takes them.
    scenarios = (ROOT / "crates/bellhop-e2e/src/scenarios/mod.rs").read_text()
    tested.update(re.findall(r"^    (\w+::\w+):$", scenarios, re.M))
    listed = set(re.findall(r"^\| \[(.+?)\]\(#[^)]*\) \| [^|]+ \|$", PAGE.read_text(), re.M))
    limits: set[str] = set()
    wrong, seen, in_table = [], set(), False
    for number, line in enumerate(PAGE.read_text().splitlines(), 1):
        if not line.startswith("|"):
            in_table = False
            continue
        in_table = in_table or line == HEAD
        if not in_table or line == HEAD or line.startswith("| ---"):
            continue
        cells = [cell.strip() for cell in re.split(r"(?<!\\)\|", line)[1:-1]]
        if len(cells) != 5 or not all(cells):
            wrong.append(f"{number}: a row has five full cells")
            continue
        case, _, _, where, shown = cells
        if case in seen:
            wrong.append(f"{number}: {case} is there twice")
        seen.add(case)
        if "**Limit" in line:
            limits.add(case.strip("*"))
        file, words = "", re.findall(r"`([^`]+)`", where)
        if all(word.endswith(".rs") for word in words):
            wrong.append(f"{number}: {case} names no function")
        for word in words:
            if word.endswith(".rs"):
                file = word
            elif word not in code.get(file, set()):
                wrong.append(f"{number}: {file} has no function {word}")
        # What a test gets from its environment is no name of one.
        names = [name for name in re.findall(r"`([^`]+)`", shown) if "=" not in name and not name.endswith(".rs")]
        if not names:
            wrong.append(f"{number}: {case} names no test")
        wrong += [f"{number}: there is no test {name}" for name in names if name not in tested]
    wrong += [f"{case} is in only one of the two: its table and the limits" for case in listed ^ limits]
    if not seen:
        wrong.append("there is no table of cases")
    if wrong:
        raise SystemExit(f"{PAGE.relative_to(ROOT)}:\n" + "\n".join(wrong))


if __name__ == "__main__":
    main()
