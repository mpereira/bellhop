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
    """A full, half or empty circle for 2, 1 or 0, and a question mark for None."""
    if value is None:
        return text(x, y + 6, "?", color, 17, 600, "middle")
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
    ("Server cannot read user data", [2, 2, 2, 1, 0, 2]),
    ("Conflicting edits: none lost silently", [1, 1, 1, 1, 0, 1]),
    # docs/comparison.md has the sources for this one.
    ("Re-uploads after a server restore", [2, 1, 0, 0, None, 0]),
    ("Recovery after losing every device", [2, 2, 2, 0, 0, 2]),
    ("Rotates keys when removing a device", [2, 0, 2, 1, 0, 0]),
    ("Syncs images and other large files", [2, 1, 2, 1, 1, 0]),
    ("Record version history", [0, 2, 1, 0, 0, 0]),
    ("Sharing between users", [0, 2, 2, 1, 1, 0]),
    ("Real-time server push", [0, 1, 2, 2, 2, 0]),
    ("Proven in production apps", [0, 2, 0, 0, 2, 2]),
]

MARKS = ((2, "Included"), (1, "Partly"), (0, "Not included"), (None, "Not found in docs or code"))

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
    ("Hides file contents and names", [2, 2, 2, 2, 2, 2]),
    ("Hides exact file size (padding)", [2, 2, 0, 0, 0, 0]),
    ("Streaming playback while downloading", [2, 0, 0, 1, 2, 1]),
    ("Files can stay only on the server", [2, 2, 1, 2, 2, 1]),
    ("Resumable uploads", [2, 0, 0, 1, 1, 1]),
    ("Rotates key on device/user removal", [2, 0, 2, 0, 0, 0]),
    ("Re-encrypts old files on removal", [0, 0, 0, 0, 0, 0]),
    ("Self-hosted file store", [2, 2, 2, 2, 0, 2]),
    ("Library for your own app", [2, 2, 2, 0, 1, 2]),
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
            f"{name} {'not found' if value is None else ('no', 'partly', 'yes')[value]}"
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
    ("Can the server read user data?", "PowerSync", "Backed by a company"),
    ("Should the sync engine own your tables?", "Syncular", "Full SQL sync; you manage the keys"),
    ("Do you need something battle-tested?", "Etebase", "Proven in production, no key rotation"),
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


# The colors of the things in the Mermaid diagrams, as (fill, line, ink). They
# also differ in lightness, so a shape or a word is enough without color.
DEVICE = ("#dbeafe", "#2563eb", "#1e3a8a")
SERVER = ("#5b21b6", "#a78bfa", "#ffffff")
CIPHER = ("#6ee7b7", "#047857", "#064e3b")
KEY = ("#fde047", "#a16207", "#422006")
PLAIN = ("#ffffff", "#6b7280", "#1f2937")
LOST = ("#e5e7eb", "#6b7280", "#4b5563")
STOP = "#dc2626"
DASHED = ' stroke-dasharray="4 3"'
NOTE = ("Shopping", "milk", "bread")
BYTES = ("02 9f 3a c0", "7e 51 d8 b4", "0e 66 a1 2c")
STEP, STEP_GAP, STEP_HEIGHT = 208, 16, 264


def lines(x, y, rows, color, size=13, step=17, **style):
    return [text(x, y + step * i, row, color, size, **style) for i, row in enumerate(rows)]


def border(look):
    """What is lost, or waits to be deleted, has a dashed one."""
    return f'stroke="{look[1]}" stroke-width="1.5"' + (DASHED if look[:2] == LOST[:2] else "")


def sheet(x, y, width, height, look, rows=(), size=13, weight=600):
    """Something with a few lines in its middle: a screen, a sheet of paper or a server."""
    step = size + 4
    first = y + height / 2 - step * (len(rows) - 1) / 2 + size * 0.36
    middle = dict(size=size, step=step, weight=weight, anchor="middle")
    return [
        f'<rect x="{x}" y="{y}" width="{width}" height="{height}" rx="5" fill="{look[0]}" {border(look)}/>',
        *lines(x + width / 2, first, rows, look[2], **middle),
    ]


