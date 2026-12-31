#!/usr/bin/env python3
"""Checks the website, and puts it together with its pictures.

    scripts/site.py            checks site/index.html
    scripts/site.py <folder>   also makes the folder that GitHub Pages serves

The page names its pictures as docs/<name>, and they are the files in docs/.
Nothing is copied into site/, so the page cannot show an older picture. To look
at the page, make the folder and serve it: python3 -m http.server -d <folder>

In the folder, the page asks for each file with a version made from its content,
and scripts/lines.sh has put in how many lines Bellhop has now.
"""

import hashlib
import re
import shutil
import subprocess
import sys
from html import escape, unescape
from html.parser import HTMLParser
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SITE = ROOT / "site"
FILES = "https://github.com/mpereira/bellhop/blob/main/"
README = "https://github.com/mpereira/bellhop#"
# The attributes that make a browser load something, on every element but <a>.
LOADS = {"src", "srcset", "href", "xlink:href", "poster", "data"}

problems = []


def loads_of_style(style):
    return re.findall(r"url\(\s*['\"]?([^'\")]+)", style) + re.findall(r"@import\s+['\"]([^'\"]+)", style)


def source(name):
    return (ROOT if name.startswith("docs/") else SITE) / name


class Page(HTMLParser):
    def __init__(self):
        super().__init__()
        self.ids, self.links, self.loads, self.headings = [], [], [], []
        self.text, self.commands, self.inside = [], [], []
        self.code = ""
        self.about = {}

    def handle_starttag(self, tag, attrs):
        attrs = dict(attrs)
        if tag not in ("img", "source", "meta", "link", "br", "hr"):
            self.inside.append(tag)
        if "id" in attrs:
            self.ids.append(attrs["id"])
        if tag == "meta":
            self.about[attrs.get("property") or attrs.get("name")] = attrs.get("content") or ""
        if attrs.get("rel") == "canonical":
            self.about["canonical"] = attrs.get("href") or ""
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
        # The colours of the code cut its lines into pieces.
        if tag == "pre":
            self.commands += [line.strip() for line in self.code.splitlines() if line.strip()]
            self.code = ""
        while self.inside and self.inside.pop() != tag:
            pass

    def handle_data(self, data):
        if "style" in self.inside:
            self.loads += loads_of_style(data)
        elif not {"script", "samp"} & set(self.inside):
            self.text.append(data)
            if "pre" in self.inside:
                self.code += data


def anchors(document):
    """The names that GitHub gives to the headings of a document."""
    found = set()
    for heading in re.findall(r"^#+ (.+)$", document.read_text(), re.M):
        words = re.sub(r"\[([^]]*)\]\([^)]*\)", r"\1", heading).lower()
        found.add(re.sub(r"[^\w\- ]", "", words).strip().replace(" ", "-"))
    return found


def check_share(about):
    """What a chat or a social network shows for a link to the website."""
    wanted = ("title", "description", "type", "site_name", "url", "image", "image:type", "image:width", "image:height", "image:alt")
    missing = [f"og:{name}" for name in wanted if not about.get(f"og:{name}")]
    if missing:
        problems.append(f"The page has no {', '.join(missing)}")
        return
    if about.get("twitter:card") != "summary_large_image":
        problems.append("twitter:card has to be summary_large_image, or the shared picture is small")
    if about["og:url"] != about.get("canonical"):
        problems.append("og:url is not the canonical address")

    name = about["og:image"].removeprefix(about["og:url"])
    file = SITE / name
    if name == about["og:image"] or not file.is_file():
        problems.append(f"og:image {about['og:image']} is no file of the website")
        return
    # A PNG says its size right after its first 16 bytes. Several services do
    # not read WebP, or do not load a large picture.
    data = file.read_bytes()
    if not data.startswith(b"\x89PNG\r\n\x1a\n") or about["og:image:type"] != "image/png":
        problems.append(f"{name} has to be a PNG")
        return
    size = tuple(str(int.from_bytes(data[at : at + 4], "big")) for at in (16, 20))
    if size != (about["og:image:width"], about["og:image:height"]):
        problems.append(f"{name} is {' by '.join(size)}, and the page says something else")
    if len(data) > 300_000:
        problems.append(f"{name} has {len(data) // 1000} KB. Keep it below 300")


