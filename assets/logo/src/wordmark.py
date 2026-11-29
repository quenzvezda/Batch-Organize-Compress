"""A constructed geometric wordmark for "Batch Mover", as filled outlines (SVG path data).

No font is used: every glyph is built from stems (rectangles), rings and ring segments
(circular arcs) and straight diagonals, on a cap-height grid. Fill rule: nonzero; every
piece is drawn clockwise and holes counter-clockwise, so overlapping pieces simply union.

Units: cap height C = 100, baseline at y = 100, cap line at y = 0 (y down).
"""
import math

C = 100.0          # cap height
X = 72.0           # x-height
W = 13.0           # stem weight (medium)
WH = 11.5          # horizontal bars slightly thinner (optical)
OV = 1.5           # overshoot of round letters
BASE = C
XTOP = C - X


def f(v):
    return f"{v:.2f}".rstrip("0").rstrip(".")


def rect(x0, y0, x1, y1):
    return f"M{f(x0)} {f(y0)}H{f(x1)}V{f(y1)}H{f(x0)}Z"


def poly(pts):
    return "M" + "L".join(f"{f(x)} {f(y)}" for x, y in pts) + "Z"


def circle(cx, cy, r, cw=True):
    s = 1 if cw else 0
    return (f"M{f(cx - r)} {f(cy)}A{f(r)} {f(r)} 0 1 {s} {f(cx + r)} {f(cy)}"
            f"A{f(r)} {f(r)} 0 1 {s} {f(cx - r)} {f(cy)}Z")


def ring(cx, cy, ro, ri):
    return circle(cx, cy, ro, True) + circle(cx, cy, ri, False)


def pt(cx, cy, r, deg):
    a = math.radians(deg)
    return cx + r * math.cos(a), cy + r * math.sin(a)


def arc_band(cx, cy, ro, ri, a0, a1):
    """Ring segment from angle a0 to a1 (degrees, y down so positive = clockwise on
    screen), radial terminals. Drawn clockwise."""
    sweep = (a1 - a0) % 360
    large = 1 if sweep > 180 else 0
    p0, p1 = pt(cx, cy, ro, a0), pt(cx, cy, ro, a1)
    q1, q0 = pt(cx, cy, ri, a1), pt(cx, cy, ri, a0)
    return (f"M{f(p0[0])} {f(p0[1])}A{f(ro)} {f(ro)} 0 {large} 1 {f(p1[0])} {f(p1[1])}"
            f"L{f(q1[0])} {f(q1[1])}A{f(ri)} {f(ri)} 0 {large} 0 {f(q0[0])} {f(q0[1])}Z")


def arc_band_vcut(cx, cy, ro, ri, xcut, upper_first=True):
    """Ring with the part right of x = xcut removed (vertical terminals), i.e. a 'c'."""
    ao = math.degrees(math.acos((xcut - cx) / ro))
    ai = math.degrees(math.acos((xcut - cx) / ri))
    # outer from -ao (upper right) the long way round through the left to +ao (lower right)
    # clockwise: lower-right terminal, through the bottom, left and top, to upper right
    p0, p1 = pt(cx, cy, ro, ao), pt(cx, cy, ro, -ao)
    q1, q0 = pt(cx, cy, ri, -ai), pt(cx, cy, ri, ai)
    return (f"M{f(p0[0])} {f(p0[1])}A{f(ro)} {f(ro)} 0 1 1 {f(p1[0])} {f(p1[1])}"
            f"L{f(q1[0])} {f(q1[1])}A{f(ri)} {f(ri)} 0 1 0 {f(q0[0])} {f(q0[1])}Z")


