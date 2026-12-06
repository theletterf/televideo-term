#!/usr/bin/env python3
"""Rebuild src/teletext/font.rs from RAI Televideo page images.

RAI publishes every page as a 644x400 PNG (40x25 cells of ~16x16 pixels) and,
for article pages, as plain text. This script learns the bitmap font from
those two sources:

1. Download a sample of pages (PNG + JSON) into a corpus folder.
2. Cut each image into cells, keep the ones that hold a glyph (not blank, not
   a 2x3 block mosaic), and fold double-height rows back to single height.
3. Group identical glyph bitmaps into clusters.
4. Label clusters by aligning the words on each image with the words of the
   page's JSON body (matching runs of word lengths), then voting.
5. Write one averaged 16x16 template per labelled cluster.

The cell, mosaic and double-height tests mirror src/teletext.rs: keep them in
sync. Needs Pillow and numpy.

Usage:
  harvest_glyphs.py CORPUS_DIR [--download N] [--sheet review.png]
                    [--label ID=CHAR ...] [--drop ID ...] [--out src/teletext/font.rs]

Run once with --sheet to review the labels: unlabelled clusters and their
IDs are drawn there. Fix any with --label/--drop and run again.
"""

import argparse
import collections
import difflib
import json
import pathlib
import urllib.request

import numpy as np
from PIL import Image, ImageDraw

API = "https://www.rainews.it/atomatic/televideo-service/api/televideo/nazionale"
IMAGES = "https://www.rainews.it/tlvd/images/nazionale"
PALETTE = np.array(
    [[0, 0, 0], [255, 0, 0], [0, 255, 0], [255, 255, 0],
     [0, 0, 255], [255, 0, 255], [0, 255, 255], [255, 255, 255]], float)
COLS, ROWS = 40, 25
CLUSTER_DISTANCE = 5
MIN_CLUSTER_SIZE = 3
TYPOGRAPHY = {"’": "'", "‘": "'", "“": '"', "”": '"', "–": "-", "—": "-"}


def fetch(url, path):
    req = urllib.request.Request(url, headers={"User-Agent": "televideo-glyph-harvest"})
    with urllib.request.urlopen(req, timeout=15) as resp:
        path.write_bytes(resp.read())


