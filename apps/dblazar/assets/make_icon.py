"""Generates the DBlazar app icon (original artwork, drawn in code).

    python apps/dblazar/assets/make_icon.py [preview.png]

Writes next to this script:
  dblazar.ico      16…256 px, one hand-tuned render per size (embedded in dblazar.exe)
  dblazar-256.png  the window / taskbar icon loaded at runtime

Design, in the app's Neon Night style: a dark tile with the chamfered corners of the
app's tabs (top-left + bottom-right cut), a cyan neon frame with glow, a magenta neon
strip on the bottom-right chamfer, and a blazar made of a database: a cyan cylinder with
a white-hot core on its top face, firing a magenta jet. Small sizes drop the glow/grid
and thicken strokes.
"""

import io
import struct
import sys
from pathlib import Path

from PIL import Image, ImageChops, ImageDraw, ImageFilter

HERE = Path(__file__).resolve().parent
SIZES = [16, 20, 24, 32, 40, 48, 64, 128, 256]

CYAN = (0, 229, 255)
MAGENTA = (255, 43, 214)
TILE_TOP = (16, 22, 42)
TILE_BOTTOM = (5, 6, 12)


def chamfer(x0, y0, x1, y1, c):
    """Polygon of a rect with its top-left and bottom-right corners cut by c."""
    return [(x0 + c, y0), (x1, y0), (x1, y1 - c), (x1 - c, y1), (x0, y1), (x0, y0 + c)]


def glow(layer, radius):
    """Blurred copy of a layer, for neon light under the sharp strokes."""
    return layer.filter(ImageFilter.GaussianBlur(radius))


def render(size):
    small = size <= 32
    ss = 8 if size <= 64 else 4  # supersampling
    S = size * ss
    px = S / size  # one output pixel, in canvas units

    def w(rel, min_px):
        """Stroke width: relative to the canvas, but never thinner than min_px output pixels."""
        return max(int(round(rel * S)), int(round(min_px * px)))

    img = Image.new("RGBA", (S, S), (0, 0, 0, 0))

    # ---- tile
    m = 0.03 * S if not small else 0.0
    cut = 0.24 * S
    tile = chamfer(m, m, S - m - 1, S - m - 1, cut)
    mask = Image.new("L", (S, S), 0)
    ImageDraw.Draw(mask).polygon(tile, fill=255)
    grad = Image.new("RGBA", (S, S))
    gd = ImageDraw.Draw(grad)
    for y in range(S):
        t = y / (S - 1)
        gd.line([(0, y), (S, y)], fill=tuple(int(a + (b - a) * t) for a, b in zip(TILE_TOP, TILE_BOTTOM)) + (255,))
    img.paste(grad, (0, 0), mask)

    # ---- faint cyber grid inside the tile (large sizes only)
    if size >= 48:
        grid = Image.new("RGBA", (S, S), (0, 0, 0, 0))
        g = ImageDraw.Draw(grid)
        step = S / 10
        for i in range(1, 10):
            g.line([(i * step, 0), (i * step, S)], fill=CYAN + (20,), width=max(1, int(px)))
            g.line([(0, i * step), (S, i * step)], fill=CYAN + (20,), width=max(1, int(px)))
        grid.putalpha(ImageChops.multiply(grid.getchannel("A"), mask))
        img = Image.alpha_composite(img, grid)

    # ---- neon frame (cyan) + magenta strip on the bottom-right chamfer
    frame = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    f = ImageDraw.Draw(frame)
    bw = w(0.035, 1.25)
    inset = m + bw / 2
    pts = chamfer(inset, inset, S - inset - 1, S - inset - 1, cut - bw * 0.4)
    f.line(pts + [pts[0]], fill=CYAN + (255,), width=bw, joint="curve")
    # magenta strip: the bottom-right chamfer edge, drawn over the cyan
    a, b = pts[2], pts[3]
    f.line([a, b], fill=MAGENTA + (255,), width=bw + w(0.012, 0.5))

    # ---- database cylinder (cyan), low in the tile to leave room for the jet
    db = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    d = ImageDraw.Draw(db)
    sw = w(0.03, 1.4)
    cx = 0.42 * S
    rw = (0.25 if not small else 0.27) * S  # half width
    rh = (0.085 if not small else 0.11) * S  # half height of the ellipses
    top = (0.55 if not small else 0.56) * S
    bot = (0.78 if not small else 0.76) * S
    d.rectangle([cx - rw, top, cx + rw, bot], fill=CYAN + (34,))
    d.ellipse([cx - rw, bot - rh, cx + rw, bot + rh], fill=CYAN + (34,))
    d.ellipse([cx - rw, top - rh, cx + rw, top + rh], fill=(10, 14, 28, 255))
    d.ellipse([cx - rw, top - rh, cx + rw, top + rh], fill=CYAN + (70,))
    d.ellipse([cx - rw, top - rh, cx + rw, top + rh], outline=CYAN + (255,), width=sw)
    d.line([(cx - rw + sw / 2, top), (cx - rw + sw / 2, bot)], fill=CYAN + (255,), width=sw)
    d.line([(cx + rw - sw / 2, top), (cx + rw - sw / 2, bot)], fill=CYAN + (255,), width=sw)
    for y in [bot] if small else [(top + bot) / 2, bot]:
        d.arc([cx - rw, y - rh, cx + rw, y + rh], 0, 180, fill=CYAN + (255,), width=sw)

    # ---- the jet: a magenta beam from the core towards the top right, widening, with a
    # white-hot centre line, and the core itself on the cylinder's top face
    jet = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    j = ImageDraw.Draw(jet)
    tip = (0.76 * S, 0.15 * S)
    dx, dy = tip[0] - cx, tip[1] - top
    length = (dx * dx + dy * dy) ** 0.5
    nx, ny = -dy / length, dx / length

    def beam(near, far, fill):
        """A cone around the jet's axis: half widths at the core and at the tip."""
        j.polygon(
            [
                (cx + nx * near, top + ny * near),
                (tip[0] + nx * far, tip[1] + ny * far),
                (tip[0] - nx * far, tip[1] - ny * far),
                (cx - nx * near, top - ny * near),
            ],
            fill=fill,
        )

    beam(w(0.022, 0.9), w(0.075, 1.9), MAGENTA + (255,))
    if not small:
        beam(w(0.010, 0.4), w(0.022, 0.5), (255, 225, 250, 255))
    core = w(0.062, 1.7)
    j.ellipse([cx - core * 1.5, top - core * 0.8, cx + core * 1.5, top + core * 0.8], fill=(255, 255, 255, 255))

    # ---- compose with glow (large sizes) — light is clipped to the tile
    if not small:
        light = Image.new("RGBA", (S, S), (0, 0, 0, 0))
        for layer, radius in ((frame, 0.03), (db, 0.025), (jet, 0.045)):
            light = Image.alpha_composite(light, glow(layer, radius * S))
        lm = ImageChops.multiply(light.getchannel("A"), mask)
        light.putalpha(lm.point(lambda v: min(255, int(v * 1.7))))
        img = Image.alpha_composite(img, light)
    img = Image.alpha_composite(img, db)
    img = Image.alpha_composite(img, jet)
    img = Image.alpha_composite(img, frame)
    return img.resize((size, size), Image.LANCZOS)