def d_bowl(x0, y0, y1, xr, w_v, w_h):
    """A 'D'-shaped bowl attached to a stem at x0: top and bottom bars from x0, a
    semicircle on the right ending at xr. Outer minus inner."""
    h = y1 - y0
    r = h / 2
    cx = xr - r
    cy = y0 + r
    ri = r - w_v
    outer = (f"M{f(x0)} {f(y0)}H{f(cx)}A{f(r)} {f(r)} 0 0 1 {f(cx)} {f(y1)}H{f(x0)}Z")
    inner = (f"M{f(x0)} {f(y0 + w_h)}V{f(y1 - w_h)}H{f(cx)}"
             f"A{f(ri)} {f(r - w_h)} 0 0 0 {f(cx)} {f(y0 + w_h)}Z")
    return outer + inner


# ---------------------------------------------------------------------------------------
# Glyphs: each returns (path, advance). Glyph origin at its left sidebearing.

SB_STRAIGHT = 9.0
SB_ROUND = 5.0


def g_B():
    ym = 47.0  # centre of the middle bar
    stem = rect(0, 0, W, C)
    upper = d_bowl(0, 0, ym + WH / 2, 50.0, W, WH)
    lower = d_bowl(0, ym - WH / 2, C, 56.0, W, WH)
    return stem + upper + lower, 56.0


def bowl_o(cx):
    r = X / 2 + OV
    return ring(cx, BASE - X / 2, r, r - W)


def g_a():
    r = X / 2 + OV
    cx = r
    return bowl_o(cx) + rect(2 * r - W, XTOP, 2 * r, C), 2 * r


def g_t():
    top = XTOP - 20.0
    stem_x = 9.0
    stem = rect(stem_x, top, stem_x + W, C)
    bar = rect(0, XTOP, stem_x + W + 12.0, XTOP + WH)
    return stem + bar, stem_x + W + 12.0


def g_c():
    r = X / 2 + OV
    cx = r
    xcut = cx + r * math.cos(math.radians(58))
    return arc_band_vcut(cx, BASE - X / 2, r, r - W, xcut), xcut


def g_h(width=58.0):
    ro = width / 2
    cy = XTOP + ro
    stem = rect(0, 0, W, C)
    arch = arc_band(ro, cy, ro, ro - W, 180, 360)
    right = rect(width - W, cy, width, C)
    return stem + arch + right, width


def g_M():
    width = 86.0
    wh = 13.0  # horizontal width of the diagonals at top/bottom
    stems = rect(0, 0, W, C) + rect(width - W, 0, width, C)
    mid = width / 2
    vy = C - 6.0  # vertex just above the baseline, flat
    left = poly([(0, 0), (wh, 0), (mid + wh / 2, vy), (mid - wh / 2, vy)])
    right = poly([(width - wh, 0), (width, 0), (mid + wh / 2, vy), (mid - wh / 2, vy)])
    return stems + left + right, width


def g_o():
    r = X / 2 + OV
    return bowl_o(r), 2 * r


def g_v():
    width = 64.0
    wh = 13.5
    mid = width / 2
    left = poly([(0, XTOP), (wh, XTOP), (mid + wh / 2, C), (mid - wh / 2, C)])
    right = poly([(width - wh, XTOP), (width, XTOP), (mid + wh / 2, C), (mid - wh / 2, C)])
    return left + right, width


def g_e():
    r = X / 2 + OV
    cx, cy = r, BASE - X / 2
    # ring from the bar (0 deg) round through the top, left and bottom to the lower right
    ro, ri = r, r - W
    a_end = 40.0  # lower-right terminal, radial
    # clockwise: lower-right terminal through the bottom, left and top to the bar
    p0, p1 = pt(cx, cy, ro, a_end), pt(cx, cy, ro, 0)
    q1, q0 = pt(cx, cy, ri, 0), pt(cx, cy, ri, a_end)
    band = (f"M{f(p0[0])} {f(p0[1])}A{f(ro)} {f(ro)} 0 1 1 {f(p1[0])} {f(p1[1])}"
            f"L{f(q1[0])} {f(q1[1])}A{f(ri)} {f(ri)} 0 1 0 {f(q0[0])} {f(q0[1])}Z")
    bar = rect(cx - ri - 0.5, cy - WH / 2, cx + ro, cy + WH / 2)
    return band + bar, 2 * r


