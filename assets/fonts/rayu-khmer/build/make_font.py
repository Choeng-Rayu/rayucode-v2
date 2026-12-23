"""Build Rayu Khmer: every Khmer letter group, ready-made, one glyph per column.

Terminals draw text in a grid of columns. Khmer letters join, stack and are up to
twice as wide as a column, and every terminal handles that in its own way, mostly
badly. So Rayu joins the letters itself and prints pieces of this font: private
characters, each exactly one column wide. Any terminal that can show icon fonts
can show them.

The font holds the letters of several Khmer fonts, the styles that a user can choose
from. HarfBuzz joins each group, every main letter is fitted into one or two columns,
and the result is cut at the columns.

See ../README.md for how to run it.
"""

import sys
from functools import cached_property, lru_cache
from pathlib import Path

import pathops
import uharfbuzz as hb
from fontTools.fontBuilder import FontBuilder
from fontTools.pens.cu2quPen import Cu2QuPen
from fontTools.pens.recordingPen import DecomposingRecordingPen
from fontTools.pens.transformPen import TransformPen
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib import TTFont
from fontTools.ttLib.tables._g_l_y_f import Glyph, GlyphComponent
from fontTools.varLib.instancer import instantiateVariableFont

VERSION = 2.2  # Rayu replaces installed fonts with a lower number
# The first private character of each style. They stay behind those of icon fonts, which
# end at 0xF1AF0, and clear of 0xFE4E5 to 0xFE837: Noto Color Emoji, the emoji font of
# most Linux systems, has flags and keys there. 0xF4300 to 0xF93FF is free for more.
FIRST = (0xF9400, 0xFB700, 0xF2000)
ROOM = 0x2300  # private characters for each style
CELL = 588  # width of a column in thousandths of the font size
SIDE = 24  # free space on each side of a letter
KA = 558  # height of the letter ka, next to Latin letters
OVERLAP = 34  # how far a cut letter reaches into the next column
SIGN = "\u17d2"  # the next letter goes below
RING = "\u25cc"  # stands for the letter that a sign misses
FRONT = {"\u17be": "\u17c1", "\u17bf": "\u17c1", "\u17c0": "\u17c1", "\u17c4": "\u17c1", "\u17c5": "\u17c1"}
FRONT |= {vowel: vowel for vowel in "\u17c1\u17c2\u17c3"}  # vowel -> its part in front

# The styles in the order of the terminal UI. For each weight of our font: how to get
# normal, narrowed and widened letters. Narrowed letters are a bit heavier and widened
# ones a bit lighter, so that all strokes look equally thick. That is done with the
# axes of a variable font, or by making the strokes thicker (across, down).
STYLES = [
    (
        "KantumruyPro[wght].ttf",
        [({"wght": 400}, None), ({"wght": 480}, None), ({"wght": 350}, None)],
        [({"wght": 650}, None), ({"wght": 700}, None), ({"wght": 600}, None)],
    ),
    (
        "NotoSansKhmer[wdth,wght].ttf",
        [({"wght": 400, "wdth": 100}, None), ({"wght": 420, "wdth": 72}, None), ({"wght": 350, "wdth": 100}, None)],
        [({"wght": 680, "wdth": 100}, None), ({"wght": 700, "wdth": 72}, None), ({"wght": 620, "wdth": 100}, None)],
    ),
    (
        "Siemreap.ttf",
        [({}, None), ({}, (22, 0)), ({}, None)],
        [({}, (38, 14)), ({}, (56, 14)), ({}, (30, 14))],
    ),
]

HERE = Path(__file__).resolve().parent.parent


def read_lists():
    lists = {}
    for line in (HERE / "pieces.txt").read_text(encoding="utf-8").splitlines():
        if line and not line.startswith("#"):
            name, value = (part.strip() for part in line.split("="))
            words = " " in value or value == "-"
            lists[name] = ["" if v == "-" else v for v in value.split()] if words else list(value)
    return lists


def columns_of(lists, base, signs):
    """How many columns a base takes with these signs. The terminal UI has the same rule."""
    if base in lists["wide"] or base in lists["wide_aa"] and ("\u17b6" in signs or "\u17c5" in signs):
        return 2
    return {"\u17d8": 4, "\u17da": 2}.get(base, 1)


