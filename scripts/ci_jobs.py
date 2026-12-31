#!/usr/bin/env python3
"""Says which tests of ci.yml a change needs. docs/ci.md explains it.

    git diff --name-only --no-renames <before> <after> | scripts/ci_jobs.py
    scripts/ci_jobs.py --check    tests the rules, and EXAMPLES against the code

A wrong skip hides a failure. So a file that is not known here runs everything.
"""

import re
import subprocess
import sys

# No job compiles or tests these. The job for the text and site.yml read them,
# and each pull request runs both.
SAFE = re.compile(r"docs/[^/]+\.(md|svg|webp)|site/.+|changes/[^/]+\.md|[A-Z_]+\.md")
# Of those, the ones that a test reads.
EXAMPLES = {"README.md", "docs/app.md", "docs/quickstart.md"}


def needed(files):
    """All tests, only those that read a document, or none."""
    tests = not files or not all(SAFE.fullmatch(file) for file in files)
    return {"tests": tests, "examples": not tests and not EXAMPLES.isdisjoint(files)}


def check():
    everything, examples, nothing = (True, False), (False, True), (False, False)
    for files, expected in [
        (["site/index.html", "site/images/photo.webp"], nothing),
        (["docs/server.md", "docs/sync-dark.svg", "CHANGELOG.md"], nothing),
        (["changes/+a-new-call.app.md", "docs/server.md"], nothing),
        (["docs/server.md", "README.md"], examples),
        (["docs/quickstart.md"], examples),
        # One other file is enough, also next to a document with examples.
        (["README.md", "crates/bellhop-sync/src/engine.rs"], everything),
        (["site/index.html", "scripts/site.py"], everything),
        (["docs/ci.md", ".github/workflows/ci.yml"], everything),
        (["Cargo.lock"], everything),
        (["deploy/try/bellhop.toml"], everything),
        # Not known, or only like a safe one.
        (["crates/bellhop-sync/README.md"], everything),
        (["docs/new/page.md"], everything),
        (["docs/example.rs"], everything),
        (["LICENSE-MIT"], everything),
        (["docs/a.md\nCargo.toml"], everything),
        ([""], everything),
        ([], everything),
    ]:
        assert tuple(needed(files).values()) == expected, files
    ours = subprocess.run(["git", "ls-files"], capture_output=True, text=True, check=True).stdout.splitlines()
    code = "".join(open(file).read() for file in ours if file.startswith("crates/") and file.endswith(".rs"))
    read = {file for file in ours if SAFE.fullmatch(file) and re.search(rf'["/]{re.escape(file)}"', code)}
    assert read == EXAMPLES, f"the tests read {read}, and EXAMPLES has {EXAMPLES}"


if sys.argv[1:] == ["--check"]:
    check()
else:
    for name, value in needed(sys.stdin.read().splitlines()).items():
        print(f"{name}={str(value).lower()}")
