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


def both(theme, x1, x2, y):
    return arrow(theme, x1, y, x2, y) + arrow(theme, x2, y, x1, y)


def dot(x, y, value, color):
    """A full, half or empty circle for 2, 1 or 0."""
    drawn = f'<circle cx="{x}" cy="{y}" r="8" fill="{color if value == 2 else "none"}" stroke="{color}" stroke-width="1.6"/>'
    if value == 1:
        drawn += f'<path d="M{x} {y - 8}A8 8 0 0 0 {x} {y + 8}Z" fill="{color}"/>'
    return drawn


SYSTEMS = [
    ("Bellhop", "new"),
    ("Etebase", ""),
    ("Jazz", "v2, in beta"),
    ("Syncular", "before 1.0"),
    ("PowerSync", ""),
    ("Firefox Sync", "for Firefox only"),
]
# A row says 2 for Bellhop only when a test proves it.
FEATURES = [
    ("Many users on one server", [2, 2, 2, 2, 2, 2]),
    ("Server cannot read the data", [2, 2, 2, 1, 0, 2]),
    ("Two edits of one note: none is lost silently", [1, 1, 1, 1, 0, 1]),
    ("Users get back in after losing every device", [2, 2, 2, 0, 0, 2]),
    ("Removing a device also changes the key", [2, 0, 2, 1, 0, 0]),
    ("Syncs images and other large files", [2, 1, 2, 1, 1, 0]),
    ("Users can go back to an old version", [0, 2, 1, 0, 0, 0]),
    ("Users can share notes with each other", [0, 2, 2, 1, 1, 0]),
    ("Server pushes changes to devices at once", [0, 1, 2, 2, 2, 0]),
    ("Known to be used in real products", [0, 2, 0, 0, 2, 2]),
]

MARKS = ((2, "Included"), (1, "Partly"), (0, "Not included"))

FILE_SYSTEMS = [
    ("Bellhop", "library, new"),
    ("Etebase", "library"),
    ("Jazz", "library, beta"),
    ("Ente", "photo app"),
    ("Proton Drive", "app"),
    ("Cryptomator", "app"),
]
# docs/comparison.md has a source or a test for each mark.
FILE_FEATURES = [
    ("Storage cannot read files or their names", [2, 2, 2, 2, 2, 2]),
    ("Storage cannot see the exact size", [2, 2, 0, 0, 0, 0]),
    ("Plays before all of it is there", [2, 0, 0, 1, 2, 1]),
    ("A broken upload goes on where it stopped", [2, 0, 0, 1, 1, 1]),
    ("New key after a device or person is removed", [2, 0, 2, 0, 0, 0]),
    ("Old files are encrypted again after a removal", [0, 0, 0, 0, 0, 0]),
    ("Storage of your own", [2, 2, 2, 2, 0, 2]),
    ("A library for your own app", [2, 2, 2, 0, 1, 2]),
    ("Sharing with other people", [0, 2, 2, 2, 2, 1]),
]
FILE_MARKS = ((2, "Yes"), (1, "In some cases"), (0, "No"))


def comparison(theme, systems=SYSTEMS, features=FEATURES, marks=MARKS, title="What Bellhop and five alternatives include"):
    width, left, column, top, row = 900, 300, 98, 86, 38
    height = top + row * len(features) + 62
    parts = [
        f'<rect x="{left}" y="14" width="{column}" height="{top + row * len(features) - 10}" rx="8" fill="{theme["hi"]}"/>'
    ]
    for i, (name, note) in enumerate(systems):
        x = left + column * i + column / 2
        ink, sub = (theme["hi_ink"],) * 2 if i == 0 else (theme["ink"], theme["sub"])
        parts.append(text(x, 42, name, ink, 14, 600, "middle"))
        if note:
            parts.append(text(x, 60, note, sub, 12, 400, "middle"))
    for j, (feature, values) in enumerate(features):
        y = top + row * j
        parts.append(
            f'<line x1="16" x2="{width - 12}" y1="{y - 8}" y2="{y - 8}" stroke="{theme["line"]}"/>'
        )
        parts.append(text(16, y + 16, feature, theme["ink"]))
        for i, value in enumerate(values):
            color = theme["mark"] if i == 0 else theme["sub"]
            parts.append(dot(left + column * i + column / 2, y + 11, value, color))
    x = 16
    for value, meaning in marks:
        parts.append(dot(x + 8, height - 31, value, theme["sub"]))
        parts.append(text(x + 24, height - 26, meaning, theme["sub"], 13))
        x += 44 + len(meaning) * 6.7
    said = "; ".join(
        f"{feature}: "
        + ", ".join(
            f"{name} {('no', 'partly', 'yes')[value]}"
            for (name, _), value in zip(systems, values)
        )
        for feature, values in features
    )
    return picture(theme, width, height, title, said, parts)


