"""Build Rayu Khmer: every Khmer letter group, ready-made, one glyph per column.

Terminals draw text in a grid of columns. Khmer letters join, stack and are up to
twice as wide as a column, and every terminal handles that in its own way, mostly
badly. So Rayu joins the letters itself and prints pieces of this font: private
characters, each exactly one column wide. Any terminal that can show icon fonts
can show them.

The letters are those of Kantumruy Pro. HarfBuzz joins each group, every main
letter is fitted into one or two columns, and the result is cut at the columns.

See ../README.md for how to run it.
"""

import sys
from functools import lru_cache
from pathlib import Path

import pathops
import uharfbuzz as hb
from fontTools.fontBuilder import FontBuilder
from fontTools.pens.recordingPen import DecomposingRecordingPen
from fontTools.pens.transformPen import TransformPen
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.pens.cu2quPen import Cu2QuPen
from fontTools.ttLib import TTFont
from fontTools.ttLib.tables._g_l_y_f import Glyph, GlyphComponent
from fontTools.varLib.instancer import instantiateVariableFont

VERSION = 1.0  # Rayu replaces installed fonts with a lower number
FIRST = 0xF4000  # first private character
CELL = 588  # width of a column in thousandths of the font size
SIDE = 24  # free space on each side of a letter
HEIGHT = 0.94  # Khmer letters next to Latin ones
OVERLAP = 34  # how far a cut letter reaches into the next column
SIGN = "\u17d2"  # the next letter goes below

HERE = Path(__file__).resolve().parent.parent


def read_lists():
    lists = {}
    for line in (HERE / "pieces.txt").read_text(encoding="utf-8").splitlines():
        if line and not line.startswith("#"):
            name, _, value = line.partition("=")
            words = " " in value.strip()
            lists[name.strip()] = ["" if v == "-" else v for v in value.split()] if words else list(value.strip())
    return lists


def columns_of(lists, base, sign):
    """How many columns a base takes with these signs. The terminal UI has the same rule."""
    if base in lists["wide"] or base in lists["wide_aa"] and ("\u17b6" in sign or "\u17c5" in sign):
        return 2
    return {"\u17d8": 4, "\u17da": 2}.get(base, 1)


@lru_cache(maxsize=None)
def regular_widths(source):
    return instantiateVariableFont(TTFont(source), {"wght": 400})["hmtx"].metrics


class Weight:
    """Kantumruy Pro in one weight."""

    def __init__(self, path, weight):
        self.font = instantiateVariableFont(TTFont(path), {"wght": weight})
        self.glyphs = self.font.getGlyphSet()

    @lru_cache(maxsize=None)
    def ink(self, name):
        path = self.path(name)
        return path.bounds if len(list(path)) else None

    @lru_cache(maxsize=None)
    def path(self, name):
        recording = DecomposingRecordingPen(self.glyphs)
        self.glyphs[name].draw(recording)
        path = pathops.Path()
        recording.replay(path.getPen(glyphSet=None))
        return path