def laptop(x, y, rows=(), look=PLAIN, frame=DEVICE, width=88, height=66, size=13):
    return [
        f'<path d="M{x - 9} {y + height + 9}H{x + width + 9}L{x + width} {y + height}H{x}Z" fill="{frame[0]}" {border(frame)}/>',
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


def sound(x, y, width=54, there=True):
    """A recording: a play button and a wave, or an empty button and a dotted line when it is not there yet."""
    color = PLAIN[2]
    if not there:
        return [
            f'<path d="M{x + 1} {y - 6}L{x + 10} {y}L{x + 1} {y + 6}Z" fill="none" stroke="{color}" stroke-width="1.5" stroke-linejoin="round"/>',
            f'<path d="M{x + 17} {y}H{x + width}" stroke="{color}" stroke-width="2.4" stroke-linecap="round" stroke-dasharray="0.1 5"/>',
        ]
    heights = (6, 12, 18, 10, 16, 8, 14, 6)
    step = (width - 14) / len(heights)
    bars = "".join(
        f"M{x + 17 + step * i:.1f} {y - high / 2}v{high}" for i, high in enumerate(heights)
    )
    return [
        f'<path d="M{x} {y - 7}L{x + 11} {y}L{x} {y + 7}Z" fill="{color}"/>',
        f'<path d="{bars}" fill="none" stroke="{color}" stroke-width="2.4" stroke-linecap="round"/>',
    ]


def pieces(x, y, looks=(CIPHER,) * 3, rows=("9f 3a", "7e 51", "c4 08"), width=54, height=19, gone=LOST[1]):
    """The parts of a file, one below the other. A part without a look is not there yet."""
    drawn = []
    for i, (look, row) in enumerate(zip(looks, rows)):
        top = y + (height + 4) * i
        drawn += (
            sheet(x, top, width, height, look, (row,), 12)
            if look
            else [
                f'<rect x="{x}" y="{top}" width="{width}" height="{height}" rx="5" fill="none" '
                f'stroke="{gone}" stroke-width="1.5"{DASHED}/>'
            ]
        )
    return drawn


def storage(x, y, name="file store", **parts):
    """Where encrypted file parts are stored. Separate from bellhop-server."""
    return [
        *sheet(x, y, 62, 98, SERVER),
        text(x + 31, y + 16, name, SERVER[2], 12, 600, "middle"),
        *pieces(x + 6, y + 24, width=50, gone=SERVER[2], **parts),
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
    # Red is as dark as a dark page for somebody who cannot see red, so it has a white edge.
    strokes = f"M{x - size} {y - size}L{x + size} {y + size}M{x + size} {y - size}L{x - size} {y + size}"
    return [
        f'<path d="{strokes}" stroke="{color}" stroke-width="{width}" stroke-linecap="round"/>'
        for color, width in (("#ffffff", 7), (STOP, 4))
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


def sync(theme, back=False):
    """A note goes to the phone. With `back`, an edit goes from the phone to the laptop."""
    ink, sub = theme["ink"], theme["sub"]
    middle = dict(anchor="middle")
    # A new line, as in a diff: green, and also with a plus and a bar.
    rows, new = (("Shopping", "milk", "bread", ""), "+ butter") if back else (NOTE, "")
    ways = (((340, 240), "downloads"), ((690, 550), "uploads")) if back else (((240, 340), "uploads"), ((550, 690), "downloads"))
    left = ("You write a note in the app.", "Bellhop encrypts it locally.")
    right = ("Bellhop decrypts the note.", "Your app displays it.")
    if back:
        left = ("Bellhop decrypts the edit.", "Your app displays it.")
        right = ("You add butter in the app.", "Bellhop encrypts it locally.")

    def line(x, y, width):
        return [
            rect(x, y, width, 22, "#bbf7d0", "none"),
            f'<rect x="{x}" y="{y}" width="5" height="22" fill="#15803d"/>',
            text(x + width / 2, y + 16.5, new, "#14532d", 16, 800, "middle"),
        ]

    parts = [
        text(140, 26, "Your laptop", ink, 16, 600, "middle"),
        text(445, 26, "The server", ink, 16, 600, "middle"),
        text(750, 26, "Your phone", ink, 16, 600, "middle"),
        *laptop(60, 46, rows, width=160, height=112, size=16),
        *verb(theme, *ways[0][0], 102, ways[0][1]),
        *sheet(355, 46, 180, 121, SERVER),
        *sheet(371, 62, 148, 89, CIPHER, ("c4 08 b7 2e", "13 a6 f0 4b", "7d 52 e9 06") if back else BYTES, 16),
        *verb(theme, *ways[1][0], 102, ways[1][1]),
        *phone(702, 40, rows, width=96, height=134, size=16),
        *((*line(66, 122, 148), *line(707, 128, 86)) if back else ()),
        *key(92, 184, "has the key"),
        *key(400, 184),
        *cross(418, 195, 8),
        text(444, 199.5, "no key", ink, 13, 600),
        *key(702, 184, "has the key"),
        *lines(140, 234, left, sub, 14, 19, **middle),
        *lines(445, 234, ("Stores opaque ciphertext.", f"Cannot read the {'edit' if back else 'note'}."), sub, 14, 19, **middle),
        *lines(750, 234, right, sub, 14, 19, **middle),
    ]
    if back:
        said = (
            "You add butter to the note on your phone, and Bellhop encrypts the edit before upload. The server stores "
            "opaque bytes and never sees the account key. Your laptop decrypts it and shows the same new line."
        )
        return picture(theme, 890, 268, "An edit goes from the phone back to the laptop", said, parts)
    said = (
        "You write a note on your laptop, and Bellhop encrypts it before upload. The server stores opaque bytes "
        "and never sees the account key. Your phone has the key, so it decrypts and shows the same note."
    )
    return picture(theme, 890, 268, "A note goes from a laptop to a phone", said, parts)


def app_parts(theme):
    """Where an app can have its records, what the developer implements for each, and what Bellhop brings."""
    ink, sub, own = theme["ink"], theme["sub"], dict(fill="none", stroke=theme["line"])

    def call(y, name, below, is_yours):
        fill, stroke, color = KEY if is_yours else (theme["hi"], theme["mark"], theme["hi_ink"])
        return [
            rect(218, y, 250, 54, fill, stroke),
            f'<text x="343" y="{y + 23}" fill="{color}" font-size="14" font-weight="600" text-anchor="middle" '
            f'font-family="ui-monospace,SFMono-Regular,Menlo,Consolas,monospace">{name}</text>',
            text(343, y + 41, below, color, 12.5, 400, "middle"),
        ]

    rows = [
        (86, "Nothing yet", "no database, no files", "bellhop.kv()", "Bellhop keeps the records", False),
        (152, "A folder of files", "other programs use it too", "bellhop.synced_folder()", "you implement FolderStore", True),
        (218, "Your own database", "any storage you like", "trait RecordStore", "you implement it", True),
        (308, "OS keychain", "holds the keys", "trait SecretStore", "you always implement it", True),
    ]
    parts = [
        rect(1, 38, 654, 410, **own),
        rect(709, 38, 180, 410, **own),
        text(328, 24, "Your app, on each device", ink, 16, 600, "middle"),
        text(799, 24, "The server", ink, 16, 600, "middle"),
        rect(10, 48, 472, 240, "none", theme["sub"], ' stroke-dasharray="5 4"'),
        text(246, 72, "Your records: pick one for each collection", ink, 14, 600, "middle"),
        rect(520, 86, 122, 342, theme["hi"], theme["mark"]),
        text(581, 252, "bellhop-sync", theme["hi_ink"], 14, 600, "middle"),
        *lines(581, 272, ("client library,", "encrypts and syncs"), theme["hi_ink"], 12.5, anchor="middle"),
        *box(theme, 22, 374, 166, "Your screens", "devices, status, errors"),
        *call(374, "start_sync(), status()", "your app calls Bellhop", False),
        *box(theme, 724, 86, 150, "Reverse proxy", "HTTPS (nginx/Caddy)"),
        *box(theme, 724, 176, 150, "bellhop-server", "stores ciphertext", hi=True),
        *box(theme, 724, 266, 150, "Postgres 18", "encrypted rows"),
        *box(theme, 724, 356, 150, "File store", "optional, for large files"),
        arrow(theme, 799, 143, 799, 173),
        arrow(theme, 799, 233, 799, 263),
        text(682, 103, "HTTPS", sub, 11.5, 600, "middle"),
        both(theme, 645, 721, 113),
        both(theme, 645, 721, 383),
        text(682, 373, "parts", sub, 11.5, 600, "middle"),
    ]
    for y, have, about, name, below, is_yours in rows:
        parts += [*box(theme, 22, y, 166, have, about), arrow(theme, 191, y + 27, 215, y + 27)]
        parts += [*call(y, name, below, is_yours), both(theme, 471, 517, y + 27)]
    parts += [arrow(theme, 191, 401, 215, 401), both(theme, 471, 517, 401)]
    said = (
        "Your app picks one place for each collection of records. With nothing yet, it calls bellhop.kv() and Bellhop "
        "keeps the records. For a folder of files, it calls bellhop.synced_folder() and implements FolderStore. For its own "
        "database, it implements RecordStore. It always implements SecretStore for the OS keychain. Its screens call "
        "start_sync() and status(). bellhop-sync talks HTTPS through a reverse proxy to bellhop-server, which stores "
        "encrypted rows in Postgres, and moves the encrypted parts of large files to an optional file store."
    )
    return picture(theme, 890, 450, "What you implement and what Bellhop brings", said, parts)


def padlock(x, y, shut):
    """A padlock around the point x, y."""
    up = 0 if shut else 5
    right = f"V{y - 2}" if shut else ""
    fill, _, ink = PLAIN
    ring = f'<path d="M{x - 8} {y - 1}V{y - 9 - up}a8 8 0 0 1 16 0{right}" fill="none" stroke-linecap="round"'
    return [
        f'{ring} stroke="{ink}" stroke-width="6"/>{ring} stroke="{fill}" stroke-width="3"/>',
        f'<rect x="{x - 14}" y="{y - 2}" width="28" height="21" rx="4" fill="{fill}" stroke="{ink}" stroke-width="1.5"/>',
        f'<circle cx="{x}" cy="{y + 8}" r="3.2" fill="{ink}"/>',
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
        ("New phone scans a pairing code",
         [*laptop(36, 80), *code(62, 95), *verb(theme, 334, 148, 114, "scans"), *phone(345, 70)],
         ("The code is single-use and is not your account key.", "Keep it private.")),
        ("Phone sends its public key",
         [*laptop(36, 80), arrow(theme, 158, 114, 138, 114), *through_server(padlock(223, 120, False)),
          arrow(theme, 336, 114, 288, 114), *phone(345, 70)],
         ("Like an open padlock: anyone can lock it,", "but only your phone can unlock it.")),
        ("Compare six digits, confirm on laptop",
         [*laptop(36, 80, digits, size=17), text(223, 104, "Match?", ink, 14, 600, "middle"),
          *sheet(199, 115, 48, 24, CIPHER, ("Yes",), 13), *phone(345, 70, digits, size=17)],
         ("If they differ, cancel: someone swapped the key.", "A fake key matches by chance once in a million.")),
        ("Laptop seals the key to the phone",
         [*laptop(36, 80), *key(47, 102, "key"), arrow(theme, 138, 114, 158, 114),
          *through_server([*sheet(176, 96, 94, 56, KEY), *key(179, 100, "key"), *padlock(253, 126, True)]),
          arrow(theme, 288, 114, 336, 114), *phone(345, 70), *key(353, 101)],
         ("The server relays the box without opening it.", "Your phone unlocks it and saves the key.")),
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
        (("Write down your", "24 recovery words"),
         [*sheet(60, 76, 88, 108, KEY, words)],
         ("Store them safely. Anyone with", "these words can read your", "notes.")),
        (("Later, all your", "devices are gone"),
         [*laptop(22, 88, frame=LOST, look=LOST), *phone(144, 80, frame=LOST, look=LOST), *cross(66, 121), *cross(170, 122)],
         ("The server still holds your", "encrypted notes.")),
        (("Enter the words on", "a new phone"),
         [*sheet(14, 76, 76, 108, KEY, words, 12), *verb(theme, 97, 139, 122, "type"), *phone(144, 80, ("river", "candle", "\u2026"), size=11), below_it(theme, 170, "new phone")],
         ("This removes the lost devices", "in the same step.")),
        (("Your notes", "are back"),
         [*server(12, 78, ("9f 3a", "7e 51"), width=58), *verb(theme, 76, 140, 122, "downloads"), *phone(144, 80, ("milk", "bread"), size=12), below_it(theme, 170, "new phone")],
         ("It decrypts them and shows", "new recovery words. Old ones", "stop working once confirmed.")),
    ])


def remove_device(theme):
    lost = dict(frame=LOST, look=LOST)
    new = [*laptop(14, 88, width=80), *key(22, 110, "new"), below_it(theme, 54, "laptop")]
    server_has = server(146, 78, ("c4 08", "b7 2e"), width=54)
    return story(theme, "Remove a lost phone", [
        (("Remove the lost", "phone"),
         [*laptop(22, 88, ("Remove", "phone?")), below_it(theme, 66, "laptop"), *phone(144, 80, **lost), below_it(theme, 170, "lost phone")],
         ("Do this from a device you", "still control.")),
        (("Your laptop rotates", "the account key"),
         [*new, *verb(theme, 104, 134, 122, "sends"), *sheet(138, 92, 64, 60, (*DEVICE[:2], "")), *sheet(143, 97, 54, 50, PLAIN), *key(152, 111), below_it(theme, 170, "tablet")],
         ("Remaining devices get the", "new key. The lost phone", "does not.")),
        (("Next sync re-encrypts", "your notes"),
         [*new, *verb(theme, 104, 142, 122, ""), *server_has],
         ("The server replaces old", "versions with new ones.")),
        (("The lost phone cannot", "read new versions"),
         [*phone(12, 80, width=70, **lost), *key(17, 111, "old"), below_it(theme, 47, "lost phone"), *verb(theme, 88, 140, 122, ""), *cross(113, 122, 9), *server_has],
         ("It keeps the old key and", "notes synced earlier.")),
    ])


def send_file(theme):
    recorded = [*laptop(14, 84, width=62, height=70), *sound(23, 105, 44), *key(27, 122), below_it(theme, 45, "laptop")]
    return story(theme, "A recording goes from your laptop to your phone", [
        (("Record audio", "in a note"),
         [*laptop(48, 80, ("Meeting", ""), width=112, height=76, size=14), *sound(74, 127, 62), below_it(theme, 104, "laptop")],
         ("Your app saves the audio", "on your laptop.")),
        (("Split and encrypt", "into parts"),
         [*recorded, *verb(theme, 86, 138, 122, "encrypts"), *pieces(144, 89), below_it(theme, 171, "parts")],
         ("Each file gets its own key", "covering all its parts.")),
        (("Upload parts to", "the file store"),
         [*recorded, *verb(theme, 87, 134, 122, "uploads"), *storage(138, 74)],
         ("It never sees the key.", "Interrupted uploads resume", "missing parts only.")),
        (("Sync the file key", "with your notes"),
         [*server(8, 78, ("locked", "key"), width=66), *verb(theme, 80, 136, 122, "sends"), *phone(140, 76, width=62, height=92), *sound(148, 107, 46, there=False), *key(153, 126), below_it(theme, 171, "phone")],
         ("Only your devices can", "unlock it and fetch the", "recording.")),
    ])


def film(x, y, width=54, there=True):
    """A video. Without its frame filled, it is only on the server."""
    height = width * 0.62
    fill, stroke, ink = PLAIN if there else ("none", *LOST[1:])
    middle, across = x + width / 2, y + height / 2
    holes = "".join(
        f'<rect x="{x + 4 + i * (width - 12) / 3:.1f}" y="{at:.1f}" width="4" height="3" fill="{ink}"/>'
        for i in range(4)
        for at in (y + 2.5, y + height - 5.5)
    )
    dash = "" if there else DASHED
    return [
        f'<rect x="{x}" y="{y}" width="{width}" height="{height:.1f}" rx="3" fill="{fill}" stroke="{stroke}" stroke-width="1.5"{dash}/>',
        holes,
        f'<path d="M{middle - 5} {across - 7}l12 7l-12 7Z" fill="{ink if there else "none"}" stroke="{ink}" stroke-width="1.5" stroke-linejoin="round"/>',
    ]


def large_file(theme):
    """A video that a phone lists, plays and lets go of."""
    return story(theme, "A large file on a device with little room", [
        (("Put a video", "in the folder"),
         [*laptop(14, 84, width=66, height=66), *film(22, 100, 50), below_it(theme, 47, "laptop"), *verb(theme, 88, 134, 120, "uploads"), *storage(138, 74)],
         ("Bellhop encrypts it and", "sends it in parts, after", "your notes.")),
        (("Your phone lists it,", "without a download"),
         [*phone(68, 66, width=72, height=102), *film(78, 82, 52, there=False), text(104, 132, "trip.mov", PLAIN[2], 11.5, 600, "middle"), text(104, 148, "1.2 GB", PLAIN[2], 11.5, 400, "middle"), below_it(theme, 104, "phone")],
         ("The app decides which", "files come by themselves.")),
        (("Play it from", "the server"),
         [*storage(8, 74), *verb(theme, 73, 134, 122, "plays"), *phone(138, 74, width=64, height=94), *film(144, 88, 52), *check(170, 139), below_it(theme, 170, "phone")],
         ("Only the parts you watch", "come down. Each one is", "checked first.")),
        (("Free the room,", "keep the file"),
         [*phone(10, 74, width=64, height=94), *film(16, 88, 52, there=False), *lines(42, 138, ("1.2 GB", "free"), PLAIN[2], 11.5, 14, weight=600, anchor="middle"), below_it(theme, 42, "phone"), *verb(theme, 80, 134, 122, "keeps"), *storage(138, 74)],
         ("After a download: the server", "confirms every part, and", "then the phone lets go.")),
    ])


def open_file(theme):
    return story(theme, "Play a recording that is not on your phone", [
        (("Tap the", "recording"),
         [*phone(70, 66, width=68, height=102), text(104, 96, "Meeting", PLAIN[2], 13, 600, "middle"), *sound(80, 115, 48, there=False), *key(86, 133), below_it(theme, 104, "phone")],
         ("Your phone has its name", "and key. The audio is on", "the server.")),
        (("Request a", "presigned URL"),
         [*phone(14, 80), *sound(22, 122, 36, there=False), below_it(theme, 40, "phone"), *verb(theme, 72, 130, 108, "asks"), arrow(theme, 130, 138, 72, 138), text(101, 155, "signs", theme["ink"], 12.5, 600, "middle"), *server(136, 78, ("URL",), width=58, look=PLAIN)],
         ("Only signed-in devices get", "links. Each expires after", "one hour.")),
        (("Get one part,", "and verify it"),
         [*storage(8, 74), *verb(theme, 73, 140, 122, "sends"), *phone(144, 76, width=58, height=92), *pieces(151, 91, (CIPHER, None, None), ("", "", ""), 44), *check(173, 100), below_it(theme, 173, "phone")],
         ("The part that plays first.", "Its hash must match, or", "your app gets no byte.")),
        (("Play, and get", "the next one"),
         [*phone(70, 66, width=68, height=102), *sound(80, 90, 48), *pieces(80, 104, (PLAIN, PLAIN, None), ("plays", "ready", ""), 48, 15), below_it(theme, 104, "phone")],
         ("The last few parts stay in", "memory. Nothing goes to", "the disk.")),
    ])


def delete_file(theme):
    return story(theme, "Delete a recording", [
        (("Delete the", "recording"),
         [*laptop(48, 80, ("Delete", "Meeting?"), width=112, height=76, size=15), below_it(theme, 104, "laptop")],
         ("Your app deletes the file,", "and tells Bellhop. The next", "sync tells other devices.")),
        (("Your phone keeps", "a backup"),
         [*phone(10, 78, width=66, height=88), *sound(20, 122, 46, there=False), below_it(theme, 43, "phone"), *verb(theme, 82, 128, 122, "moves"), *sheet(134, 88, 68, 66, PLAIN), *sound(143, 121, 50), below_it(theme, 168, "backup")],
         ("Before its file goes, it", "moves to your app's", "backups on the phone.")),
        (("The file store keeps", "parts for 30 days"),
         [*storage(73, 70, looks=(LOST,) * 3), text(104, 184, "30 days", theme["ink"], 13, 600, "middle")],
         ("Still encrypted. Until then", "a record can name the file", "again.")),
        (("After 30 days,", "purge deletes them"),
         [*server(8, 78, ("e1 90", "3b 7c"), width=58), *verb(theme, 72, 134, 122, "deletes"), *storage(138, 74, looks=(None,) * 3), *cross(169, 131)],
         ("Once no record names it,", "the purge command", "removes the parts.")),
    ])


def remove_device_files(theme):
    lost = dict(frame=LOST, look=LOST)
    return story(theme, "Remove a lost phone: your files", [
        (("Remove the lost", "phone"),
         [*laptop(22, 88, ("Remove", "phone?")), below_it(theme, 66, "laptop"), *phone(144, 80, **lost), below_it(theme, 170, "lost phone")],
         ("Do this from a device you", "still control.")),
        (("The server revokes", "access"),
         [*phone(14, 80, **lost), below_it(theme, 40, "lost phone"), *verb(theme, 72, 130, 122, ""), text(101, 98, "asks", theme["ink"], 12.5, 600, "middle"), *cross(101, 122, 9), *server(136, 78, ("e1 90", "3b 7c"), width=58)],
         ("No new links are issued.", "Existing download links", "expire after one hour.")),
        (("New files get", "new keys"),
         [*laptop(14, 88, width=68), *key(20, 110, "new"), below_it(theme, 48, "laptop"), *verb(theme, 90, 134, 122, "uploads"), *storage(138, 69, rows=("5d 1b", "a7 44", "08 e3")), below_it(theme, 169, "new files")],
         ("Once a device learns of the", "removal, the lost phone", "cannot get new file keys.")),
        (("Older files remain", "readable to it"),
         [*phone(12, 80, width=70, **lost), *key(17, 111, "old"), below_it(theme, 47, "lost phone"), *verb(theme, 88, 134, 122, "opens"), *storage(138, 69, "a copy"), below_it(theme, 169, "older files")],
         ("Old files are not re-encrypted.", "With a copy of the file store,", "it can still decrypt them.")),
    ])


def folder(theme, x, y, name, rows=(), look=PLAIN):
    """A folder of the example, which plays a device."""
    return [
        f'<path d="M{x} {y + 6}a5 5 0 0 1 5 -5h30l9 10h61a5 5 0 0 1 5 5v64a5 5 0 0 1 -5 5h-100a5 5 0 0 1 -5 -5Z" fill="{DEVICE[0]}" stroke="{DEVICE[1]}" stroke-width="1.5"/>',
        *sheet(x + 9, y + 21, 97, 55, look, rows),
        text(x + 57.5, y + 107, name, theme["ink"], 14, 600, "middle"),
    ]


def scene(theme, title, said, parts):
    """One step of "Run a server" or of docs/deploy.md."""
    frame = rect(1, 1, 758, 168, theme["box"], theme["line"])
    return picture(theme, 760, 170, title, said, [frame, *parts])


def run_server(theme):
    return scene(
        theme,
        "Start the server",
        "Docker starts bellhop-server and Postgres locally using bellhop.toml. The server listens on port 2355.",
        [
            *sheet(28, 42, 128, 70, PLAIN, ("bellhop.toml",), 14),
            *under(theme, 92, "configuration"),
            *verb(theme, 168, 252, 77, "configures"),
            *inside(theme, 264, 16, 268, 140, "Docker on your machine"),
            *sheet(280, 42, 126, 70, SERVER, ("bellhop-server",), 13.5),
            arrow(theme, 411, 77, 433, 77),
            *sheet(438, 42, 80, 70, SERVER, ("Postgres",), 13.5),
            *verb(theme, 640, 544, 77, "port 2355"),
            *phone(654, 26, width=60, height=94),
            *under(theme, 684, "your app"),
        ],
    )


def run_account(theme):
    return scene(
        theme,
        "Create an account",
        "Folder one submits the invite code to create an account, generates the account key, and prints 24 recovery words.",
        [
            *sheet(48, 30, 100, 92, KEY, ("river", "candle", "window", "\u2026"), 13),
            text(98, 146, "recovery words, keep them", theme["sub"], 13, 400, "middle"),
            *verb(theme, 312, 164, 77, "prints"),
            *folder(theme, 324, 34, "folder one"),
            *key(352, 72, "key"),
            *verb(theme, 452, 592, 77, "sends invite"),
            *sheet(604, 42, 116, 70, SERVER, ("new", "account"), 14),
            text(662, 138, "server", theme["sub"], 13, 400, "middle"),
        ],
    )


def run_pair(theme):
    return scene(
        theme,
        "Add the second device",
        "Both folders show the digits 482913. Confirm with y, and folder one sends the encrypted account key to folder two via the server.",
        [
            *folder(theme, 48, 34, "folder one", ("482913",)),
            text(366, 51, "Match?", theme["ink"], 14, 600, "middle"),
            *sheet(424, 34, 30, 24, CIPHER, ("y",), 14),
            *verb(theme, 180, 580, 98, ""),
            text(380, 126, "key relayed encrypted through the server", theme["ink"], 13, 600, "middle"),
            *key(350, 87, "key"),
            *folder(theme, 596, 34, "folder two", ("482913",)),
        ],
    )


def run_sync(theme):
    return scene(
        theme,
        "Sync a note",
        "Folder one uploads note.txt containing hello. The server stores opaque ciphertext. Folder two downloads and decrypts the note.",
        [
            *folder(theme, 48, 34, "folder one", ("note.txt", "hello")),
            *verb(theme, 176, 296, 77, "uploads"),
            *server(310, 30, BYTES[:2], width=140, height=94),
            text(380, 141, "cannot read this", theme["sub"], 13, 400, "middle"),
            *verb(theme, 464, 584, 77, "downloads"),
            *folder(theme, 596, 34, "folder two", ("note.txt", "hello")),
        ],
    )


def under(theme, x, *rows):
    """What to know about the thing above it."""
    return lines(x, 137 if len(rows) == 2 else 143, rows, theme["sub"], 13, 16, anchor="middle")


def inside(theme, x, y, width, height, name):
    """A dashed frame around what belongs together, with its name at the bottom."""
    return [
        rect(x, y, width, height, "none", theme["sub"], DASHED),
        text(x + width / 2, y + height - 9, name, theme["sub"], 13, 400, "middle"),
    ]


def deploy_get(theme):
    return scene(
        theme,
        "Get the files",
        "Download the release archive from GitHub. It unpacks to the bellhop folder: .env holds your domain and version, bellhop.toml holds settings, and secrets.toml starts empty.",
        [
            *sheet(40, 42, 130, 70, PLAIN, ("release", "tar.gz"), 14),
            *under(theme, 105, "GitHub"),
            *verb(theme, 182, 268, 77, "download"),
            *inside(theme, 280, 16, 440, 140, "the bellhop folder on your server"),
            *sheet(296, 26, 126, 30, PLAIN, (".env",), 13.5),
            *sheet(296, 62, 126, 30, SERVER, ("bellhop.toml",), 13.5),
            *sheet(296, 98, 126, 30, KEY, ("secrets.toml",), 13.5),
            *lines(436, 46, ("your domain and version",), theme["ink"], 13.5),
            *lines(436, 82, ("server settings, explicit with no defaults",), theme["ink"], 13.5),
            *lines(436, 118, ("empty until you add a secret",), theme["ink"], 13.5),
        ],
    )


def deploy_name(theme):
    return scene(
        theme,
        "Set your address",
        "A phone connects to sync.example.com. DNS routes it to your server, and .env declares the same domain.",
        [
            *phone(60, 26, width=60, height=94),
            *under(theme, 90, "a user\u2019s phone"),
            *verb(theme, 138, 318, 74, "sync.example.com"),
            text(228, 94, "DNS points here", theme["sub"], 13, 400, "middle"),
            *inside(theme, 332, 16, 380, 140, "your server"),
            *sheet(366, 40, 312, 74, PLAIN, (".env", "DOMAIN=sync.example.com"), 14.5),
        ],
    )


def deploy_docker(theme):
    return scene(
        theme,
        "Start it with Docker",
        "Docker Compose runs five services. Devices connect over HTTPS to the reverse proxy, backed by bellhop-server and Postgres. Daily jobs run purge and database backups.",
        [
            *phone(24, 34, width=52, height=82),
            *under(theme, 50, "devices"),
            *verb(theme, 86, 152, 77, "HTTPS"),
            *inside(theme, 162, 12, 580, 146, "Docker on your server"),
            *sheet(176, 46, 102, 62, SERVER, ("Caddy proxy",), 13),
            arrow(theme, 283, 77, 305, 77),
            *sheet(310, 46, 118, 62, SERVER, ("bellhop-server",), 13),
            arrow(theme, 433, 77, 455, 77),
            *sheet(460, 46, 84, 62, SERVER, ("Postgres",), 13),
            text(648, 38, "both run daily", theme["sub"], 13, 400, "middle"),
            *sheet(568, 46, 72, 62, SERVER, ("purge", "old data"), 12.5),
            *sheet(652, 46, 76, 62, CIPHER, ("backup", "of Postgres"), 12.5),
        ],
    )


def deploy_invite(theme):
    return scene(
        theme,
        "Invite a user",
        "The server prints a single-use invite code. Send it to a user, who enters it with your server URL to create an account.",
        [
            *sheet(36, 42, 116, 70, SERVER, ("your server",), 14),
            *verb(theme, 162, 226, 77, "prints"),
            *sheet(238, 48, 104, 58, KEY, ("invite",), 15),
            *under(theme, 290, "single-use"),
            *verb(theme, 354, 446, 77, "send to user"),
            *phone(460, 22, width=66, height=98, rows=("URL", "invite"), look=KEY, size=12.5),
            *under(theme, 493, "new user"),
            *verb(theme, 538, 602, 77, "creates"),
            *sheet(614, 42, 112, 70, SERVER, ("one", "account"), 14),
        ],
    )


def deploy_files(theme):
    return scene(
        theme,
        "Allow images and files",
        "The server holds the file store credentials and signs presigned URLs. Devices upload encrypted file parts directly to the file store.",
        [
            *phone(40, 34, width=60, height=86),
            *under(theme, 70, "a device"),
            *verb(theme, 292, 112, 46, "1. presigned URL"),
            *sheet(304, 18, 124, 58, SERVER, ("bellhop-server",), 13.5),
            *key(434, 36, "file store key"),
            *verb(theme, 112, 600, 106, "2. encrypted file parts"),
            *storage(612, 32, "file store"),
            *under(theme, 643, "S3-compatible"),
        ],
    )


def deploy_install(theme):
    return scene(
        theme,
        "Install the program",
        "Download the release archive from GitHub. Install bellhop-server to /usr/local/bin; the remaining files configure systemd and nginx.",
        [
            *sheet(40, 42, 130, 70, PLAIN, ("release", "tar.gz"), 14),
            *under(theme, 105, "GitHub"),
            *verb(theme, 182, 268, 77, "download"),
            *inside(theme, 280, 16, 440, 140, "your server"),
            *sheet(296, 34, 126, 40, SERVER, ("bellhop-server",), 14),
            *sheet(296, 82, 126, 40, PLAIN, ("templates",), 14),
            *verb(theme, 432, 490, 58, "install to"),
            *lines(502, 59, ("/usr/local/bin",), theme["ink"], 14, weight=600),
            *lines(436, 107, ("config, systemd units, and nginx config",), theme["ink"], 13.5),
        ],
    )


def deploy_config(theme):
    return scene(
        theme,
        "Write the config",
        "/etc/bellhop.toml holds settings and secret placeholders, safe to share. /etc/bellhop-secrets.toml holds credentials, readable only by root and bellhop.",
        [
            *sheet(36, 34, 260, 78, SERVER, ("/etc/bellhop.toml", "", "${secret:database_url}"), 14),
            *under(theme, 166, "settings: safe to share"),
            *verb(theme, 308, 440, 73, "reads from"),
            *sheet(452, 34, 272, 78, KEY, ("/etc/bellhop-secrets.toml", "", "database URL with password"), 14),
            *under(theme, 588, "readable only by root and bellhop"),
        ],
    )


def deploy_service(theme):
    return scene(
        theme,
        "Start it with systemd",
        "systemd keeps bellhop-server running across reboots and schedules purge daily. Both connect to Postgres.",
        [
            *inside(theme, 24, 12, 460, 146, "your server"),
            *sheet(44, 42, 110, 74, PLAIN, ("systemd",), 14.5),
            *verb(theme, 164, 300, 58, "keeps running"),
            *sheet(312, 34, 152, 42, SERVER, ("bellhop-server",), 14),
            *verb(theme, 164, 300, 106, "runs daily"),
            *sheet(312, 84, 152, 42, SERVER, ("purge",), 13.5),
            *verb(theme, 494, 582, 77, "both use"),
            *sheet(594, 42, 130, 74, SERVER, ("Postgres",), 14.5),
            *under(theme, 659, "local or remote"),
        ],
    )


def deploy_nginx(theme):
    return scene(
        theme,
        "Put nginx in front",
        "Devices connect to nginx over HTTPS using a certbot certificate. nginx proxies requests to bellhop-server on localhost.",
        [
            *phone(48, 30, width=60, height=88),
            *under(theme, 78, "devices"),
            *verb(theme, 120, 262, 74, "HTTPS"),
            *inside(theme, 274, 12, 462, 146, "your server"),
            *sheet(294, 40, 146, 68, SERVER, ("nginx", "TLS certificate"), 13.5),
            *verb(theme, 450, 536, 74, "proxies to"),
            *sheet(548, 40, 168, 68, SERVER, ("bellhop-server", "localhost only"), 13.5),
        ],
    )


def deploy_update(theme):
    row = [("backup", "Postgres", CIPHER), ("stop", "old server", LOST), ("install", "new binary", PLAIN), ("migrate", "database", SERVER), ("start", "new server", SERVER)]
    drawn = []
    for i, (name, below, look) in enumerate(row):
        x = 26 + 149 * i
        drawn += sheet(x, 42, 112, 64, look, (f"{i + 1}. {name}",), 14.5)
        drawn += under(theme, x + 56, below)
        drawn += [arrow(theme, x + 116, 74, x + 145, 74)] if i < 4 else []
    return scene(
        theme,
        "Update",
        "Five steps: back up Postgres, stop the old server, install the new binary, run migrate, and start the new server.",
        drawn,
    )


def deploy_restore(theme):
    return scene(
        theme,
        "Restore a backup",
        "Yesterday's backup still lists a phone removed today. The restored command reads the separate removal log to keep it removed before the server starts.",
        [
            *sheet(28, 16, 150, 50, CIPHER, ("backup", "from yesterday"), 13.5),
            *sheet(28, 82, 150, 50, PLAIN, ("removal log", "from today"), 13.5),
            text(103, 153, "revocation history", theme["sub"], 13, 400, "middle"),
            arrow(theme, 184, 41, 250, 41),
            arrow(theme, 184, 107, 250, 107),
            *sheet(256, 30, 134, 88, SERVER, ("run", "“restored”", "command"), 14.5),
            *verb(theme, 400, 470, 74, "then"),
            *sheet(482, 40, 96, 68, SERVER, ("server", "starts"), 14),
            *phone(672, 26, width=52, height=82, look=LOST, frame=LOST),
            *cross(625, 74, 9),
            arrow(theme, 664, 74, 642, 74),
            *under(theme, 668, "phone removed", "today"),
        ],
    )


def architecture(theme):
    """System boundaries, crates, and trust boundary for ARCHITECTURE.md."""
    ink, sub = theme["ink"], theme["sub"]
    opt = ' stroke-dasharray="4 3"'

    def mini_box(x, y, w, h, look, title, rows=(), dashed=False):
        stroke = f'stroke="{look[1]}" stroke-width="1.5"{opt if dashed else ""}'
        step = 16
        all_rows = (title, *rows)
        start_y = y + h / 2 - step * (len(all_rows) - 1) / 2 + 4.5
        out = [f'<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="8" fill="{look[0]}" {stroke}/>']
        out.append(text(x + w / 2, start_y, title, look[2], 13.5, 600, "middle"))
        for i, row in enumerate(rows, 1):
            out.append(text(x + w / 2, start_y + step * i, row, look[2], 11.5, 400, "middle"))
        return out

    parts = [
        # Trust boundary containers
        f'<rect x="1" y="28" width="380" height="272" rx="8" fill="none" stroke="{theme["line"]}" stroke-width="1.5" stroke-dasharray="5 4"/>',
        text(14, 20, "Device (trusted)", ink, 13.5, 600),
        f'<rect x="509" y="28" width="380" height="272" rx="8" fill="none" stroke="{theme["line"]}" stroke-width="1.5" stroke-dasharray="5 4"/>',
        text(522, 20, "Server (untrusted)", ink, 13.5, 600),
        # Subtle vertical divider in center
        f'<line x1="445" y1="36" x2="445" y2="294" stroke="{theme["line"]}" stroke-width="1" stroke-dasharray="2 4"/>',
        # Device side
        *mini_box(21, 52, 144, 224, PLAIN, "Your app", ("Local storage", "OS keychain", "", "Implements:", "SecretStore", "", "For its own database:", "RecordStore")),
        *mini_box(193, 52, 168, 224, DEVICE, "bellhop-sync", ("Blocking sync engine", "SQLite state file", "Keys & pairing", "", "Large files:", "Splits & encrypts", "Resumable transfers")),
        both(theme, 167, 191, 164),
        # Server side
        *mini_box(529, 52, 168, 96, SERVER, "bellhop-server", ("tokio + axum HTTP", "Rate limits", "File purge")),
        *mini_box(721, 52, 148, 44, SERVER, "Postgres 18", ("Ciphertext & devices",)),
        *mini_box(721, 106, 148, 42, PLAIN, "removal_log", ("On-disk revocations",)),
        arrow(theme, 699, 74, 719, 74),
        arrow(theme, 699, 127, 719, 127),
        *mini_box(529, 178, 340, 98, SERVER, "S3 file store (optional)", ("Garage: encrypted file parts", "Direct upload/download via presigned URLs"), dashed=True),
        arrow(theme, 613, 150, 613, 176),
        text(622, 167, "presigns URLs", sub, 10.5, 500),
        # Cross-boundary arrows
        both(theme, 363, 527, 100),
        text(445, 90, "HTTPS", ink, 11.5, 600, "middle"),
        text(445, 116, "ciphertext", sub, 11, 400, "middle"),
        both(theme, 363, 527, 226),
        text(445, 216, "HTTPS", ink, 11.5, 600, "middle"),
        text(445, 242, "encrypted parts", sub, 11, 400, "middle"),
        # Shared protocol foundation
        rect(1, 338, 888, 60, theme["hi"], theme["mark"]),
        text(445, 363, "bellhop-protocol", theme["hi_ink"], 14.5, 600, "middle"),
        text(445, 383, "Shared core: crypto (XChaCha20-Poly1305, X-Wing HPKE), wire types, and pure write rules (accept.rs)", theme["hi_ink"], 12, 400, "middle"),
        arrow(theme, 191, 336, 191, 304),
        text(200, 324, "the client depends on it", sub, 11, 400),
        arrow(theme, 699, 336, 699, 304),
        text(690, 324, "the server depends on it", sub, 11, 400, "end"),
    ]
    said = (
        "Bellhop splits across a trusted device and an untrusted server. On the device, your app implements "
        "SecretStore for bellhop-sync, and RecordStore when it keeps the records in its own database. "
        "bellhop-sync talks HTTPS ciphertext to bellhop-server (Postgres 18 plus an on-disk removal_log). "
        "It uploads encrypted parts directly to an optional S3 file store using presigned URLs. "
        "Both sides depend on bellhop-protocol for cryptography, wire types, and pure write-acceptance rules."
    )
    return picture(theme, 890, 400, "Bellhop system and crate architecture", said, parts)


def sync_cycle(theme):
    """The four crash-safe phases of Run::sync in bellhop-sync/src/engine.rs."""
    return story(
        theme,
        "The four phases of one sync cycle",
        (
            (
                ("Settle", "unfinished"),
                [
                    *sheet(60, 74, 88, 84, PLAIN, ("state.rs", "SQLite"), 12.5),
                    arrow(theme, 112, 162, 112, 180),
                    text(104, 194, "resume first", theme["sub"], 11.5, 500, "middle"),
                    *check(138, 82),
                ],
                ("Send the batch again that", "a crash cut off. Notice a", "server that was restored."),
            ),
            (
                ("Download", "new pages"),
                [
                    *server(22, 82, ("02 9f", "7e 51"), width=62, height=74),
                    arrow(theme, 89, 119, 121, 119),
                    *phone(126, 78, ("keys", "pages"), look=PLAIN, width=56, height=82, size=11.5),
                    text(104, 184, "since cursor", theme["sub"], 11.5, 500, "middle"),
                ],
                ("Fetch encrypted pages", "since the saved cursor", "and refresh device keys."),
            ),
            (
                ("Apply", "and merge"),
                [
                    *sheet(20, 86, 54, 62, CIPHER, ("02 9f", "7e 51"), 11.5),
                    arrow(theme, 78, 117, 102, 117),
                    *sheet(106, 86, 76, 62, PLAIN, ("apply()", "merge()"), 11.5),
                    *key(68, 158, "decrypt"),
                    *check(174, 92),
                ],
                ("Decrypt, verify history,", "then call apply or merge", "with hash checking."),
            ),
            (
                ("Upload", "changes"),
                [
                    *laptop(18, 88, ("diff",), width=58, height=52, size=12),
                    arrow(theme, 82, 114, 108, 114),
                    *server(114, 82, ("batch",), width=66, height=74, look=CIPHER),
                    *key(42, 160, "encrypt"),
                ],
                ("Diff local list against", "state.rs, encrypt edits,", "and send in batches."),
            ),
        ),
    )


# The way of one edit. A step has the name of who writes it, with Bellhop and with Etebase.
ONE_EDIT = [
    ("Save the note", "you", "you"),
    ("Wait for the network", "library", "you"),
    ("Encrypt and send it", "library", "library"),
    ("Keep both edits", "library", "you"),
    ("Notice the edit", "library", "you"),
    ("Fetch and decrypt it", "library", "library"),
    ("Store it on the phone", "library", "you"),
    ("Show it", "you", "you"),
]


def one_edit(theme, name):
    """The way of one edit, between what your app does on the left and the library on the
    right. A step of yours is a full box, and one of the library an outlined one. Only
    Bellhop has its color."""
    fill, edge, title = ("none", theme["line"], theme["ink"])
    if name == "Bellhop":
        fill, edge, title = (theme["hi"], theme["mark"], theme["hi_ink"])
    who = 1 if name == "Bellhop" else 2
    width, lane, high, step = 400, 184, 38, 54
    lanes = {"you": 12, "library": 204}
    height = 94 + (36 + step * 4 - 6) * 2 + 14
    ink = theme["ink"]
    parts = [
        text(width / 2, 32, f"With {name}", ink, 20, 700, "middle"),
        rect(lanes["you"], 50, lane, height - 62, "none", theme["line"]),
        rect(lanes["library"], 50, lane, height - 62, fill, edge),
        text(lanes["you"] + lane / 2, 78, "You have to implement", ink, 15, 700, "middle"),
        text(lanes["library"] + lane / 2, 78, f"{name} handles", title, 15, 700, "middle"),
    ]
    tops, y = [], 94
    for where in ("On the laptop", "On the phone"):
        parts.append(rect(width / 2 - 62, y, 124, 24, theme["bg"], theme["line"]))
        parts.append(text(width / 2, y + 17, where, theme["sub"], 14, 600, "middle"))
        tops += [y + 36 + step * i for i in range(4)]
        y += 36 + step * 4 - 6
    places = [lanes[row[who]] + lane / 2 for row in ONE_EDIT]
    line = f'fill="none" stroke="{ink}" stroke-width="2.5" stroke-linejoin="round"'
    for (x1, y1), (x2, y2) in zip(zip(places, tops), zip(places[1:], tops[1:])):
        side = (x2 > x1) - (x2 < x1)
        start = f"M{x1 + side * (lane / 2 - 8)} {y1 + high / 2}H{x2}" if side else f"M{x1} {y1 + high}"
        parts.append(f'<path d="{start}V{y2 - 2}M{x2 - 5} {y2 - 8}L{x2} {y2 - 2}L{x2 + 5} {y2 - 8}" {line}/>')
    for (words, *_), x, top in zip(ONE_EDIT, places, tops):
        left, right = x - lane / 2 + 8, x + lane / 2 - 8
        yours = x < width / 2
        box, words_in = (ink, theme["bg"]) if yours else (theme["bg"], ink)
        border = theme["mark"] if name == "Bellhop" and not yours else ink
        parts.append(rect(left, top, right - left, high, box, border))
        parts.append(text(x, top + 24, words, words_in, 14.5, 600, "middle"))
    said = "; ".join(f"{row[0]}: {'you' if row[who] == 'you' else name}" for row in ONE_EDIT)
    return picture(theme, width, height, f"One edit with {name}", said, parts)


for name, theme in THEMES.items():
    for file, draw in (
        ("architecture", architecture),
        ("sync-cycle", sync_cycle),
        ("comparison", comparison),
        ("comparison-files", files_comparison),
        ("which-one", which_one),
        ("one-edit-bellhop", lambda theme: one_edit(theme, "Bellhop")),
        ("one-edit-etebase", lambda theme: one_edit(theme, "Etebase")),
        ("sync", sync),
        ("sync-back", lambda theme: sync(theme, back=True)),
        ("run-server", run_server),
        ("run-account", run_account),
        ("run-pair", run_pair),
        ("run-sync", run_sync),
        ("deploy-get", deploy_get),
        ("deploy-name", deploy_name),
        ("deploy-docker", deploy_docker),
        ("deploy-invite", deploy_invite),
        ("deploy-files", deploy_files),
        ("deploy-install", deploy_install),
        ("deploy-config", deploy_config),
        ("deploy-service", deploy_service),
        ("deploy-nginx", deploy_nginx),
        ("deploy-update", deploy_update),
        ("deploy-restore", deploy_restore),
        ("add-device", add_device),
        ("lose-devices", recover),
        ("remove-device", remove_device),
        ("app-parts", app_parts),
        ("send-file", send_file),
        ("large-file", large_file),
        ("open-file", open_file),
        ("delete-file", delete_file),
        ("remove-device-files", remove_device_files),
    ):
        (DOCS / f"{file}-{name}.svg").write_text(draw(theme))