class Letters:
    """The outlines of a font, scaled. A part of a glyph is a tuple (glyph, index, cuts)."""

    def __init__(self, font, size, thicker):
        self.size, self.thicker = size, thicker
        self.glyphs = font.getGlyphSet()

    @lru_cache(maxsize=None)
    def path(self, name):
        glyph, index, cuts = name if isinstance(name, tuple) else (name, 0, ())
        recording = DecomposingRecordingPen(self.glyphs)
        self.glyphs[glyph].draw(recording)
        path = pathops.Path()
        left = ([0, *cuts])[index]
        recording.replay(TransformPen(path.getPen(glyphSet=None), (self.size, 0, 0, self.size, -left * self.size, 0)))
        if cuts:
            # Each outline belongs to the part of the glyph in which it starts.
            chosen = pathops.Path()
            for contour in path.contours:
                start = contour.bounds[0] / self.size + left
                if sum(start >= cut for cut in cuts) == index:
                    contour.draw(chosen.getPen(glyphSet=None))
            path = chosen
        if self.thicker and len(list(path)):
            across, down = self.thicker
            # Strokes grow on both sides. Stretched letters grow less in that direction.
            stretch = across / max(down, 0.5)
            path = path.transform(1, 0, 0, stretch)
            outline = pathops.Path(path)
            outline.stroke(across, pathops.LineCap.BUTT_CAP, pathops.LineJoin.MITER_JOIN, 3)
            path = pathops.op(path, outline, pathops.PathOp.UNION).transform(1, 0, 0, 1 / stretch)
        return path

    @lru_cache(maxsize=None)
    def ink(self, name):
        path = self.path(name)
        return path.bounds if len(list(path)) else None


class Source:
    """One of the Khmer fonts, in one weight of ours."""

    def __init__(self, path, weights):
        def letters(axes, thicker, size):
            font = TTFont(path)
            return Letters(instantiateVariableFont(font, axes) if axes else font, size, thicker)

        self.path = path
        self.names = TTFont(path).getGlyphOrder()
        self.chars = TTFont(path).getBestCmap()
        self.shaper = hb.Font(hb.Face(hb.Blob.from_file_path(str(path))))
        if weights[0][0]:
            self.shaper.set_variations(weights[0][0])
        ka = letters(weights[0][0], None, 1).ink(self.chars[0x1780])
        # The fonts draw their letters in different sizes.
        self.size = KA / (ka[3] - ka[1])
        self.normal, self.narrowed, self.widened = (letters(a, t, self.size) for a, t in weights)

    def advance(self, glyph):
        return self.shaper.get_glyph_h_advance(self.names.index(glyph))

    def shape(self, text):
        """The glyphs of `text`: name, place, and how far each moves the next one."""
        buffer = hb.Buffer()
        buffer.add_str(text)
        buffer.script, buffer.language, buffer.direction = "Khmr", "km", "ltr"
        hb.shape(self.shaper, buffer)
        glyphs = [
            [self.names[info.codepoint], place.x_offset, place.y_offset, place.x_advance]
            for info, place in zip(buffer.glyph_infos, buffer.glyph_positions)
        ]
        # Some fonts have what stands in front and the letter as one glyph.
        before = [FRONT[ch] for ch in text if ch in FRONT] + [ch for a, ch in zip(text, text[1:]) if a == SIGN and ch == "\u179a"]
        width = self.advance(self.chars[0x17C1])
        at = next((i for i, g in enumerate(glyphs) if g[3]), 0)
        if before and glyphs[at][3] > 1.3 * width:
            cuts = tuple(width * (i + 1) for i in range(len(before)))
            name, x, y, advance = glyphs[at]
            glyphs[at : at + 1] = [
                [(name, i, cuts), x, y, width if i < len(before) else advance - cuts[-1]] for i in range(len(before) + 1)
            ]
        x, out = 0, []
        for name, dx, dy, advance in glyphs:
            out.append((name, (x + dx) * self.size, dy * self.size, advance * self.size))
            x += advance
        return out

    @staticmethod
    def kinds(text):
        """The main letters of a group in the order they are drawn, left to right."""
        below = [text[i + 1] for i, ch in enumerate(text[:-1]) if ch == SIGN]
        order = []
        if any(ch in FRONT for ch in text):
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


class Home:
    """A main letter and the columns it was fitted into. Signs keep their place on it."""

    def __init__(self, x, normal, fitted, low, high):
        self.x, self.normal, self.fitted, self.low, self.high = x, normal, fitted, low, high

    @cached_property
    def scale(self):
        return (self.fitted[1] - self.fitted[0]) / (self.normal[1] - self.normal[0])

    def at(self, x):
        return self.fitted[0] + (x - self.x - self.normal[0]) * self.scale


