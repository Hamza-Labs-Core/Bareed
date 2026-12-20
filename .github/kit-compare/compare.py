#!/usr/bin/env python3
"""Counts the pixels that differ between two sets of Bareed screenshots.

    compare.py <folder> [<notes.md>]

<folder>/without-kit and <folder>/with-kit hold the same PNG names. For each
pair this writes <folder>/diff/<name>.png, where every changed pixel is
magenta over a pale grey copy of the screen without the kit, and then
<folder>/report.md with the changed-pixel percentage of each pair, followed
by the notes file, which explains the differences.

A pixel counts as changed when any of its red, green, blue or alpha values
differs at all: there is no tolerance, and any changed pixel fails the run.
"""
import json
import sys
from pathlib import Path

from PIL import Image, ImageChops

SCREENS = ["mail", "compose", "settings", "rules", "titlebar-tooltip", "menu"]
THEMES = ["en-light", "en-dark", "ar-light", "ar-dark"]
TITLES = {
    "mail": "Mail list and reader",
    "compose": "Compose",
    "settings": "Settings",
    "rules": "Rules",
    "titlebar-tooltip": "Title bar with a tooltip open",
    "menu": "Menu open",
}


def main() -> int:
    root = Path(sys.argv[1])
    notes = Path(sys.argv[2]) if len(sys.argv) > 2 else None
    before, after, diffs = root / "without-kit", root / "with-kit", root / "diff"
    diffs.mkdir(parents=True, exist_ok=True)
    rows, results, missing = [], {}, []
    for screen in SCREENS:
        for theme in THEMES:
            name = f"{screen}-{theme}.png"
            a_path, b_path = before / name, after / name
            if not a_path.is_file() or not b_path.is_file():
                missing.append(name)
                continue
            a, b = Image.open(a_path).convert("RGBA"), Image.open(b_path).convert("RGBA")
            if a.size != b.size:
                missing.append(f"{name} (sizes {a.size} and {b.size})")
                continue
            # 255 where any channel differs.
            mask = ImageChops.difference(a, b).convert("RGB").point(lambda v: 255 if v else 0)
            alpha = ImageChops.difference(a.getchannel("A"), b.getchannel("A")).point(lambda v: 255 if v else 0)
            r, g, bl = mask.split()
            mask = ImageChops.lighter(ImageChops.lighter(r, g), ImageChops.lighter(bl, alpha))
            changed = sum(1 for v in mask.getdata() if v)
            total = a.size[0] * a.size[1]
            box = mask.getbbox()
            pale = Image.blend(a.convert("L").convert("RGB"), Image.new("RGB", a.size, "white"), 0.6)
            pale.paste((255, 0, 255), mask=mask)
            pale.save(diffs / name)
            percent = 100.0 * changed / total
            results[name] = {"changed": changed, "total": total, "percent": percent, "box": box}
            where = "none" if box is None else f"x {box[0]}–{box[2]}, y {box[1]}–{box[3]}"
            rows.append(f"| {TITLES[screen]} | {theme} | {a.size[0]}x{a.size[1]} | {changed} | {percent:.4f}% | {where} |")
            print(f"{name}: {changed} of {total} pixels changed ({percent:.4f}%), {where}")

    def commit(side: Path) -> str:
        f = side / "commit.txt"
        return f.read_text().strip() if f.is_file() else "unknown"

    identical = sum(1 for r in results.values() if r["changed"] == 0)
    out = [
        "# Bareed with and without Maktab-Kit",
        "",
        f"- Without the kit: `main` at `{commit(before)}`",
        f"- With the kit: the branch at `{commit(after)}`",
        f"- {identical} of {len(results)} pairs are identical pixel for pixel.",
        "",
        "A pixel is changed when any of its four channels differs at all. `diff/<name>.png` paints the changed pixels magenta.",
        "",
        "| Screen | Theme | Size | Changed pixels | Changed | Where |",
        "|---|---|---|---|---|---|",
        *rows,
        "",
    ]
    if missing:
        out += ["## Missing pairs", "", *[f"- {m}" for m in missing], ""]
    if notes and notes.is_file():
        out += [notes.read_text(encoding="utf-8")]
    (root / "report.md").write_text("\n".join(out), encoding="utf-8")
    (root / "summary.json").write_text(json.dumps(results, indent=1), encoding="utf-8")
    if missing:
        print("::error::missing or mismatched: " + ", ".join(missing))
        return 1
    # The two builds must draw the same pixels: any difference fails the job.
    differing = [name for name, r in results.items() if r["changed"]]
    for name in differing:
        print(f"::error::{name}: {results[name]['changed']} pixels changed")
    return 1 if differing else 0


if __name__ == "__main__":
    sys.exit(main())
