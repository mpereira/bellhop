#!/usr/bin/env python3
"""Draws the pictures that Mermaid cannot draw well into docs/, each for light and dark pages."""

from pathlib import Path
from xml.sax.saxutils import escape

DOCS = Path(__file__).resolve().parent.parent / "docs"
THEMES = {
    "light": dict(
        bg="#ffffff", ink="#1f2328", sub="#59636e", line="#d1d9e0", box="#f6f8fa",
        hi="#EEEDFE", hi_ink="#3C3489", mark="#534AB7",
    ),
    "dark": dict(
        bg="#0d1117", ink="#f0f6fc", sub="#9198a1", line="#3d444d", box="#151b23",
        hi="#26215C", hi_ink="#CECBF6", mark="#AFA9EC",
    ),
}
FONT = "-apple-system,BlinkMacSystemFont,Segoe UI,Helvetica,Arial,sans-serif"


def picture(theme, width, height, title, description, parts):
    head = (
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {width} {height}" '
        f'width="{width}" height="{height}" role="img" font-family="{FONT}">'
        f"<title>{escape(title)}</title><desc>{escape(description)}</desc>"
        f'<rect width="{width}" height="{height}" fill="{theme["bg"]}"/>'
    )
    return "\n".join([head, *parts]) + "</svg>\n"


def text(x, y, words, color, size=14, weight=400, anchor="start"):
    return (
        f'<text x="{x}" y="{y}" fill="{color}" font-size="{size}" '
        f'font-weight="{weight}" text-anchor="{anchor}">{escape(words)}</text>'
    )


def rect(x, y, width, height, fill, stroke, extra=""):
    return (
        f'<rect x="{x}" y="{y}" width="{width}" height="{height}" rx="8" '
        f'fill="{fill}" stroke="{stroke}"{extra}/>'
    )


def box(theme, x, y, width, title, below, hi=False):
    """A box with a title and one line below it."""
    fill, stroke, ink, sub = (
        (theme["hi"], theme["mark"], theme["hi_ink"], theme["hi_ink"])
        if hi
        else (theme["box"], theme["line"], theme["ink"], theme["sub"])
    )
    middle = x + width / 2
    return [
        rect(x, y, width, 54, fill, stroke),
        text(middle, y + 23, title, ink, 14, 600, "middle"),
        text(middle, y + 41, below, sub, 12.5, 400, "middle"),
    ]


def arrow(theme, x1, y1, x2, y2):
    def head(x, y, dx, dy):
        # The two strokes of a head that points along (dx, dy).
        a = f"M{x - 6 * dx - 4 * dy} {y - 6 * dy - 4 * dx}L{x} {y}"
        return a + f"L{x - 6 * dx + 4 * dy} {y - 6 * dy + 4 * dx}"

    dx, dy = (x2 > x1) - (x2 < x1), (y2 > y1) - (y2 < y1)
    style = f'fill="none" stroke="{theme["sub"]}" stroke-width="1.5"'
    return f'<path d="M{x1} {y1}L{x2} {y2}" {style}/><path d="{head(x2, y2, dx, dy)}" {style}/>'


def dot(x, y, value, color):
    """A full, half or empty circle for 2, 1 or 0."""
    drawn = f'<circle cx="{x}" cy="{y}" r="8" fill="{color if value == 2 else "none"}" stroke="{color}" stroke-width="1.6"/>'
    if value == 1:
        drawn += f'<path d="M{x} {y - 8}A8 8 0 0 0 {x} {y + 8}Z" fill="{color}"/>'
    return drawn


SYSTEMS = [
    ("Bellhop", "not released"),
    ("Etebase", ""),
    ("Jazz", "v2, in beta"),
    ("Syncular", "before 1.0"),
    ("PowerSync", ""),
    ("Firefox Sync", "server only"),
]
# A row says 2 for Bellhop only when a test proves it.
FEATURES = [
    ("Many users on one server", [2, 2, 2, 2, 2, 2]),
    ("Server cannot read the data", [2, 2, 2, 1, 0, 0]),
    ("Conflicting edits are never lost silently", [2, 1, 1, 1, 0, 1]),
    ("Recovery after losing every device", [2, 2, 2, 0, 0, 0]),
    ("New key after a device is lost", [2, 0, 2, 1, 0, 0]),
    ("Old content leaves the server", [2, 0, 1, 2, 2, 2]),
    ("Images and files", [0, 1, 2, 1, 1, 0]),
    ("Sharing between users", [0, 2, 2, 1, 1, 0]),
    ("Live updates", [0, 1, 2, 2, 2, 0]),
    ("Known to be used in real products", [0, 2, 0, 0, 2, 2]),
]


