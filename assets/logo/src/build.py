"""Build every deliverable from geom.final() and wordmark.py."""
import os
import struct

import geom
import png
import raster
import wordmark as wm
from geom import RR, TILT

ROOT = os.path.normpath(os.path.join(os.path.dirname(__file__), ".."))
CHAR, LIGHT, AMBER = "#2E3135", "#E6E8EB", "#CF7016"
BAR_LIGHT, BAR_DARK = "#F3F3F3", "#202020"
SIZES = (16, 24, 32, 48, 256)
APP_MARK = 96  # header mark texture: crisp up to about 3x a 32-point display size
F_ICON = {16: 0.9, 24: 0.875, 32: 0.85, 48: 0.85, 256: 0.85}  # mark scale inside the tile
MARK_CY = 23.85  # vertical centre of the mark's bounding box


def n(v):
    return f"{v:.4f}".rstrip("0").rstrip(".")


# ---------------------------------------------------------------------------------------
# SVG


def mark_body(ncol, acol, uid):
    back, front = geom.final().shapes
    g = front.knock
    rot = f"rotate({n(front.rot)} {n(front.cx)} {n(front.cy)})"
    fx, fy = front.cx - front.w / 2, front.cy - front.h / 2
    bx, by = back.cx - back.w / 2, back.cy - back.h / 2
    defs = (f'<mask id="{uid}" maskUnits="userSpaceOnUse" x="0" y="0" width="48" height="48">'
            f'<rect width="48" height="48" fill="#fff"/>'
            f'<rect x="{n(fx - g)}" y="{n(fy - g)}" width="{n(front.w + 2 * g)}" '
            f'height="{n(front.h + 2 * g)}" rx="{n(front.r + g)}" transform="{rot}" fill="#000"/>'
            f'</mask>')
    body = (f'<rect x="{n(bx)}" y="{n(by)}" width="{n(back.w)}" height="{n(back.h)}" '
            f'rx="{n(back.r)}" fill="{ncol}" mask="url(#{uid})"/>'
            f'<rect x="{n(fx)}" y="{n(fy)}" width="{n(front.w)}" height="{n(front.h)}" '
            f'rx="{n(front.r)}" transform="{rot}" fill="{acol}"/>')
    return defs, body


def svg_mark(ncol, acol, uid, title):
    defs, body = mark_body(ncol, acol, uid)
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 48 48" width="48" height="48">'
            f'<title>{title}</title><defs>{defs}</defs>{body}</svg>\n')


def svg_app_icon(uid="bm-icon-gap"):
    f = F_ICON[256]
    defs, body = mark_body(LIGHT, AMBER, uid)
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 48 48" width="256" height="256">'
            f'<title>Batch Mover app icon</title><defs>{defs}</defs>'
            f'<rect x="2" y="2" width="44" height="44" rx="10" fill="{CHAR}"/>'
            f'<g transform="translate(24 24) scale({n(f)}) translate(-24 {n(-MARK_CY)})">{body}</g>'
            f'</svg>\n')


CAP = 18.0          # wordmark cap height in mark units
TEXT_X = 52.0       # wordmark starts 10 units after the mark's right edge (42)
BASELINE = 24 + CAP / 2


def wordmark_path():
    parts, width = wm.wordmark()
    s = CAP / wm.C
    d = "".join(wm.translate_path(p_d, TEXT_X + dx * s, BASELINE - CAP, s)
                for dx, p_d in _parts(parts))
    return d, width * s


def _parts(parts):
    import re
    for p in parts:
        m = re.match(r'<path transform="translate\(([-\d.]+) 0\)" d="([^"]+)"/>', p)
        yield float(m.group(1)), m.group(2)


def svg_lockup(ncol, acol, tcol, uid, title, bg=None):
    defs, body = mark_body(ncol, acol, uid)
    d, tw = wordmark_path()
    x0, x1 = 2.0, TEXT_X + tw + 4.0
    W = x1 - x0
    bgrect = f'<rect x="{n(x0)}" y="0" width="{n(W)}" height="48" fill="{bg}"/>' if bg else ""
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="{n(x0)} 0 {n(W)} 48" '
            f'width="{n(W * 4)}" height="192"><title>{title}</title><defs>{defs}</defs>{bgrect}'
            f'{body}<path fill="{tcol}" d="{d}"/></svg>\n')


# ---------------------------------------------------------------------------------------
# Icon frames (pixel-fitted per size) and ICO


def icon_frame(S, colours=None):
    f = F_ICON[S]
    k = S / 48

    def T(x, y):
        return (24 + (x - 24) * f) * k, (24 + (y - MARK_CY) * f) * k

    snap = S <= 48
    x0, y0 = T(22, 4)
    x1, y1 = T(42, 30)
    if snap:
        x0, y0, x1, y1 = (round(v) for v in (x0, y0, x1, y1))
    r = max(1.0, 4 * f * k)
    g = max(1.3, 4 * f * k)
    w, h = x1 - x0, y1 - y0
    cx, cy = T(18, 29.5)
    if snap:
        cx, cy = round(cx * 2) / 2, round(cy * 2) / 2
    mark = geom.Mark("icon", "icon", "A", [
        RR.box(x0, y0, x1, y1, r=r),
        RR(cx, cy, w, h, r=r, rot=TILT, role="a", knock=g),
    ])
    pi = max(1, round(2 * k)) if snap else 2 * k
    plate = RR(S / 2, S / 2, S - 2 * pi, S - 2 * pi, r=10 * k)
    cols = colours or {"n": LIGHT, "a": AMBER}
    return raster.render(mark, S, cols, plate=(CHAR, 0, 0), plate_rr=plate, grid=S,
                         ss=8 if S <= 48 else 3)