def download(corpus, count):
    corpus.mkdir(parents=True, exist_ok=True)
    listing = corpus / "list.json"
    fetch(f"{API}/list", listing)
    pages = json.loads(listing.read_text())["instance"]["pages"]
    targets = [(p["pageNumber"], s) for p in pages for s in p["subPages"]]
    step = max(1, len(targets) // count)
    for page, sub in targets[::step][:count]:
        name = f"16_9_page-{page}.png" if sub == 0 else f"16_9_page-{page}.{sub + 1}.png"
        png, js = corpus / f"{page}_{sub}.png", corpus / f"{page}_{sub}.json"
        if not png.exists():
            fetch(f"{IMAGES}/{name}", png)
            fetch(f"{API}/{page}/{sub}", js)


def cells_of(path):
    """Ink masks of a page: grid[row][col] is None (blank), 'M' (mosaic) or a 16x16 bool array."""
    im = np.array(Image.open(path).convert("RGB"), float)
    h, w, _ = im.shape
    q = ((im[:, :, None, :] - PALETTE[None, None]) ** 2).sum(-1).argmin(-1)
    cw, ch = w / COLS, h / ROWS
    xs = [[min(w - 1, round(c * cw) + int(i * cw / 16)) for i in range(16)] for c in range(COLS)]
    ys = [[min(h - 1, round(r * ch) + int(j * ch / 16)) for j in range(16)] for r in range(ROWS)]
    grid = []
    for r in range(ROWS):
        row = []
        for c in range(COLS):
            p = q[np.ix_(ys[r], xs[c])]
            ink = p != np.bincount(p.ravel(), minlength=8).argmax()
            if ink.sum() < 4:
                row.append(None)
            elif is_mosaic(ink):
                row.append("M")
            else:
                row.append(ink)
        grid.append(row)
    return grid


def is_mosaic(ink):
    fr = [ink[y0:y1, x0:x1].mean() for y0, y1 in ((1, 4), (6, 10), (12, 15)) for x0, x1 in ((1, 7), (9, 15))]
    return all(f < 0.12 or f > 0.88 for f in fr) and any(f > 0.88 for f in fr)


def is_glyph(m):
    return m is not None and not isinstance(m, str)


def stretched(row):
    glyphs = [m for m in row if is_glyph(m)]
    if not glyphs:
        return None
    return np.mean([np.mean([(m[2 * k] == m[2 * k + 1]).all() for k in range(8)]) for m in glyphs]) > 0.85


def glyph_cells(grid):
    """(row, col, mask) for every glyph, double-height pairs folded to one cell."""
    empty = np.zeros((16, 16), bool)
    out, r = [], 0
    while r < ROWS:
        row = grid[r]
        if r + 1 < ROWS and stretched(row) and stretched(grid[r + 1]) is not False:
            for c in range(COLS):
                top, bottom = row[c], grid[r + 1][c]
                if (is_glyph(top) or is_glyph(bottom)) and not (isinstance(top, str) or isinstance(bottom, str)):
                    full = np.concatenate([top if is_glyph(top) else empty, bottom if is_glyph(bottom) else empty])
                    out.append((r, c, full[0::2] | full[1::2]))
            r += 2
            continue
        out.extend((r, c, m) for c, m in enumerate(row) if is_glyph(m))
        r += 1
    return out


def shifts(m):
    return np.stack([np.roll(m, dx, axis=1) for dx in (-1, 0, 1)])


def best_shift(m, ref):
    return min((-1, 0, 1), key=lambda dx: (np.roll(m, dx, axis=1) != ref).sum())


def rust_char(ch):
    return {"'": "'\\''", "\\": "'\\\\'"}.get(ch, f"'{ch}'")


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("corpus", type=pathlib.Path)
    ap.add_argument("--download", type=int, metavar="N", help="fetch N pages into the corpus first")
    ap.add_argument("--sheet", type=pathlib.Path, help="write a review image of all clusters")
    ap.add_argument("--label", action="append", default=[], metavar="ID=CHAR")
    ap.add_argument("--drop", action="append", default=[], type=int, metavar="ID")
    ap.add_argument("--out", type=pathlib.Path, default=pathlib.Path("src/teletext/font.rs"))
    args = ap.parse_args()

    if args.download:
        download(args.corpus, args.download)

    pages = {}
    for png in sorted(args.corpus.glob("*.png")):
        pages[png] = glyph_cells(cells_of(png))
    print(f"{len(pages)} pages, {sum(len(v) for v in pages.values())} glyph cells")

    reps, members, ids = [], [], {}
    for png, cells in pages.items():
        for r, c, m in cells:
            if reps:
                d = (np.stack(reps)[None] != shifts(m)[:, None]).sum((2, 3)).min(0)
                k = int(d.argmin())
                if d[k] <= CLUSTER_DISTANCE:
                    members[k].append(m)
                    ids[(png, r, c)] = k
                    continue
            reps.append(m)
            members.append([m])
            ids[(png, r, c)] = len(reps) - 1
    print(f"{len(reps)} clusters")

    votes = collections.defaultdict(collections.Counter)
    for png, cells in pages.items():
        js = png.with_suffix(".json")
        try:
            sub = json.loads(js.read_text()).get("subPage") or {}
        except (OSError, ValueError):
            continue
        if not sub.get("body"):
            continue
        body_words = ((sub.get("title") or "") + "\n" + sub["body"]).split()
        page_words, cur, prev = [], [], None
        for r, c, _ in cells:
            if prev != (r, c - 1) and cur:
                page_words.append(cur)
                cur = []
            cur.append(ids[(png, r, c)])
            prev = (r, c)
        if cur:
            page_words.append(cur)
        sm = difflib.SequenceMatcher(None, [len(w) for w in page_words], [len(w) for w in body_words], autojunk=False)
        for i, j, n in sm.get_matching_blocks():
            if n < 3:
                continue
            for t in range(n):
                for k, ch in zip(page_words[i + t], body_words[j + t]):
                    votes[k][TYPOGRAPHY.get(ch, ch)] += 1

    labels = {k: v.most_common(1)[0][0] for k, v in votes.items()}
    for item in args.label:
        k, ch = item.split("=", 1)
        labels[int(k)] = ch
    for k in args.drop:
        labels.pop(k, None)

    templates = []
    for k, ch in labels.items():
        if len(members[k]) < MIN_CLUSTER_SIZE:
            continue
        acc = sum(np.roll(m, best_shift(m, reps[k]), axis=1).astype(float) for m in members[k])
        templates.append((ch, acc / len(members[k]) >= 0.5, len(members[k])))
    templates.sort(key=lambda t: -t[2])
    final = []
    for ch, t, n in templates:
        if not any(ch == c2 and (shifts(t) != t2).sum((1, 2)).min() <= 2 for c2, t2, _ in final):
            final.append((ch, t, n))

    with open(args.out, "w") as out:
        out.write("// Generated by tools/harvest_glyphs.py from RAI Televideo page images. Do not edit by hand.\n")
        out.write("// Each glyph is a 16x16 bitmap, one u16 per pixel row, most significant bit = leftmost pixel.\n\n")
        out.write(f"pub const GLYPHS: [(char, [u16; 16]); {len(final)}] = [\n")
        for ch, t, _ in final:
            rows = ", ".join(f"0x{int(''.join('1' if v else '0' for v in row), 2):04x}" for row in t)
            out.write(f"    ({rust_char(ch)}, [{rows}]),\n")
        out.write("];\n")
    print(f"{len(final)} templates -> {args.out}: {''.join(sorted(set(c for c, _, _ in final)))}")

    if args.sheet:
        order = sorted(range(len(reps)), key=lambda k: -len(members[k]))
        order = [k for k in order if len(members[k]) >= MIN_CLUSTER_SIZE]
        cols, cw, ch = 20, 46, 50
        sheet = Image.new("RGB", (cols * cw, (len(order) + cols - 1) // cols * ch), (40, 40, 40))
        draw = ImageDraw.Draw(sheet)
        for i, k in enumerate(order):
            x, y = i % cols * cw, i // cols * ch
            glyph = Image.fromarray((reps[k] * 255).astype(np.uint8)).resize((32, 32), Image.NEAREST)
            sheet.paste(glyph.convert("RGB"), (x, y + 14))
            text = f"{k}:{labels.get(k, '?')}"
            draw.text((x, y), text, fill=(255, 200, 0) if k in labels else (255, 80, 80))
        sheet.save(args.sheet)
        print(f"review sheet -> {args.sheet}")


if __name__ == "__main__":
    main()
