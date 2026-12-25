#!/usr/bin/env python3
"""Checks the website, and puts it together with its pictures.

    scripts/site.py            checks site/index.html
    scripts/site.py <folder>   also makes the folder that GitHub Pages serves

The page names its pictures as docs/<name>, and they are the files in docs/.
Nothing is copied into site/, so the page cannot show an older picture. This
script draws lines.svg, a stroke for each line of code, from the numbers that
scripts/lines.sh writes into the page. To look at the page, make the folder and
serve it: python3 -m http.server -d <folder>
"""

import re
import shutil
import sys
from html.parser import HTMLParser
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SITE = ROOT / "site"
FILES = "https://github.com/mpereira/bellhop/blob/main/"
README = "https://github.com/mpereira/bellhop#"
# The attributes that make a browser load something, on every element but <a>.
LOADS = {"src", "srcset", "href", "xlink:href", "poster", "data"}

# The colours of the four parts, on light and on dark, as in site/style.css.
COLOURS = [("#d04a14", "#ff8a52"), ("#17606b", "#4fc3d0"), ("#8e1f3b", "#f07f9c"), ("#946200", "#f3b63a")]

problems = []


def loads_of_style(style):
    return re.findall(r"url\(\s*['\"]?([^'\")]+)", style) + re.findall(r"@import\s+['\"]([^'\"]+)", style)


class Page(HTMLParser):
    def __init__(self):
        super().__init__()
        self.ids, self.links, self.loads, self.headings = [], [], [], []
        self.text, self.commands, self.inside = [], [], []

    def handle_starttag(self, tag, attrs):
        attrs = dict(attrs)
        if tag not in ("img", "source", "meta", "link", "br", "hr"):
            self.inside.append(tag)
        if "id" in attrs:
            self.ids.append(attrs["id"])
        if tag == "a":
            self.links.append(attrs.get("href") or "")
        for name, value in attrs.items():
            if name == "style":
                self.loads += loads_of_style(value)
            elif name in LOADS and tag != "a" and attrs.get("rel") != "canonical":
                # A srcset has several addresses, each with its size after it.
                # One that starts with data: has a comma, so it fails the check.
                several = [one.split()[0] for one in value.split(",") if one.strip()]
                self.loads += several if name == "srcset" else [value]
        if re.fullmatch("h[1-6]", tag):
            self.headings.append(int(tag[1]))
        if tag == "img":
            if "alt" not in attrs:
                problems.append(f"{attrs.get('src')} has no alt text")
            if not {"width", "height"} <= attrs.keys():
                problems.append(f"{attrs.get('src')} has no width and height, so the page jumps while it loads")
        self.text += [attrs[name] for name in ("alt", "aria-label", "content") if attrs.get(name) and tag != "meta"]

    def handle_endtag(self, tag):
        while self.inside and self.inside.pop() != tag:
            pass

    def handle_data(self, data):
        if "style" in self.inside:
            self.loads += loads_of_style(data)
        elif not {"script", "samp"} & set(self.inside):
            self.text.append(data)
            if "pre" in self.inside:
                self.commands += [line.strip() for line in data.splitlines() if line.strip()]


def anchors(document):
    """The names that GitHub gives to the headings of a document."""
    found = set()
    for heading in re.findall(r"^#+ (.+)$", document.read_text(), re.M):
        words = re.sub(r"\[([^]]*)\]\([^)]*\)", r"\1", heading).lower()
        found.add(re.sub(r"[^\w\- ]", "", words).strip().replace(" ", "-"))
    return found


def check(page):
    readme = (ROOT / "README.md").read_text()

    for link in page.links:
        path, _, part = link.partition("#")
        if not path:
            if part not in page.ids:
                problems.append(f"{link} leads to no part of the page")
        elif link.startswith((FILES, README)):
            file = ROOT / (path.removeprefix(FILES) if link.startswith(FILES) else "README.md")
            if not file.exists():
                problems.append(f"{link} leads to no file")
            elif part and part != "readme" and part not in anchors(file):
                problems.append(f"{link} leads to no heading of {file.name}")
        elif not link.startswith("https://"):
            problems.append(f"{link} is not on the website. Link to {FILES}{link}")

    for name in page.loads:
        if name.startswith("data:") or name == "lines.svg":
            continue
        if re.match(r"(\w+:)?//", name):
            problems.append(f"{name} loads from another place")
        elif not ((ROOT if name.startswith("docs/") else SITE) / name).is_file():
            problems.append(f"{name} does not exist")

    if page.headings[:1] != [1] or page.headings.count(1) != 1:
        problems.append("The page needs one h1, before every other heading")
    for before, after in zip(page.headings, page.headings[1:]):
        if after > before + 1:
            problems.append(f"An h{after} comes right after an h{before}")

    # The readme is the source. scripts/lines.sh keeps the count of lines right
    # in both, and this finds any other number that only the page still has.
    number_alone = r"(?<!\w)\d[\d,.]*\d(?!\w)"
    known = set(re.findall(number_alone, readme))
    for number in re.findall(number_alone, " ".join(page.text)):
        if number not in known:
            problems.append(f"{number} is not in the readme")
    blocks = re.findall(r"^```\w*\n(.*?)^```", readme, re.M | re.S)
    commands = {line.strip() for block in blocks for line in block.splitlines()}
    for command in page.commands:
        if command not in commands:
            problems.append(f"The readme has no command {command!r}")


def drawn_lines(parts, columns=200, step=5, row=12):
    """One stroke for each line, row by row, and each part in its colour."""
    style = "path{fill:none;stroke-width:8;stroke-dasharray:2.5 2.5}"
    style += "".join(f".p{i}{{stroke:{light}}}" for i, (light, _) in enumerate(COLOURS))
    dark = "".join(f".p{i}{{stroke:{dark}}}" for i, (_, dark) in enumerate(COLOURS))
    paths, at = [], 0
    for i, count in enumerate(parts):
        way, end = "", at + count
        while at < end:
            y, x = divmod(at, columns)
            length = min(columns - x, end - at)
            way += f"M{x * step} {y * row + 4}h{length * step}"
            at += length
        paths.append(f'<path class="p{i}" d="{way}"/>')
    height = -(-at // columns) * row
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {columns * step} {height}">'
        f"<style>{style}@media(prefers-color-scheme:dark){{{dark}}}</style>{''.join(paths)}</svg>\n"
    )


html = (SITE / "index.html").read_text()
page = Page()
page.feed(html)
for style in SITE.rglob("*.css"):
    page.loads += loads_of_style(style.read_text())
check(page)
if problems:
    sys.exit("site/index.html:\n" + "\n".join(f"- {problem}" for problem in dict.fromkeys(problems)))

if len(sys.argv) > 1:
    target = Path(sys.argv[1])
    # The prompts next to the images say how to make them again.
    shutil.copytree(SITE, target, dirs_exist_ok=True, ignore=shutil.ignore_patterns("*.md"))
    for name in sorted({name for name in page.loads if name.startswith("docs/")}):
        (target / name).parent.mkdir(exist_ok=True)
        shutil.copyfile(ROOT / name, target / name)
    counted = html.split("<!-- lines:start -->")[1].split("<!-- lines:end -->")[0]
    parts = [int(number.replace(",", "")) for number in re.findall(r"<b>([\d,]+)</b>", counted)]
    (target / "lines.svg").write_text(drawn_lines(parts))
    size = sum(file.stat().st_size for file in target.rglob("*") if file.is_file())
    print(f"{target} has {size // 1000} KB, for light and dark together")