def bmp_dib(S, rgba):
    mask_row = ((S + 31) // 32) * 4
    hdr = struct.pack("<IiiHHIIiiII", 40, S, S * 2, 1, 32, 0, S * S * 4 + mask_row * S, 0, 0, 0, 0)
    px = bytearray()
    for y in range(S - 1, -1, -1):
        for x in range(S):
            o = (y * S + x) * 4
            px += bytes((rgba[o + 2], rgba[o + 1], rgba[o], rgba[o + 3]))
    mask = bytearray()
    for y in range(S - 1, -1, -1):
        row = bytearray(mask_row)
        for x in range(S):
            if rgba[(y * S + x) * 4 + 3] == 0:
                row[x // 8] |= 0x80 >> (x % 8)
        mask += row
    return hdr + bytes(px) + bytes(mask)


def write_ico(frames, path):
    images = []
    for S, rgba in frames:
        images.append((S, png.encode(S, S, rgba) if S >= 256 else bmp_dib(S, rgba)))
    out = struct.pack("<HHH", 0, 1, len(images))
    offset = 6 + 16 * len(images)
    blob = b""
    for S, data in images:
        b = S if S < 256 else 0
        out += struct.pack("<BBBBHHII", b, b, 0, 0, 1, 32, len(data), offset + len(blob))
        blob += data
    with open(path, "wb") as fh:
        fh.write(out + blob)


def read_ico(path):
    """Parse back the directory, to verify the file."""
    data = open(path, "rb").read()
    _, typ, count = struct.unpack("<HHH", data[:6])
    out = []
    for i in range(count):
        w, h, _, _, planes, bpp, size, off = struct.unpack("<BBBBHHII", data[6 + 16 * i:22 + 16 * i])
        kind = "PNG" if data[off:off + 8] == b"\x89PNG\r\n\x1a\n" else "DIB"
        out.append((w or 256, h or 256, bpp, size, kind))
    return typ, out


# ---------------------------------------------------------------------------------------


def main():
    d = lambda *p: os.path.join(ROOT, *p)
    for sub in ("mark", "icon", "icon/png", "lockup", "preview"):
        os.makedirs(d(sub), exist_ok=True)
    files = {
        "mark/batch-mover-mark-mono.svg": svg_mark(CHAR, CHAR, "bm-gap", "Batch Mover mark, mono"),
        "mark/batch-mover-mark-mono-reversed.svg": svg_mark(LIGHT, LIGHT, "bm-gap", "Batch Mover mark, mono for dark backgrounds"),
        "mark/batch-mover-mark-colour.svg": svg_mark(CHAR, AMBER, "bm-gap", "Batch Mover mark, colour"),
        "mark/batch-mover-mark-dark.svg": svg_mark(LIGHT, AMBER, "bm-gap", "Batch Mover mark, colour for dark backgrounds"),
        "icon/batch-mover-app-icon.svg": svg_app_icon(),
        "lockup/batch-mover-lockup.svg": svg_lockup(CHAR, AMBER, CHAR, "bm-gap", "Batch Mover lockup"),
        "lockup/batch-mover-lockup-dark.svg": svg_lockup(LIGHT, AMBER, LIGHT, "bm-gap", "Batch Mover lockup, dark backgrounds"),
        "lockup/batch-mover-lockup-mono.svg": svg_lockup(CHAR, CHAR, CHAR, "bm-gap", "Batch Mover lockup, mono"),
    }
    for name, text in files.items():
        with open(d(name), "w", encoding="utf-8") as fh:
            fh.write(text)
    frames = []
    for S in SIZES:
        rgba = icon_frame(S)
        frames.append((S, rgba))
        with open(d("icon", "png", f"batch-mover-{S}.png"), "wb") as fh:
            fh.write(png.encode(S, S, rgba))
    write_ico(frames, d("icon", "batch-mover.ico"))
    print("ico:", read_ico(d("icon", "batch-mover.ico")))
    # Freestanding mark PNGs for the preview (light and dark versions).
    for S in SIZES:
        for key, cols in (("colour", {"n": CHAR, "a": AMBER}), ("dark", {"n": LIGHT, "a": AMBER})):
            rgba = raster.render(geom.final(), S, cols, ss=8 if S <= 48 else 3)
            with open(d("preview", f"mark-{key}-{S}.png"), "wb") as fh:
                fh.write(png.encode(S, S, rgba))
    # The mark the app's header shows on its dark panel (src-rust/ui.rs, `header_mark`).
    os.makedirs(d("mark", "png"), exist_ok=True)
    rgba = raster.render(geom.final(), APP_MARK, {"n": LIGHT, "a": AMBER}, ss=3)
    with open(d("mark", "png", f"batch-mover-mark-dark-{APP_MARK}.png"), "wb") as fh:
        fh.write(png.encode(APP_MARK, APP_MARK, rgba))
    print("wordmark width (units):", round(wordmark_path()[1], 2))


if __name__ == "__main__":
    main()