def files_comparison(theme):
    title = "How Bellhop and five others handle files"
    return comparison(theme, FILE_SYSTEMS, FILE_FEATURES, FILE_MARKS, title)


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
    parts += box(theme, left, y, left_width, "Bellhop", "If a new project is fine for you", hi=True)
    said = " ".join(f"{question} Yes: {answer}." for question, answer, _ in QUESTIONS)
    said += " Otherwise: Bellhop, if a new project is fine for you."
    return picture(theme, width, height, "Which sync system fits your app", said, parts)


# The colours of the things in the Mermaid diagrams, as (fill, line, ink).
DEVICE = ("#dbeafe", "#2563eb", "#1e3a8a")
SERVER = ("#ede9fe", "#7c3aed", "#4c1d95")
CIPHER = ("#d1fae5", "#059669", "#064e3b")
KEY = ("#fef3c7", "#d97706", "#78350f")
PLAIN = ("#ffffff", "#6b7280", "#1f2937")
LOST = ("#e5e7eb", "#9ca3af", "#6b7280")
STOP = "#dc2626"
NOTE = ("Shopping", "milk", "bread")
BYTES = ("02 9f 3a c0", "7e 51 d8 b4", "0e 66 a1 2c")
STEP, STEP_GAP, STEP_HEIGHT = 208, 16, 264


def lines(x, y, rows, color, size=13, step=17, **style):
    return [text(x, y + step * i, row, color, size, **style) for i, row in enumerate(rows)]


def sheet(x, y, width, height, look, rows=(), size=13, weight=600):
    """Something with a few lines in its middle: a screen, a sheet of paper or a server."""
    step = size + 4
    first = y + height / 2 - step * (len(rows) - 1) / 2 + size * 0.36
    middle = dict(size=size, step=step, weight=weight, anchor="middle")
    return [
        f'<rect x="{x}" y="{y}" width="{width}" height="{height}" rx="5" fill="{look[0]}" stroke="{look[1]}" stroke-width="1.5"/>',
        *lines(x + width / 2, first, rows, look[2], **middle),
    ]


def laptop(x, y, rows=(), look=PLAIN, frame=DEVICE, width=88, height=66, size=13):
    return [
        f'<path d="M{x - 9} {y + height + 9}H{x + width + 9}L{x + width} {y + height}H{x}Z" fill="{frame[0]}" stroke="{frame[1]}" stroke-width="1.5"/>',
        *sheet(x, y, width, height, (frame[0], frame[1], "")),
        *sheet(x + 5, y + 5, width - 10, height - 10, look, rows, size),
    ]


def phone(x, y, rows=(), look=PLAIN, frame=DEVICE, width=52, height=84, size=13):
    return [
        *sheet(x, y, width, height, (frame[0], frame[1], "")),
        *sheet(x + 4, y + 9, width - 8, height - 18, look, rows, size),
    ]


def server(x, y, rows, width=74, height=88, look=CIPHER):
    return [
        *sheet(x, y, width, height, SERVER),
        text(x + width / 2, y + 16, "server", SERVER[2], 12, 600, "middle"),
        *sheet(x + 6, y + 23, width - 12, height - 29, look, rows),
    ]


def sound(x, y, width=54, color=PLAIN[2]):
    """A recording: a play button and a wave."""
    heights = (6, 12, 18, 10, 16, 8, 14, 6)
    step = (width - 14) / len(heights)
    bars = "".join(
        f"M{x + 17 + step * i:.1f} {y - high / 2}v{high}" for i, high in enumerate(heights)
    )
    return [
        f'<path d="M{x} {y - 7}L{x + 11} {y}L{x} {y + 7}Z" fill="{color}"/>',
        f'<path d="{bars}" fill="none" stroke="{color}" stroke-width="2.4" stroke-linecap="round"/>',
    ]