class Pieces:
    """The pieces of one style in one weight, and the outlines they are made of."""

    def __init__(self, source, lists, prefix, other=None):
        self.source, self.lists, self.prefix, self.other = source, lists, prefix, other
        self.parts = {}  # outlines used by the pieces
        self.pieces = []  # one list of (part, dx, dy) per private character
        self.first = {}  # piece -> number of its first character
        self.add_all()

    def fit(self, name, advance, kind, left, right, reach):
        """Fit a main letter between `left` and `right`: weight, scale, place, ink used.

        `reach` is the right edge of a vowel that belongs to the letter, if any."""
        source = self.source

        def used(ink):
            # Only the part of a letter in its own place is fitted, not what it reaches
            # under or over its neighbours.
            if kind in ("beside", "tail"):
                return max(ink[0], 0), reach or min(ink[2], advance)
            return ink[0], reach or ink[2]

        normal = used(source.normal.ink(name))
        letters = source.normal
        scale = (right - left) / max(normal[1] - normal[0], 1)
        if reach:
            pass  # both have to come from the same weight
        elif scale < 0.86:
            letters = source.narrowed
        elif scale > 1.05:
            letters = source.widened
        own = used(letters.ink(name))
        scale = min((right - left) / max(own[1] - own[0], 1), 1.22)
        free = (right - left) - scale * (own[1] - own[0])
        # What stands in front of a letter is closer to that than to the letter
        # before, but not so close that the free space looks like a word space.
        at = {"front": 0.6, "ro": 0.8, "beside": 0.35, "tail": 0.35}.get(kind, 0.5)
        dx = left + free * at - scale * own[0]
        return letters, scale, dx, normal, (scale * own[0] + dx, scale * own[1] + dx)

    def layout(self, text, columns_of_base):
        """The joined `text` in columns: [(letters, glyph, scale, dx, dy)], [(kind, column, columns)]."""
        glyphs = [g for g in self.source.shape(text) if self.source.normal.ink(g[0]) or g[3]]
        order = self.source.kinds(text)
        main = [g for g in glyphs if g[3]]
        # Most fonts join the vowel aa, and that of au, with its letter, but not always.
        holder = "beside" if "beside" in order else "base"
        aa = main[order.index(holder) + 1] if len(main) == len(order) + 1 else None
        if len(main) - bool(aa) != len(order):
            raise SystemExit(f"{self.source.path.name}: {text!r}: expected {order}, got {glyphs}")
        placed, column, spans, home = [], 0, [], None
        for glyph in glyphs:
            name, x, y, advance = glyph
            if glyph is aa:
                continue
            if not advance:
                placed.append(self.place_sign(name, x, y, home))
                continue
            kind = order[len(spans)]
            columns = columns_of_base if kind == "base" else 1
            low, high = column * CELL, (column + columns) * CELL
            left, right = low + SIDE, high - SIDE
            # The vowel in front and ro share one column.
            if kind == "front" and order[1] == "ro":
                right = left + (CELL - 2 * SIDE) // 2 - 4
                columns = 0
            elif kind == "ro" and order[0] == "front":
                left, right = low + CELL // 2 + 4, high - 6
            joined = aa and kind == holder
            reach = aa[1] - x + self.source.normal.ink(aa[0])[2] if joined else None
            letters, scale, dx, normal, fitted = self.fit(name, advance, kind, left, right, reach)
            placed.append((letters, name, scale, dx, y))
            if joined:
                placed.append((letters, aa[0], scale, dx + scale * (aa[1] - x), aa[2]))
            home = Home(x, normal, fitted, low, high)
            spans.append((kind, column, max(columns, 1)))
            column += columns
        return placed, spans

    def place_sign(self, name, x, y, home):
        """A sign keeps its place on its letter, but is narrowed less."""
        letters = self.source.normal
        ink = letters.ink(name)
        scale = min(max(home.scale, 0.78), 0.92, (home.high - home.low - 12) / (ink[2] - ink[0]))
        if abs(x - home.x + ink[2] - home.normal[1]) < 80:
            dx = home.at(x + ink[2]) - scale * ink[2]
        elif abs(x - home.x + ink[0] - home.normal[0]) < 80:
            dx = home.at(x + ink[0]) - scale * ink[0]
        else:
            dx = (home.at(x + ink[0]) + home.at(x + ink[2])) / 2 - scale * (ink[0] + ink[2]) / 2
        dx = min(max(dx, home.low + 6 - scale * ink[0]), home.high - 6 - scale * ink[2])
        return letters, name, scale, dx, y

    def part(self, letters, name, scale, dx, low, high):
        """An outline, cut at `low` and `high` if it reaches past them, and its offset."""
        scale = round(scale, 3)
        dx = round(dx)
        ink = letters.ink(name)
        left, right = scale * ink[0] + dx, scale * ink[2] + dx
        if right <= low + 6 or left >= high - 6:
            return None
        cut = (low if left < low - 2 else None, high if right > high + 2 else None)
        whole = cut == (None, None)
        key = (id(letters), name, scale) + (() if whole else (dx, *cut))
        if key not in self.parts:
            path = letters.path(name).transform(scale, 0, 0, 1, 0 if whole else dx, 0)
            if not whole:
                a, b = (-9000 if cut[0] is None else cut[0]), (9000 if cut[1] is None else cut[1])
                box = pathops.Path()
                edge = box.getPen()
                edge.moveTo((a, -9000))
                for corner in ((b, -9000), (b, 9000), (a, 9000)):
                    edge.lineTo(corner)
                edge.closePath()
                path = pathops.op(path, box, pathops.PathOp.INTERSECTION)
            if not whole or letters.thicker:
                # Outlines must all turn the same way, or text renderers make some
                # strokes of a piece thinner than others.
                path.simplify(fix_winding=True, clockwise=True)
            pen = TTGlyphPen(None)
            path.draw(Cu2QuPen(pen, 1.0, reverse_direction=False))
            self.parts[key] = (f"{self.prefix}part{len(self.parts)}", pen.glyph())
        part, glyph = self.parts[key]
        return (part, 0 if not whole else dx) if glyph.numberOfContours else None

    def lacks(self, text):
        """Whether the font has no letter or no small form for something in `text`."""
        chars = self.source.chars
        if any(ord(ch) not in chars for ch in text):
            return True
        # Without a small form, fonts show the sign for it and then the whole letter.
        return SIGN in text[:-1] and any(g[0] == chars[ord(SIGN)] for g in self.source.shape(text))

    def add(self, key, text, kind):
        """Add the columns of the part of `text` that is of this kind."""
        if self.other and self.lacks(text):
            # Old letters and signs that only some fonts have.
            first, columns = self.other.first[key]
            self.first[key] = (len(self.pieces), columns)
            self.pieces += self.other.pieces[first : first + columns]
            return
        columns = columns_of(self.lists, key[1], key[3] if len(key) > 3 else "") if kind == "base" else 1
        placed, spans = self.layout(text, columns)
        column = next(c for k, c, _ in spans if k == kind)
        end = max(c + n for _, c, n in spans)
        self.first[key] = (len(self.pieces), columns)
        for c in range(column, column + columns):
            low, high = c * CELL, (c + 1) * CELL
            cell = []
            for letters, name, scale, dx, dy in placed:
                if not letters.ink(name):
                    continue
                # Only what is cut needs the overlap; it hides the seam in terminals
                # whose columns are wider than ours.
                part = self.part(letters, name, scale, dx, low if c else -9000, high + OVERLAP if c + 1 < end else 9000)
                if part:
                    cell.append((part[0], round(part[1]) - low, round(dy)))
            self.pieces.append(cell)

    def add_under(self, letter):
        """A letter that is written below, alone in a column."""
        if self.other and self.lacks("ក" + SIGN + letter):
            self.first["under", letter] = (len(self.pieces), 1)
            self.pieces.append(self.other.pieces[self.other.first["under", letter][0]])
            return
        name, _, y, _ = next(g for g in self.source.shape("ក" + SIGN + letter)[1:] if self.source.normal.ink(g[0]))
        letters = self.source.normal
        ink = letters.ink(name)
        scale = min(0.92, (CELL - 2 * SIDE) / (ink[2] - ink[0]))
        dx = CELL / 2 - scale * (ink[0] + ink[2]) / 2
        part = self.part(letters, name, scale, dx, -9000, 9000)
        self.first["under", letter] = (len(self.pieces), 1)
        self.pieces.append([(part[0], round(part[1]), round(y))])

    def add_all(self):
        """The order here numbers the pieces. The terminal UI has the same loops."""
        lists = self.lists
        for base in lists["bases"]:
            for signs in lists["signs"]:
                self.add(("base", base, "", signs), base + signs, "base")
        for base in lists["vowels"]:
            for signs in lists["vowel_signs"]:
                self.add(("base", base, "", signs), base + signs, "base")
        for base in lists["bases"]:
            for low in lists["below"]:
                for signs in lists.get(base + low, []):
                    self.add(("base", base, low, signs), base + SIGN + low + signs, "base")
        for base in lists["bases"] + lists["vowels"]:
            for beside in lists["beside"]:
                self.add(("base", base, beside, ""), base + SIGN + beside, "base")
        for beside in lists["beside"]:
            for signs in lists["signs"]:
                self.add(("beside", beside, signs), "ក" + SIGN + beside + signs, "beside")
        for low in lists["below"]:
            self.add_under(low)
        for below in ("", SIGN + "ត"):
            for vowel in ("", "េ", "ែ", "ៃ"):
                self.add(("ro", vowel, bool(below)), "ក" + below + SIGN + "រ" + vowel, "ro")
            for vowel in ("ឿ", "ៀ"):
                self.add(("tail", vowel, bool(below)), "ក" + below + vowel, "tail")
        for vowel in ("េ", "ែ", "ៃ"):
            self.add(("front", vowel), "ក" + vowel, "front")
        for char in lists["alone"]:
            last = char in "ះៈ"
            self.add(("alone", char), "ក" + char if last else char, "last" if last else "base")
        for signs in lists["signs"]:
            key = ("base", RING, "", signs)
            if self.other:  # fonts join this circle in different ways, and nobody writes it
                self.first[key] = (len(self.pieces), 1)
                self.pieces.append(self.other.pieces[self.other.first[key][0]])
            else:
                self.add(key, RING + signs, "base")
        if len(self.pieces) > ROOM:
            raise SystemExit(f"{len(self.pieces)} pieces do not fit into the room for a style")