class Builder:
    def __init__(self, source, weights):
        # Letters that are narrowed get a heavier weight and widened ones a
        # lighter one, so that all strokes look equally thick.
        self.normal, self.narrowed, self.widened = (Weight(source, w) for w in weights)
        blob = hb.Blob.from_file_path(source)
        self.hb = hb.Font(hb.Face(blob))
        self.hb.set_variations({"wght": weights[0]})
        self.names = TTFont(source).getGlyphOrder()
        # The regular weight decides how many columns a letter gets, so that the
        # pieces of all weights have the same numbers.
        self.widths = regular_widths(source)
        self.parts = {}  # outlines used by the pieces
        self.pieces = []  # one list of (part, dx, dy) per private character
        self.first = {}  # piece key -> number of its first character

    def shape(self, text):
        buffer = hb.Buffer()
        buffer.add_str(text)
        buffer.script, buffer.language, buffer.direction = "Khmr", "km", "ltr"
        hb.shape(self.hb, buffer)
        x, out = 0, []
        for info, place in zip(buffer.glyph_infos, buffer.glyph_positions):
            out.append((self.names[info.codepoint], x + place.x_offset, place.y_offset, place.x_advance))
            x += place.x_advance
        return out

    @staticmethod
    def kinds(text):
        """The main letters of a group in the order they are drawn, left to right."""
        below = [text[i + 1] for i, ch in enumerate(text[:-1]) if ch == SIGN]
        order = []
        if any(v in text for v in "\u17be\u17bf\u17c0\u17c1\u17c2\u17c3\u17c4\u17c5"):
            order.append("front")
        if "\u179a" in below:
            order.append("ro")
        order.append("base")
        if any(ch in "\u1783\u1788\u178d\u1794\u1799\u179e\u179f" for ch in below):
            order.append("beside")
        if "\u17bf" in text or "\u17c0" in text:
            order.append("tail")
        if "\u17c7" in text or "\u17c8" in text:
            order.append("last")
        return order

    def layout(self, text):
        """Fit the joined `text` into columns: [(weight, glyph, scale, dx, dy)], columns, kinds."""
        glyphs = [g for g in self.shape(text) if g[0] != "nospace"]
        placed, column, kinds, home = [], 0, [], None
        order = self.kinds(text)
        main = sum(1 for g in glyphs if g[3])
        if main != len(order):
            raise SystemExit(f"{text!r}: expected {order}, got {glyphs}")
        for index, (name, x, y, advance) in enumerate(glyphs):
            kind = order[len(kinds)] if advance else "sign"
            weight = self.normal
            ink = weight.ink(name)
            if ink is None:
                continue
            if kind == "sign":
                placed.append(self.place_sign(name, x, y, home))
                continue
            # The vowel in front and ro share one column.
            shares = kind == "front" and order[1] == "ro"
            follows = kind == "ro" and kinds and kinds[-1][0] == "front"
            width = self.widths[name][0]
            columns = 1 if width <= 960 else 2 if width <= 1560 else 4
            left, right = column * CELL + SIDE, (column + columns) * CELL - SIDE
            if shares:
                right = left + (CELL - 2 * SIDE) // 2 - 4
            elif follows:
                column -= 1
                left, right = column * CELL + CELL // 2 + 4, (column + 1) * CELL - 6
            # Only the part of a letter in its own place is fitted, not what it
            # reaches under or over its neighbours.
            own = (max(ink[0], 0), min(ink[2], advance)) if kind in ("beside", "tail") else (ink[0], ink[2])
            scale = (right - left) / max(own[1] - own[0], 1)
            if scale < 0.86:
                weight = self.narrowed
            elif scale > 1.05:
                scale = min(scale, 1.22)
                weight = self.widened
            if weight is not self.normal:
                ink = weight.ink(name)
                own = (max(ink[0], 0), min(ink[2], advance)) if kind in ("beside", "tail") else (ink[0], ink[2])
                scale = min((right - left) / max(own[1] - own[0], 1), 1.22)
            free = (right - left) - scale * (own[1] - own[0])
            # What stands in front of a letter is closer to that than to the letter
            # before, but not so close that the free space looks like a word space.
            at = {"front": 0.6, "ro": 0.8, "beside": 0.35, "tail": 0.35}.get(kind, 0.5)
            dx = left + free * at - scale * own[0]
            placed.append((weight, name, scale, dx, y * HEIGHT))
            home = (x, scale, dx, ink, column * CELL, (column + columns) * CELL)
            kinds.append((kind, column, columns))
            column += columns
        return placed, column, kinds

    def place_sign(self, name, x, y, home):
        """A sign keeps its place on its letter, but is narrowed less."""
        base_x, base_scale, base_dx, base_ink, low, high = home
        ink = self.normal.ink(name)
        x -= base_x
        scale = min(max(base_scale, 0.78), 0.92, (high - low - 12) / (ink[2] - ink[0]))
        ends = [base_scale * (x + ink[i]) + base_dx for i in (0, 2)]
        if abs(x + ink[2] - base_ink[2]) < 80:
            dx = ends[1] - scale * ink[2]
        elif abs(x + ink[0] - base_ink[0]) < 80:
            dx = ends[0] - scale * ink[0]
        else:
            dx = sum(ends) / 2 - scale * (ink[0] + ink[2]) / 2
        dx = min(max(dx, low + 6 - scale * ink[0]), high - 6 - scale * ink[2])
        return (self.normal, name, scale, dx, y * HEIGHT)

    def part(self, weight, name, scale, dx, low, high):
        """An outline, cut at `low` and `high` if it reaches past them, and its offset."""
        scale = round(scale, 3)
        dx = round(dx)
        ink = weight.ink(name)
        left, right = scale * ink[0] + dx, scale * ink[2] + dx
        if right <= low + 6 or left >= high - 6:
            return None
        cut = (low if left < low - 2 else None, high if right > high + 2 else None)
        key = (id(weight), name, scale) + ((dx,) + cut if any(c is not None for c in cut) else ())
        if key not in self.parts:
            pen = TTGlyphPen(None)
            path = pathops.Path()
            move = dx if len(key) > 3 else 0
            weight.path(name).draw(TransformPen(path.getPen(glyphSet=None), (scale, 0, 0, HEIGHT, move, 0)))
            if len(key) > 3:
                box = pathops.Path()
                edge = box.getPen()
                a, b = (cut[0] if cut[0] is not None else -9000), (cut[1] if cut[1] is not None else 9000)
                edge.moveTo((a, -9000)); edge.lineTo((b, -9000)); edge.lineTo((b, 9000)); edge.lineTo((a, 9000)); edge.closePath()
                path = pathops.op(path, box, pathops.PathOp.INTERSECTION)
                # Outlines must all turn the same way, or text renderers make some
                # strokes of a piece thinner than others.
                path.simplify(fix_winding=True, clockwise=True)
            path.draw(Cu2QuPen(pen, 1.0, reverse_direction=False))
            self.parts[key] = (f"part{len(self.parts)}", pen.glyph())
        glyph = self.parts[key][1]
        if glyph.numberOfContours == 0:
            return None
        return self.parts[key][0], (0 if len(key) > 3 else dx)

    def add(self, key, text, kind):
        """Add the columns of the part of `text` that is of this kind."""
        placed, _, kinds = self.layout(text)
        spans = [(c, n) for k, c, n in kinds if k == kind]
        if not spans:
            raise SystemExit(f"no {kind} in {text!r}: {self.shape(text)}")
        column, columns = spans[0]
        self.first[key] = (len(self.pieces), columns)
        for c in range(column, column + columns):
            low, high = c * CELL, (c + 1) * CELL
            # Only what is cut needs the overlap; it hides the seam in terminals
            # whose columns are wider than ours.
            cell = []
            for weight, name, scale, dx, dy in placed:
                part = self.part(weight, name, scale, dx, low if c > 0 else -9000, high + OVERLAP if c + 1 < sum(n for _, _, n in kinds) else 9000)
                if part:
                    cell.append((part[0], round(part[1]) - low, round(dy)))
            self.pieces.append(cell)

    def add_under(self, key, letter):
        """A letter that is written below, alone in a column."""
        name, _, y, _ = self.shape("ក" + SIGN + letter)[1]
        ink = self.normal.ink(name)
        scale = min(0.92, (CELL - 2 * SIDE) / (ink[2] - ink[0]))
        dx = CELL / 2 - scale * (ink[0] + ink[2]) / 2
        part = self.part(self.normal, name, scale, dx, -9000, 9000)
        self.first[key] = (len(self.pieces), 1)
        self.pieces.append([(part[0], round(part[1]), round(y * HEIGHT))])

    def add_all(self, lists):
        for base in lists["bases"]:
            for sign in lists["signs"]:
                self.add(("base", base, "", sign), base + sign, "base")
        for base in lists["vowels"]:
            for sign in lists["vowel_signs"]:
                self.add(("base", base, "", sign), base + sign, "base")
        for base in lists["bases"]:
            for low in lists.get("below." + base, []):
                loan = lists["shift_signs"] if base + low in lists["loans"] else []
                for sign in lists["low_signs"] + loan:
                    self.add(("base", base, low, sign), base + SIGN + low + sign, "base")
        for base in lists["bases"] + lists["vowels"]:
            for beside in lists["beside"]:
                self.add(("base", base, beside, ""), base + SIGN + beside, "base")
        for beside in lists["beside"]:
            for sign in lists["signs"]:
                self.add(("beside", beside, sign), "ក" + SIGN + beside + sign, "beside")
        for low in lists["below"]:
            self.add_under(("under", low), low)
        for low in ("", "ត"):
            below = SIGN + low if low else ""
            for vowel in ("", "េ", "ែ", "ៃ"):
                self.add(("ro", vowel, bool(low)), "ក" + below + SIGN + "រ" + vowel, "ro")
            for vowel in ("ឿ", "ៀ"):
                self.add(("tail", vowel, bool(low)), "ក" + below + vowel, "tail")
        for vowel in ("េ", "ែ", "ៃ"):
            self.add(("front", vowel), "ក" + vowel, "front")
        for char in lists["alone"]:
            self.add(("alone", char), ("ក" if char in "ះៈ" else "") + char, "base" if char not in "ះៈ" else "last")
        for key, (number, columns) in self.first.items():
            base, sign = (key[1], key[3]) if key[0] == "base" else (key[1], "") if key[0] == "alone" else ("", "")
            if columns != columns_of(lists, base, sign):
                raise SystemExit(f"{key} is {columns} columns wide, unlike what the rule says")

    def save(self, path, style, weight, bold):
        order = [".notdef", "space"] + [n for n, _ in self.parts.values()] + [f"k{i}" for i in range(len(self.pieces))]
        glyphs = {".notdef": TTGlyphPen(None).glyph(), "space": TTGlyphPen(None).glyph()}
        glyphs.update({name: glyph for name, glyph in self.parts.values()})
        for i, cell in enumerate(self.pieces):
            glyph = Glyph()
            glyph.numberOfContours = -1 if cell else 0
            if cell:
                glyph.components = []
                for name, dx, dy in cell:
                    part = GlyphComponent()
                    part.glyphName, part.x, part.y = name, dx, dy
                    part.flags = 0x0004 | (0x0400 if not glyph.components else 0)
                    glyph.components.append(part)
            glyphs[f"k{i}"] = glyph
        builder = FontBuilder(1000, isTTF=True)
        builder.setupGlyphOrder(order)
        builder.setupCharacterMap({0x20: "space", **{FIRST + i: f"k{i}" for i in range(len(self.pieces))}})
        builder.setupGlyf(glyphs, calcGlyphBounds=True)
        glyf = builder.font["glyf"]
        builder.setupHorizontalMetrics({n: (CELL, getattr(glyf[n], "xMin", 0) or 0) for n in order})
        builder.setupHorizontalHeader(ascent=950, descent=-250)
        family = "Rayu Khmer"
        builder.setupNameTable(
            {
                "copyright": "Copyright 2022 The Kantumruy Pro Project Authors (https://github.com/googlefonts/kantumruy)",
                "familyName": family,
                "styleName": style,
                "uniqueFontIdentifier": f"{VERSION:.3f};RayuKhmer-{style}",
                "fullName": f"{family} {style}",
                "version": f"Version {VERSION:.3f}",
                "psName": f"RayuKhmer-{style}",
                "licenseDescription": "This Font Software is licensed under the SIL Open Font License, Version 1.1.",
                "licenseInfoURL": "https://openfontlicense.org",
            }
        )
        builder.setupOS2(
            sTypoAscender=950, sTypoDescender=-250, sTypoLineGap=0, usWinAscent=1000, usWinDescent=400,
            usWeightClass=weight, fsSelection=0x20 if bold else 0x40, xAvgCharWidth=CELL, achVendID="RAYU",
        )
        builder.setupPost(isFixedPitch=1, keepGlyphNames=False)
        head = builder.font["head"]
        head.macStyle = 1 if bold else 0
        head.fontRevision = VERSION
        # A fixed date (2026-01-01), so that the same input always gives the same file.
        head.created = head.modified = 3849897600
        builder.font.recalcTimestamp = False
        builder.save(path)


def main():
    source = sys.argv[1]
    out = Path(sys.argv[2])
    lists = read_lists()
    for style, weight, weights in (("Regular", 400, (400, 480, 350)), ("Bold", 700, (650, 700, 600))):
        builder = Builder(source, weights)
        builder.add_all(lists)
        path = out / f"RayuKhmer-{style}.ttf"
        builder.save(path, style, weight, style == "Bold")
        print(path.name, "pieces", len(builder.pieces), "parts", len(builder.parts), "bytes", path.stat().st_size)


if __name__ == "__main__":
    main()