def pieces(x, y, looks=(CIPHER,) * 3, rows=("9f 3a", "7e 51", "c4 08"), width=54, height=19):
    """The parts of a file, one below the other. A part without a look is not there yet."""
    drawn = []
    for i, (look, row) in enumerate(zip(looks, rows)):
        top = y + (height + 4) * i
        drawn += (
            sheet(x, top, width, height, look, (row,), 12)
            if look
            else [
                f'<rect x="{x}" y="{top}" width="{width}" height="{height}" rx="5" fill="none" '
                f'stroke="{LOST[1]}" stroke-width="1.5" stroke-dasharray="4 3"/>'
            ]
        )
    return drawn


def storage(x, y, name="storage", **parts):
    """Where the parts of files are. It is no server of Bellhop."""
    return [
        *sheet(x, y, 62, 98, SERVER),
        text(x + 31, y + 16, name, SERVER[2], 12, 600, "middle"),
        *pieces(x + 6, y + 24, width=50, **parts),
    ]


def check(x, y):
    return [
        f'<path d="M{x - 5} {y}l4 4l7 -9" fill="none" stroke="{CIPHER[1]}" stroke-width="2.6" '
        f'stroke-linecap="round" stroke-linejoin="round"/>'
    ]


def key(x, y, words=""):
    """A key with its name, on a yellow label."""
    width = 36 + len(words) * 6.6
    ring = f'<g fill="none" stroke="{KEY[2]}" stroke-width="1.8"><circle cx="{x + 11}" cy="{y + 11}" r="3.6"/><path d="M{x + 15} {y + 11}h9m-3 0v4"/></g>'
    label = f'<rect x="{x}" y="{y}" width="{width}" height="22" rx="11" fill="{KEY[0]}" stroke="{KEY[1]}"/>'
    return [label, ring, text(x + 28, y + 15.5, words, KEY[2], 12, 600)]


def cross(x, y, size=13):
    return [
        f'<path d="M{x - size} {y - size}L{x + size} {y + size}M{x + size} {y - size}L{x - size} {y + size}" '
        f'stroke="{STOP}" stroke-width="4" stroke-linecap="round"/>'
    ]


def code(x, y, dot=5):
    """Looks like a QR code, and is none."""
    rows = ("1110111", "1010101", "1110011", "0001100", "1110101", "1010010", "1110111")
    return [
        f'<rect x="{x + dot * i}" y="{y + dot * j}" width="{dot}" height="{dot}" fill="{PLAIN[2]}"/>'
        for j, row in enumerate(rows)
        for i, on in enumerate(row)
        if on == "1"
    ]


def story(theme, title, steps):
    """Numbered steps from left to right. Each has a heading, a drawing and what else to know."""
    width = (STEP + STEP_GAP) * len(steps) - STEP_GAP + 2
    parts, said = [], []
    for i, (heading, drawing, below) in enumerate(steps):
        parts += [
            f'<g transform="translate({1 + (STEP + STEP_GAP) * i} 1)">',
            rect(0, 0, STEP, STEP_HEIGHT, theme["box"], theme["line"]),
            f'<circle cx="22" cy="24" r="11" fill="{theme["mark"]}"/>',
            text(22, 28.5, str(i + 1), theme["bg"], 13, 700, "middle"),
            *lines(41, 29, heading, theme["ink"], 14, 18, weight=600),
            *drawing,
            *lines(14, 212, below, theme["sub"], 13),
            "</g>",
        ]
        said.append(f"{i + 1}. {' '.join(heading)}. {' '.join(below)}")
    return picture(theme, width, STEP_HEIGHT + 2, title, " ".join(said), parts)


def verb(theme, x1, x2, y, words):
    return [
        arrow(theme, x1, y, x2, y),
        text((x1 + x2) / 2, y - 8, words, theme["ink"], 12.5, 600, "middle"),
    ]


def below_it(theme, x, name):
    return text(x, 182, name, theme["sub"], 12, 400, "middle")