def check(page):
    readme = (ROOT / "README.md").read_text()
    sources = "\n".join(
        (ROOT / path).read_text()
        for path in ("README.md", "docs/quickstart.md", "docs/how-it-works.md")
    )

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
        if name.startswith("data:"):
            continue
        if re.match(r"(\w+:)?//", name):
            problems.append(f"{name} loads from another place")
        elif not source(name).is_file():
            problems.append(f"{name} does not exist")

    if page.headings[:1] != [1] or page.headings.count(1) != 1:
        problems.append("The page needs one h1, before every other heading")
    for before, after in zip(page.headings, page.headings[1:]):
        if after > before + 1:
            problems.append(f"An h{after} comes right after an h{before}")

    # The readme and its companion guides are the source, and this finds a number
    # that only the page still has.
    number_alone = r"(?<!\w)\d[\d,.]*\d(?!\w)"
    known = set(re.findall(number_alone, sources))
    for number in re.findall(number_alone, " ".join(page.text)):
        if number not in known:
            problems.append(f"{number} is not in the readme")
    blocks = re.findall(r"^```\w*\n(.*?)^```", sources, re.M | re.S)
    commands = {line.strip() for block in blocks for line in block.splitlines()}
    for command in page.commands:
        if command not in commands:
            problems.append(f"The readme has no command {command!r}")


def check_order(html, readme):
    """Up to the release, the readme says all that the page says, in the same order."""
    packed = lambda text: re.sub(r"\W", "", unescape(re.sub(r"<[^>]*>", "", text))).lower()
    body = html[html.index('<section id="run">') : html.index('id="get"')]
    # Left out: the numbers of the steps, the links, the small pictures, and the
    # count of lines, which scripts/lines.sh compares.
    body = re.sub(r'<b class="number">\d</b>|<p class="(eyebrow|link-row)">.*?</p>|<div class="mini.*?</em></b></div>|<div class="codebase">.*?</section>', "", body, flags=re.S)
    # Else `Vec<u8>` in the code of the readme looks like a tag.
    readme = re.sub(r"^```.*?^```", lambda code: escape(code[0]), readme, flags=re.M | re.S)
    text, at = packed(re.sub(r"\]\([^)]*\)", "", readme)), 0
    for part in re.findall(r"<(h2|h3|p|pre|li)\b[^>]*>((?:(?!<(?:h2|h3|p|pre|li)\b).)*?)</\1>", body, re.S):
        said = packed(part[1])
        found = text.find(said, at)
        if found < 0:
            problems.append(f"The readme does not say this here: {' '.join(re.sub('<[^>]*>', '', part[1]).split())}")
        else:
            at = found + len(said)


def with_versions(html, names):
    """A browser keeps each file for ten minutes. Without a version in the address,
    a new page could get the styles of the one before."""
    for name in names:
        version = hashlib.sha256(source(name).read_bytes()).hexdigest()[:10]
        # Also inside a srcset with several addresses, and inside url().
        html, count = re.subn(rf"""(?<=["'(\s,]){re.escape(name)}(?=["')\s,])""", f"{name}?v={version}", html)
        if not count:
            sys.exit(f"{name} gets no version. Its address needs quotes")
    return html


html = (SITE / "index.html").read_text()
page = Page()
# Without the counts that scripts/lines.sh puts in, because the readme can have the
# ones of the last release.
page.feed(re.sub(r"\d+,\d{3} lines", "", html))
for style in SITE.rglob("*.css"):
    files = [name for name in loads_of_style(style.read_text()) if not name.startswith("data:")]
    problems += [f"{style.name} loads {name}, which gets no version. Load it in index.html" for name in files]
check(page)
check_order(html, (ROOT / "README.md").read_text())
check_share(page.about)
if problems:
    sys.exit("site/index.html:\n" + "\n".join(f"- {problem}" for problem in dict.fromkeys(problems)))

if len(sys.argv) > 1:
    target = Path(sys.argv[1])
    # The prompts next to the images say how to make them again.
    shutil.copytree(SITE, target, dirs_exist_ok=True, ignore=shutil.ignore_patterns("*.md"))
    names = sorted({name for name in page.loads if not name.startswith("data:")})
    for name in names:
        (target / name).parent.mkdir(exist_ok=True)
        shutil.copyfile(source(name), target / name)
    (target / "index.html").write_text(with_versions(html, names))
    subprocess.run([ROOT / "scripts/lines.sh", "--write", (target / "index.html").resolve()], check=True)
    size = sum(file.stat().st_size for file in target.rglob("*") if file.is_file())
    print(f"{target} has {size // 1000} KB, for light and dark together")