def comparison(theme):
    width, left, column, top, row = 900, 300, 98, 86, 38
    height = top + row * len(FEATURES) + 62
    parts = [
        f'<rect x="{left}" y="14" width="{column}" height="{top + row * len(FEATURES) - 10}" rx="8" fill="{theme["hi"]}"/>'
    ]
    for i, (name, note) in enumerate(SYSTEMS):
        x = left + column * i + column / 2
        ink, sub = (theme["hi_ink"],) * 2 if i == 0 else (theme["ink"], theme["sub"])
        parts.append(text(x, 42, name, ink, 14, 600, "middle"))
        if note:
            parts.append(text(x, 60, note, sub, 12, 400, "middle"))
    for j, (feature, values) in enumerate(FEATURES):
        y = top + row * j
        parts.append(
            f'<line x1="16" x2="{width - 12}" y1="{y - 8}" y2="{y - 8}" stroke="{theme["line"]}"/>'
        )
        parts.append(text(16, y + 16, feature, theme["ink"]))
        for i, value in enumerate(values):
            color = theme["mark"] if i == 0 else theme["sub"]
            parts.append(dot(left + column * i + column / 2, y + 11, value, color))
    x = 16
    for value, meaning in (
        (2, "Included"),
        (1, "Partly, or you switch it on"),
        (0, "Not included, or you build it"),
    ):
        parts.append(dot(x + 8, height - 31, value, theme["sub"]))
        parts.append(text(x + 24, height - 26, meaning, theme["sub"], 13))
        x += 44 + len(meaning) * 6.7
    said = "; ".join(
        f"{feature}: "
        + ", ".join(
            f"{name} {('no', 'partly', 'yes')[value]}"
            for (name, _), value in zip(SYSTEMS, values)
        )
        for feature, values in FEATURES
    )
    return picture(theme, width, height, "What Bellhop and five alternatives include", said, parts)


QUESTIONS = [
    ("Do users share data with each other?", "Jazz or Etebase", "Encrypted sharing is built in"),
    ("May the server read the data?", "PowerSync", "A company maintains it"),
    ("Should the sync engine own your tables?", "Syncular", "Full SQL sync, you manage the keys"),
    ("Do you need something proven today?", "Etebase", "In real use, but keys are not replaced"),
]


def which_one(theme):
    width, high, gap = 760, 54, 34
    left, left_width, right, right_width = 20, 320, 430, 310
    height = 40 + (high + gap) * len(QUESTIONS) + high
    middle = left + left_width / 2
    parts = []
    for i, (question, answer, why) in enumerate(QUESTIONS):
        y = 20 + (high + gap) * i
        parts += [
            rect(left, y, left_width, high, theme["box"], theme["line"]),
            text(middle, y + 32, question, theme["ink"], 14, 600, "middle"),
            arrow(theme, left + left_width + 4, y + high / 2, right - 4, y + high / 2),
            text((left + left_width + right) / 2, y + high / 2 - 8, "Yes", theme["sub"], 13, 400, "middle"),
            rect(right, y, right_width, high, "none", theme["line"]),
            text(right + 18, y + 23, answer, theme["ink"], 14, 600),
            text(right + 18, y + 41, why, theme["sub"], 12.5),
            arrow(theme, middle, y + high + 3, middle, y + high + gap - 3),
            text(middle + 12, y + high + gap / 2 + 4, "No", theme["sub"], 13),
        ]
    y = 20 + (high + gap) * len(QUESTIONS)
    parts += box(theme, left, y, left_width, "Bellhop", "Once it is released and reviewed", hi=True)
    said = " ".join(f"{question} Yes: {answer}." for question, answer, _ in QUESTIONS)
    said += " Otherwise: Bellhop, once it is released and reviewed."
    return picture(theme, width, height, "Which sync system fits your app", said, parts)


for name, theme in THEMES.items():
    for file, draw in (
        ("comparison", comparison),
        ("which-one", which_one),
    ):
        (DOCS / f"{file}-{name}.svg").write_text(draw(theme))
