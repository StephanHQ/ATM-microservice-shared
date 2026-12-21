"""Do the links between our documents still work? Files and headings are checked, websites are not.

  python3 scripts/check_links.py
"""

import re
import subprocess
import sys
from collections import Counter
from functools import cache
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CODE = re.compile(r"^(```|~~~).*?^\1|`[^`\n]*`", re.MULTILINE | re.DOTALL)
LINK = re.compile(r"\]\(<?([^)\s>]+)>?(?: \"[^\"]*\")?\)")


@cache
def anchors(path):
    """The names that GitHub gives to the headings of a file."""
    names, seen = set(), Counter()
    for heading in re.findall(r"^#{1,6} (.+?)\s*$", re.sub(r"^```.*?^```", "", path.read_text("utf-8"), flags=re.M | re.S), re.M):
        text = re.sub(r"\[([^\]]*)\]\([^)]*\)", r"\1", heading)
        name = re.sub(r"[^\w\- ]", "", text.lower()).replace(" ", "-")
        names.add(f"{name}-{seen[name]}" if seen[name] else name)
        seen[name] += 1
    return names


def broken_links(document):
    text = CODE.sub("", document.read_text("utf-8"))
    for link in LINK.findall(text):
        if re.match(r"[a-z]+:", link):
            continue
        name, _, anchor = link.partition("#")
        target = ROOT / name[1:] if name.startswith("/") else document.parent / name if name else document
        if not target.exists():
            yield f"{link} (no such file)"
        elif anchor and target.suffix == ".md" and anchor not in anchors(target.resolve()):
            yield f"{link} (no such heading)"


def main():
    listed = subprocess.run(
        ["git", "-C", ROOT, "ls-files", "-co", "--exclude-standard", "*.md"], capture_output=True, text=True, check=True
    ).stdout.splitlines()
    documents = [ROOT / name for name in listed if "/vendor/" not in name and (ROOT / name).exists()]
    broken = [f"{path.relative_to(ROOT)}: {link}" for path in documents for link in broken_links(path)]
    print("\n".join([*broken, f"{len(documents)} documents, {len(broken)} broken links"]))
    return bool(broken)


if __name__ == "__main__":
    sys.exit(main())