def g_r():
    width = 40.0
    ro = 29.0
    cx = W + (ro - W) - 0.0
    cy = XTOP + ro
    stem = rect(0, XTOP, W, C)
    shoulder = arc_band(ro, cy, ro, ro - W, 180, 292)
    return stem + shoulder, width


GLYPHS = {"B": g_B, "a": g_a, "t": g_t, "c": g_c, "h": g_h, "M": g_M, "o": g_o,
          "v": g_v, "e": g_e, "r": g_r}

# (left sidebearing, right sidebearing) per glyph
SIDE = {
    "B": (0, 6), "a": (6, 7), "t": (3, 2), "c": (6, 3), "h": (7, 0),
    "M": (0, 9), "o": (6, 6), "v": (2, 2), "e": (6, 5), "r": (7, 0),
}
KERN = {("t", "c"): 1, ("v", "e"): -2, ("o", "v"): -2, ("a", "t"): -1}
WORD_SPACE = 34.0


def wordmark(text="Batch Mover"):
    """Returns (path data, width) with the baseline at y = 100 and cap line at y = 0."""
    parts = []
    x = 0.0
    prev = None
    for ch in text:
        if ch == " ":
            x += WORD_SPACE
            prev = None
            continue
        path, adv = GLYPHS[ch]()
        lsb, rsb = SIDE[ch]
        if prev is not None:
            x += KERN.get((prev, ch), 0)
            x += lsb
        parts.append(f'<path transform="translate({f(x)} 0)" d="{path}"/>')
        x += adv + rsb
        prev = ch
    width = x - SIDE[text[-1]][1]
    return parts, width


def flatten(parts):
    """Merge translated parts into one path data string (bake the translations)."""
    import re
    out = []
    for p in parts:
        m = re.match(r'<path transform="translate\(([-\d.]+) 0\)" d="([^"]+)"/>', p)
        dx = float(m.group(1))
        out.append(translate_path(m.group(2), dx, 0))
    return "".join(out)


def translate_path(d, dx, dy, s=1.0):
    """Scale by s then translate a path that uses only M L H V A Z with absolute coords."""
    import re
    toks = re.findall(r"[MLHVAZ]|-?\d*\.?\d+(?:e-?\d+)?", d)
    out = []
    i = 0
    cmd = None
    while i < len(toks):
        t = toks[i]
        if t in "MLHVAZ":
            cmd = t
            out.append(t)
            i += 1
            if t == "Z":
                continue
        if cmd in "ML":
            x, y = float(toks[i]), float(toks[i + 1])
            out.append(f"{f(x * s + dx)} {f(y * s + dy)}")
            i += 2
        elif cmd == "H":
            out.append(f(float(toks[i]) * s + dx))
            i += 1
        elif cmd == "V":
            out.append(f(float(toks[i]) * s + dy))
            i += 1
        elif cmd == "A":
            rx, ry, rot, la, sw, x, y = toks[i:i + 7]
            out.append(f"{f(float(rx) * s)} {f(float(ry) * s)} {rot} {la} {sw} "
                       f"{f(float(x) * s + dx)} {f(float(y) * s + dy)}")
            i += 7
        if i < len(toks) and toks[i] not in "MLHVAZ" and cmd in "ML":
            out.append("L")
    return "".join(out)


if __name__ == "__main__":
    import sys
    parts, width = wordmark()
    d = flatten(parts)
    svg = (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="-10 -20 {f(width + 20)} 140" '
           f'width="780"><rect x="-10" y="-20" width="100%" '
           f'height="100%" fill="#fff"/><line x1="-10" x2="{f(width + 10)}" y1="{f(XTOP)}" '
           f'y2="{f(XTOP)}" stroke="#9cf" stroke-width="0.5"/><line x1="-10" '
           f'x2="{f(width + 10)}" y1="100" y2="100" stroke="#9cf" stroke-width="0.5"/>'
           f'<path fill="#2e3135" d="{d}"/></svg>')
    open(sys.argv[1], "w").write(svg)
    print("width", width)