def write_ico(path, images):
    """ICO with one PNG-compressed entry per size (Vista+ format)."""
    blobs = []
    for im in images:
        buf = io.BytesIO()
        im.save(buf, format="PNG", optimize=True)
        blobs.append(buf.getvalue())
    out = io.BytesIO()
    out.write(struct.pack("<HHH", 0, 1, len(images)))
    offset = 6 + 16 * len(images)
    for im, blob in zip(images, blobs):
        wd, ht = im.size
        out.write(struct.pack("<BBBBHHII", wd % 256, ht % 256, 0, 0, 1, 32, len(blob), offset))
        offset += len(blob)
    for blob in blobs:
        out.write(blob)
    path.write_bytes(out.getvalue())


def main():
    renders = [render(s) for s in SIZES]
    write_ico(HERE / "dblazar.ico", renders)
    renders[-1].save(HERE / "dblazar-256.png", optimize=True)
    print("wrote", HERE / "dblazar.ico", "and", HERE / "dblazar-256.png")
    if len(sys.argv) > 1:
        # preview sheet: every size at 1x on dark and light, plus 256 big
        pad = 12
        width = sum(SIZES) + pad * (len(SIZES) + 1)
        sheet = Image.new("RGBA", (max(width, 256 + 2 * pad) * 1, 256 * 2 + 4 * pad + 2 * 48 + 40), (24, 24, 28, 255))
        x = pad
        for bg_y, bg in ((pad, (24, 24, 28, 255)), (pad + 64, (235, 235, 240, 255))):
            ImageDraw.Draw(sheet).rectangle([0, bg_y - pad // 2, sheet.width, bg_y + 52], fill=bg)
            x = pad
            for s, im in zip(SIZES[:-2], renders[:-2]):
                sheet.alpha_composite(im, (x, bg_y))
                x += s + pad
        sheet.alpha_composite(renders[-1], (pad, 150))
        sheet.alpha_composite(renders[-2], (pad * 2 + 256, 150))
        big = renders[1].resize((128, 128), Image.NEAREST)  # 20px zoomed: taskbar-size check
        sheet.alpha_composite(big, (pad * 3 + 256 + 128, 150))
        sheet.save(sys.argv[1])
        print("preview", sys.argv[1])


if __name__ == "__main__":
    main()