def sync(theme):
    ink, sub = theme["ink"], theme["sub"]
    middle = dict(anchor="middle")
    parts = [
        text(140, 26, "Your laptop", ink, 16, 600, "middle"),
        text(445, 26, "The server", ink, 16, 600, "middle"),
        text(750, 26, "Your phone", ink, 16, 600, "middle"),
        *laptop(60, 46, NOTE, width=160, height=112, size=16),
        *verb(theme, 240, 340, 102, "uploads"),
        *sheet(355, 46, 180, 121, SERVER),
        *sheet(371, 62, 148, 89, CIPHER, BYTES, 16),
        *verb(theme, 550, 690, 102, "downloads"),
        *phone(702, 40, NOTE, width=96, height=134, size=16),
        *key(92, 184, "has the key"),
        *key(400, 184),
        *cross(418, 195, 8),
        text(444, 199.5, "has no key", STOP, 13, 600),
        *key(702, 184, "has the key"),
        *lines(140, 234, ("You write a note in your app.", "Bellhop encrypts it."), sub, 14, 19, **middle),
        *lines(445, 234, ("It stores the encrypted note,", "and cannot read it."), sub, 14, 19, **middle),
        *lines(750, 234, ("Bellhop decrypts the note.", "Your app shows it."), sub, 14, 19, **middle),
    ]
    said = (
        "You write a note on your laptop, and Bellhop encrypts it. The server gets unreadable bytes "
        "and never the key. Your phone has the key, so it shows the same note."
    )
    return picture(theme, 890, 268, "A note goes from a laptop to a phone", said, parts)


def app_parts(theme):
    """What the developer has, implements and writes, and what Bellhop brings."""
    ink, sub, own = theme["ink"], theme["sub"], dict(fill="none", stroke=theme["line"])

    def trait(y, name, below):
        return [
            rect(208, y, 250, 58, KEY[0], KEY[1]),
            f'<text x="333" y="{y + 25}" fill="{KEY[2]}" font-size="14.5" font-weight="600" text-anchor="middle" '
            f'font-family="ui-monospace,SFMono-Regular,Menlo,Consolas,monospace">trait {name}</text>',
            text(333, y + 44, below, KEY[2], 12.5, 400, "middle"),
        ]

    parts = [
        rect(1, 44, 654, 334, **own),
        rect(709, 44, 180, 334, **own),
        text(328, 26, "Your app, on each device", ink, 16, 600, "middle"),
        text(799, 26, "The server", ink, 16, 600, "middle"),
        text(88, 76, "You have", sub, 13, 600, "middle"),
        *box(theme, 16, 102, 144, "Your data", "files or tables"),
        *box(theme, 16, 178, 144, "Keychain", "of the system"),
        rect(196, 56, 272, 194, "none", KEY[1], ' stroke-dasharray="5 4"'),
        text(333, 82, "You implement these two traits", ink, 14, 600, "middle"),
        *trait(100, "Collection", "reads, writes, merges your data"),
        *trait(176, "SecretStore", "saves and loads the device\u2019s keys"),
        text(333, 294, "Your ordinary app code", ink, 14, 600, "middle"),
        *box(theme, 208, 308, 250, "Your screens", "add a device, recover, sync"),
        rect(520, 100, 122, 262, theme["hi"], theme["mark"]),
        text(581, 226, "bellhop-sync", theme["hi_ink"], 14, 600, "middle"),
        *lines(581, 246, ("the library,", "encrypts and syncs"), theme["hi_ink"], 12.5, anchor="middle"),
        *box(theme, 724, 100, 150, "Web server", "for HTTPS"),
        *box(theme, 724, 190, 150, "bellhop-server", "cannot read a record", hi=True),
        arrow(theme, 799, 157, 799, 187),
        *box(theme, 724, 280, 150, "Postgres", "runs next to it"),
        arrow(theme, 799, 247, 799, 277),
        text(682, 117, "HTTPS", sub, 11.5, 600, "middle"),
        both(theme, 645, 721, 127),
        text(489, 327, "calls", sub, 11.5, 600, "middle"),
        arrow(theme, 461, 335, 517, 335),
    ]
    parts += [both(theme, 163, 205, y) for y in (129, 205)]
    for y in (129, 205):
        parts += [arrow(theme, 517, y, 471, y), text(494, y - 8, "calls", sub, 11.5, 600, "middle")]
    said = (
        "Your app has its data and the system's keychain. You implement two Rust traits: Collection reads, writes and merges "
        "your data, and SecretStore saves and loads the device's keys. The library bellhop-sync calls them, and "
        "encrypts and syncs. Your screens are ordinary app code that calls the library. It talks over HTTPS to a web server in front of bellhop-server, which keeps in Postgres what it cannot read."
    )
    return picture(theme, 890, 380, "What you implement and what Bellhop brings", said, parts)


