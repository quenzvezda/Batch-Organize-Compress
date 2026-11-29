"""Rasterize marks from geom.py: SDF anti-aliasing with supersampling, straight RGBA."""
import geom


def hex2rgb(h):
    h = h.lstrip("#")
    return tuple(int(h[i:i + 2], 16) for i in (0, 2, 4))


def units(mark):
    out = []
    for s in mark.shapes:
        if out and s.group and out[-1][0].group == s.group:
            out[-1].append(s)
        else:
            out.append([s])
    return out


def render(mark, size, colours, bg=None, ss=None, plate=None, scale_to=None, grid=None, plate_rr=None):
    """colours: {"n": "#hex", "a": "#hex"}. bg: "#hex" or None (transparent).
    plate: optional (hex, inset_units, radius_units) tile drawn under the mark (the mark is
    then scaled into the tile by `scale_to` = live size in grid units, centred).
    Returns bytearray RGBA (straight alpha)."""
    if ss is None:
        ss = 4 if size <= 64 else 2
    k = (grid or geom.GRID) / size  # grid units per pixel
    us = units(mark)
    cols = {r: hex2rgb(c) for r, c in colours.items()}
    out = bytearray(size * size * 4)
    if plate:
        pcol, pinset, prad = plate
        prr = plate_rr or geom.RR(24, 24, 48 - 2 * pinset, 48 - 2 * pinset, r=prad)
        pc = hex2rgb(pcol)
    # mark transform when on a plate: grid coords -> plate coords
    if scale_to:
        f = scale_to / 40.0
    sub = [((i + 0.5) / ss) for i in range(ss)]
    for py in range(size):
        for px in range(size):
            acc = [0.0, 0.0, 0.0, 0.0]  # premultiplied
            for sy in sub:
                for sx in sub:
                    x, y = (px + sx) * k, (py + sy) * k
                    r = g = b = a = 0.0
                    if bg:
                        br = hex2rgb(bg)
                        r, g, b, a = br[0], br[1], br[2], 1.0
                    if plate:
                        d = prr.sdf(x, y)
                        cov = min(max(0.5 - d / k, 0.0), 1.0)
                        r = pc[0] * cov + r * (1 - cov)
                        g = pc[1] * cov + g * (1 - cov)
                        b = pc[2] * cov + b * (1 - cov)
                        a = cov + a * (1 - cov)
                    mx, my = x, y
                    if scale_to:
                        mx, my = 24 + (x - 24) / f, 24 + (y - 24) / f
                    kk = k / f if scale_to else k
                    # mark layers over (plate or nothing); knock-outs erase the mark only
                    mr = mg = mb = ma = 0.0
                    for unit in us:
                        kn = 0.0
                        for s in unit:
                            if s.knock:
                                d = s.sdf(mx, my, grow=s.knock)
                                kn = max(kn, min(max(0.5 - d / kk, 0.0), 1.0))
                        if kn:
                            mr, mg, mb, ma = mr * (1 - kn), mg * (1 - kn), mb * (1 - kn), ma * (1 - kn)
                        cov = 0.0
                        for s in unit:
                            d = s.sdf(mx, my)
                            cov = max(cov, min(max(0.5 - d / kk, 0.0), 1.0))
                        if cov:
                            c = cols[unit[0].role]
                            mr = c[0] * cov + mr * (1 - cov)
                            mg = c[1] * cov + mg * (1 - cov)
                            mb = c[2] * cov + mb * (1 - cov)
                            ma = cov + ma * (1 - cov)
                    # composite mark (premultiplied) over background (premultiplied)
                    r = mr + r * (1 - ma)
                    g = mg + g * (1 - ma)
                    b = mb + b * (1 - ma)
                    a = ma + a * (1 - ma)
                    acc[0] += r
                    acc[1] += g
                    acc[2] += b
                    acc[3] += a
            n = ss * ss
            A = acc[3] / n
            o = (py * size + px) * 4
            if A > 0:
                out[o] = min(255, round(acc[0] / n / A))
                out[o + 1] = min(255, round(acc[1] / n / A))
                out[o + 2] = min(255, round(acc[2] / n / A))
            out[o + 3] = min(255, round(A * 255))
    return out