def save(path, styles, style_name, weight, bold):
    empty = TTGlyphPen(None).glyph
    glyphs = {".notdef": empty(), "space": empty()}
    chars = {0x20: "space"}
    for index, style in enumerate(styles):
        glyphs.update(dict(style.parts.values()))
        for number, cell in enumerate(style.pieces):
            glyph = Glyph()
            glyph.numberOfContours = -1 if cell else 0
            if cell:
                glyph.components = []
                for name, dx, dy in cell:
                    part = GlyphComponent()
                    part.glyphName, part.x, part.y = name, dx, dy
                    part.flags = 0x0004 | (0x0400 if not glyph.components else 0)
                    glyph.components.append(part)
            glyphs[f"{style.prefix}k{number}"] = glyph
            chars[FIRST[index] + number] = f"{style.prefix}k{number}"
    builder = FontBuilder(1000, isTTF=True)
    builder.setupGlyphOrder(list(glyphs))
    builder.setupCharacterMap(chars)
    builder.setupGlyf(glyphs, calcGlyphBounds=True)
    glyf = builder.font["glyf"]
    builder.setupHorizontalMetrics({n: (CELL, getattr(glyf[n], "xMin", 0) or 0) for n in glyphs})
    builder.setupHorizontalHeader(ascent=950, descent=-250)
    family = "Rayu Khmer"
    builder.setupNameTable(
        {
            "copyright": (HERE / "OFL.txt").read_text(encoding="utf-8").split("\n\n")[0],
            "familyName": family,
            "styleName": style_name,
            "uniqueFontIdentifier": f"{VERSION:.3f};RayuKhmer-{style_name}",
            "fullName": f"{family} {style_name}",
            "version": f"Version {VERSION:.3f}",
            "psName": f"RayuKhmer-{style_name}",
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
    folder, out = Path(sys.argv[1]), Path(sys.argv[2])
    lists = read_lists()
    for name, weight, column in (("Regular", 400, 1), ("Bold", 700, 2)):
        styles = []
        for index, style in enumerate(STYLES):
            source = Source(folder / style[0], style[column])
            styles.append(Pieces(source, lists, f"s{index}", styles[0] if styles else None))
        if any(style.first != styles[0].first for style in styles):
            raise SystemExit("the styles do not have the same pieces")
        path = out / f"RayuKhmer-{name}.ttf"
        save(path, styles, name, weight, name == "Bold")
        parts = sum(len(style.parts) for style in styles)
        print(f"{path.name}: {len(styles)} styles, {len(styles[0].pieces)} pieces each, {parts} parts, {path.stat().st_size} bytes")


if __name__ == "__main__":
    main()