def padlock(x, y, shut):
    """A padlock around the point x, y."""
    up = 0 if shut else 5
    right = f"V{y - 2}" if shut else ""
    return [
        f'<path d="M{x - 8} {y - 1}V{y - 9 - up}a8 8 0 0 1 16 0{right}" fill="none" stroke="{CIPHER[1]}" stroke-width="3.5" stroke-linecap="round"/>',
        f'<rect x="{x - 14}" y="{y - 2}" width="28" height="21" rx="4" fill="{CIPHER[1]}"/>',
        f'<circle cx="{x}" cy="{y + 8}" r="3.2" fill="{CIPHER[0]}"/>',
    ]


def add_device(theme):
    """Pairing, with a padlock for the public key of the new device."""
    width, height, gap = 437, 216, 16
    ink, sub = theme["ink"], theme["sub"]
    digits = ("482", "913")

    def through_server(inside):
        return [
            *sheet(164, 68, 118, 92, SERVER),
            text(223, 86, "server", SERVER[2], 12, 600, "middle"),
            *inside,
        ]

    frames = [
        ("Your new phone scans a code",
         [*laptop(36, 80), *code(62, 95), *verb(theme, 146, 328, 114, "scans"), *phone(345, 70)],
         ("The code is for this one time, and it is not your key.", "Show it to nobody else.")),
        ("Your phone sends an open padlock",
         [*laptop(36, 80), arrow(theme, 158, 114, 138, 114), *through_server(padlock(223, 120, False)),
          arrow(theme, 336, 114, 288, 114), *phone(345, 70)],
         ("Anybody can snap it shut.", "Only your phone can open it again.")),
        ("You compare six digits, and answer on the laptop",
         [*laptop(36, 80, digits, size=17), text(223, 104, "The same?", ink, 14, 600, "middle"),
          *sheet(199, 115, 48, 24, CIPHER, ("Yes",), 13), *phone(345, 70, digits, size=17)],
         ("If they differ, say no: the padlock may be a stranger\u2019s.", "One false padlock in a million shows the same digits.")),
        ("Your laptop locks your key in a box",
         [*laptop(36, 80), *key(47, 102, "key"), arrow(theme, 138, 114, 158, 114),
          *through_server([*sheet(188, 98, 70, 50, KEY), *padlock(223, 118, True)]),
          arrow(theme, 288, 114, 336, 114), *phone(345, 70), *key(353, 101)],
         ("The server carries the box, and cannot open the padlock.", "Your phone opens it, and has your key.")),
    ]
    parts, said = [], []
    for i, (heading, drawing, below) in enumerate(frames):
        x, y = 1 + (width - 1 + gap) * (i % 2), 1 + (height + gap) * (i // 2)
        parts += [
            f'<g transform="translate({x} {y})">',
            rect(0, 0, width - 1, height, theme["box"], theme["line"]),
            f'<circle cx="24" cy="26" r="12" fill="{theme["mark"]}"/>',
            text(24, 31, str(i + 1), theme["bg"], 14, 700, "middle"),
            text(46, 31, heading, ink, 15, 600),
            *drawing,
            text(80, 62, "laptop", sub, 12, 400, "middle"),
            text(371, 62, "new phone", sub, 12, 400, "middle"),
            *lines(18, 182, below, sub, 13.5, 19),
            "</g>",
        ]
        said.append(f"{i + 1}. {heading}. {' '.join(below).strip()}")
    return picture(theme, 890, height * 2 + gap + 2, "How a new phone gets your key", " ".join(said), parts)


def recover(theme):
    words = ("1 river", "2 candle", "3 window", "\u2026", "24 orbit")
    return story(theme, "Lose every device", [
        (("When you start, you", "write down 24 words"),
         [*sheet(60, 76, 88, 108, KEY, words)],
         ("Keep the paper safe.", "Whoever finds it can read", "all your notes.")),
        (("Later, all your", "devices are gone"),
         [*laptop(22, 88, frame=LOST, look=LOST), *phone(144, 80, frame=LOST, look=LOST), *cross(66, 121), *cross(170, 122)],
         ("The server still has your", "notes, encrypted.")),
        (("You type the words", "into a new phone"),
         [*sheet(14, 76, 76, 108, KEY, words, 12), *verb(theme, 97, 139, 122, "type"), *phone(144, 80, ("river", "candle", "\u2026"), size=11), below_it(theme, 170, "new phone")],
         ("That shuts the old devices", "out in the same step.")),
        (("Your notes", "are back"),
         [*server(12, 78, ("9f 3a", "7e 51"), width=58), *verb(theme, 76, 140, 122, "downloads"), *phone(144, 80, ("milk", "bread"), size=12), below_it(theme, 170, "new phone")],
         ("It decrypts them. Then you", "write down new words, and", "the old ones stop working.")),
    ])


def remove_device(theme):
    lost = dict(frame=LOST, look=LOST)
    new = [*laptop(14, 88, width=80), *key(22, 110, "new"), below_it(theme, 54, "laptop")]
    server_has = server(146, 78, ("c4 08", "b7 2e"), width=54)
    return story(theme, "Remove a lost phone", [
        (("You remove your", "lost phone"),
         [*laptop(22, 88, ("Remove", "phone?")), below_it(theme, 66, "laptop"), *phone(144, 80, **lost), below_it(theme, 170, "lost phone")],
         ("You do it on a device that", "you still have.")),
        (("Your laptop makes", "a new key"),
         [*new, *verb(theme, 104, 134, 122, "sends"), *sheet(138, 92, 64, 60, (*DEVICE[:2], "")), *sheet(143, 97, 54, 50, PLAIN), *key(152, 111), below_it(theme, 170, "tablet")],
         ("All your other devices get", "it. The lost phone does not.")),
        (("Its next sync encrypts", "your notes again"),
         [*new, *verb(theme, 104, 142, 122, ""), *server_has],
         ("The server replaces the", "old ones with these.")),
        (("The lost phone cannot", "read the new copies"),
         [*phone(12, 80, width=70, **lost), *key(17, 111, "old"), below_it(theme, 47, "lost phone"), *verb(theme, 88, 140, 122, ""), *cross(113, 122, 9), *server_has],
         ("It only has the old key, and", "the notes from before.")),
    ])


def send_file(theme):
    recorded = [*laptop(14, 84, width=62, height=70), *sound(23, 105, 44), *key(27, 122), below_it(theme, 45, "laptop")]
    return story(theme, "A recording goes from your laptop to your phone", [
        (("You record", "in a note"),
         [*laptop(48, 80, ("Meeting", ""), width=112, height=76, size=14), *sound(74, 127, 62), below_it(theme, 104, "laptop")],
         ("Your app saves the recording", "on your laptop.")),
        (("Your laptop cuts it up", "and encrypts it"),
         [*recorded, *verb(theme, 86, 138, 122, "encrypts"), *pieces(144, 89), below_it(theme, 171, "parts")],
         ("One new key locks all parts", "of this recording. The next", "recording gets another one.")),
        (("The parts go", "to the storage"),
         [*recorded, *verb(theme, 87, 134, 122, "uploads"), *storage(138, 74)],
         ("The storage never gets the", "key. If the connection breaks,", "only missing parts go again.")),
        (("The key comes", "with your notes"),
         [*server(8, 78, ("locked", "key"), width=66), *verb(theme, 80, 136, 122, "sends"), *phone(140, 76, width=62, height=92), *sound(148, 107, 46, LOST[1]), *key(153, 126), below_it(theme, 171, "phone")],
         ("Only your devices can unlock", "it. Now your phone can load", "the recording.")),
    ])


def open_file(theme):
    return story(theme, "Open a recording on your phone", [
        (("You tap", "the recording"),
         [*phone(70, 66, width=68, height=102), text(104, 96, "Meeting", PLAIN[2], 13, 600, "middle"), *sound(80, 115, 48, LOST[1]), *key(86, 133), below_it(theme, 104, "phone")],
         ("The phone has the name and", "the key, but not the sound yet.")),
        (("Your phone", "asks for a link"),
         [*phone(14, 80), *sound(22, 122, 36, LOST[1]), below_it(theme, 40, "phone"), *verb(theme, 72, 130, 108, "asks"), arrow(theme, 130, 138, 72, 138), text(101, 155, "gives", theme["ink"], 12.5, 600, "middle"), *server(136, 78, ("a link",), width=58, look=PLAIN)],
         ("The server gives links only", "to your devices. Each works", "for one hour.")),
        (("It downloads the parts", "and checks each one"),
         [*storage(8, 74), *verb(theme, 73, 140, 122, "downloads"), *phone(144, 76, width=58, height=92), *pieces(151, 91, (CIPHER, CIPHER, None), ("", "", ""), 44), *check(173, 100), *check(173, 123), below_it(theme, 173, "phone")],
         ("If somebody changed a part,", "your phone notices and throws", "it away.")),
        (("It plays before", "all parts are there"),
         [*phone(70, 66, width=68, height=102), *sound(80, 90, 48), *pieces(80, 104, (PLAIN, PLAIN, None), ("plays", "ready", ""), 48, 15), below_it(theme, 104, "phone")],
         ("Your phone decrypts each part", "as it comes. The rest arrives", "while you listen.")),
    ])


def delete_file(theme):
    return story(theme, "Delete a note with a recording", [
        (("You delete a note", "with a recording"),
         [*laptop(48, 80, ("Delete", "Meeting?"), width=112, height=76, size=15), below_it(theme, 104, "laptop")],
         ("Your other devices delete the", "note and the recording at", "their next sync.")),
        (("The storage keeps", "the parts for 30 days"),
         [*storage(73, 70, looks=(LOST,) * 3), text(104, 184, "30 days", theme["ink"], 13, 600, "middle")],
         ("It cannot read them. They", "wait in case one of your", "devices still needs them.")),
        (("Did your phone edit it?", "Then it comes back"),
         [*phone(10, 78, ("Meeting", "+ list"), width=66, height=88), below_it(theme, 43, "phone"), *verb(theme, 82, 134, 122, "keeps"), *storage(138, 74)],
         ("Your phone changed the note", "while it was offline. Within", "30 days, both can come back.")),
        (("If nothing needs them,", "the parts are deleted"),
         [*server(8, 78, ("e1 90", "3b 7c"), width=58), *verb(theme, 72, 134, 122, "deletes"), *storage(138, 74, looks=(None,) * 3), *cross(169, 131)],
         ("The server does it when the", "30 days are over.")),
    ])


def remove_device_files(theme):
    lost = dict(frame=LOST, look=LOST)
    return story(theme, "Remove a lost phone: your files", [
        (("You remove your", "lost phone"),
         [*laptop(22, 88, ("Remove", "phone?")), below_it(theme, 66, "laptop"), *phone(144, 80, **lost), below_it(theme, 170, "lost phone")],
         ("You do it on a device that", "you still have.")),
        (("The server refuses", "the lost phone"),
         [*phone(14, 80, **lost), below_it(theme, 40, "lost phone"), *verb(theme, 72, 130, 122, ""), text(101, 98, "asks", theme["ink"], 12.5, 600, "middle"), *cross(101, 122, 9), *server(136, 78, ("e1 90", "3b 7c"), width=58)],
         ("It gets no new links to your", "files. An old download link", "ends after one hour.")),
        (("New files", "get new keys"),
         [*laptop(14, 88, width=68), *key(20, 110, "new"), below_it(theme, 48, "laptop"), *verb(theme, 90, 134, 122, "uploads"), *storage(138, 69, rows=("5d 1b", "a7 44", "08 e3")), below_it(theme, 169, "new files")],
         ("Once a device knows of the", "removal, the lost phone gets", "no key of its new files.")),
        (("It could still open", "your older files"),
         [*phone(12, 80, width=70, **lost), *key(17, 111, "old"), below_it(theme, 47, "lost phone"), *verb(theme, 88, 134, 122, "opens"), *storage(138, 69, "a copy"), below_it(theme, 169, "older files")],
         ("It still has their keys. If", "somebody gives it a copy of", "the storage, it can open them.")),
    ])


def folder(theme, x, y, name, rows=(), look=PLAIN):
    """A folder of the example, which plays a device."""
    return [
        f'<path d="M{x} {y + 6}a5 5 0 0 1 5 -5h30l9 10h61a5 5 0 0 1 5 5v64a5 5 0 0 1 -5 5h-100a5 5 0 0 1 -5 -5Z" fill="{DEVICE[0]}" stroke="{DEVICE[1]}" stroke-width="1.5"/>',
        *sheet(x + 9, y + 21, 97, 55, look, rows),
        text(x + 57.5, y + 107, name, theme["ink"], 14, 600, "middle"),
    ]


def scene(theme, title, said, parts):
    """One step of "Run a server"."""
    frame = rect(1, 1, 758, 168, theme["box"], theme["line"])
    return picture(theme, 760, 170, title, said, [frame, *parts])


def run_server(theme):
    return scene(
        theme,
        "Start the server",
        "Docker starts bellhop-server, Postgres and a store for files on your computer. The server prints an invite for one account.",
        [
            *sheet(22, 42, 140, 70, PLAIN, ("docker compose",), 14),
            text(92, 138, "your terminal", theme["sub"], 13, 400, "middle"),
            *verb(theme, 172, 236, 77, "starts"),
            rect(246, 24, 306, 122, "none", theme["sub"], ' stroke-dasharray="4 3"'),
            *sheet(258, 42, 116, 70, SERVER, ("bellhop-server",), 13),
            *sheet(386, 42, 74, 70, SERVER, ("Postgres",), 13),
            *sheet(472, 42, 68, 70, SERVER, ("store", "for files"), 13),
            text(399, 135, "Docker", theme["sub"], 13, 400, "middle"),
            *verb(theme, 562, 622, 77, "prints"),
            *sheet(634, 48, 104, 58, KEY, ("invite",), 15),
            text(686, 138, "for one account", theme["sub"], 13, 400, "middle"),
        ],
    )


def run_account(theme):
    return scene(
        theme,
        "Create an account",
        "Folder one shows the invite to the server, which makes an account. The folder makes the key and prints 24 words.",
        [
            *sheet(48, 30, 100, 92, KEY, ("river", "candle", "window", "\u2026"), 13),
            text(98, 146, "24 words, keep them", theme["sub"], 13, 400, "middle"),
            *verb(theme, 312, 164, 77, "prints"),
            *folder(theme, 324, 34, "folder one"),
            *key(352, 72, "key"),
            *verb(theme, 452, 592, 77, "shows the invite"),
            *sheet(604, 42, 116, 70, SERVER, ("new", "account"), 14),
            text(662, 138, "server", theme["sub"], 13, 400, "middle"),
        ],
    )


def run_pair(theme):
    return scene(
        theme,
        "Add the second device",
        "Both folders show the digits 482913. You compare them and answer y. Then folder one sends the key to folder two through the server, locked.",
        [
            *folder(theme, 48, 34, "folder one", ("482913",)),
            text(366, 51, "Same digits?", theme["ink"], 14, 600, "middle"),
            *sheet(424, 34, 30, 24, CIPHER, ("y",), 14),
            *verb(theme, 180, 580, 98, ""),
            text(380, 126, "the key goes through the server, locked", theme["ink"], 13, 600, "middle"),
            *key(350, 87, "key"),
            *folder(theme, 596, 34, "folder two", ("482913",)),
        ],
    )


def run_sync(theme):
    return scene(
        theme,
        "Sync a note",
        "Folder one uploads note.txt with the text hello. The server stores unreadable bytes. Folder two downloads the note.",
        [
            *folder(theme, 48, 34, "folder one", ("note.txt", "hello")),
            *verb(theme, 176, 296, 77, "uploads"),
            *server(310, 30, BYTES[:2], width=140, height=94),
            text(380, 141, "it cannot read this", theme["sub"], 13, 400, "middle"),
            *verb(theme, 464, 584, 77, "downloads"),
            *folder(theme, 596, 34, "folder two", ("note.txt", "hello")),
        ],
    )


for name, theme in THEMES.items():
    for file, draw in (
        ("comparison", comparison),
        ("comparison-files", files_comparison),
        ("which-one", which_one),
        ("sync", sync),
        ("run-server", run_server),
        ("run-account", run_account),
        ("run-pair", run_pair),
        ("run-sync", run_sync),
        ("add-device", add_device),
        ("lose-devices", recover),
        ("remove-device", remove_device),
        ("app-parts", app_parts),
        ("send-file", send_file),
        ("open-file", open_file),
        ("delete-file", delete_file),
        ("remove-device-files", remove_device_files),
    ):
        (DOCS / f"{file}-{name}.svg").write_text(draw(theme))
