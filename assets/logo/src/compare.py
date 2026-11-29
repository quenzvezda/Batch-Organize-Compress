"""Offline comparison sheet: options x sizes on light and dark taskbar colours, real pixels
upscaled (nearest) so each icon pixel is visible."""
import sys
import geom, raster, png

LIGHT_BAR, DARK_BAR = "#f3f3f3", "#202020"
CHAR, LIGHTN, AMBER, SLATE = "#2e3135", "#e6e8eb", "#cf7016", "#6b7078"


def sheet(rows, path, sizes=(16, 24, 32, 48), zoom=4):
    cellw = sum(s * zoom + 8 for s in sizes) + 8
    W = cellw * 2 + 16
    rowh = max(sizes) * zoom + 16
    cv = png.Canvas(W, rowh * len(rows) + 8, (255, 255, 255, 255))
    for ri, (mark, kw) in enumerate(rows):
        for bi, bar in enumerate((LIGHT_BAR, DARK_BAR)):
            x0 = 8 + bi * (cellw + 8)
            y0 = 8 + ri * rowh
            cv.fill(x0, y0, x0 + cellw - 8, y0 + rowh - 8, raster.hex2rgb(bar) + (255,))
            x = x0 + 8
            for s in sizes:
                kw2 = dict(kw)
                px = raster.render(mark, s, **kw2)
                W2, H2, big = png.upscale(s, s, px, zoom)
                cv.blit(x, y0 + (rowh - 8 - H2) // 2, W2, H2, big)
                x += s * zoom + 8
    cv.save(path)


if __name__ == "__main__":
    pl = [m for m in geom.round3() if m.key == "PL"][0]
    rows = [
        (pl, {"colours": {"n": CHAR, "a": AMBER}}),
        (pl, {"colours": {"n": LIGHTN, "a": AMBER}}),
        (pl, {"colours": {"n": SLATE, "a": AMBER}}),
        (pl, {"colours": {"n": LIGHTN, "a": AMBER}, "plate": (CHAR, 2, 10), "scale_to": 30}),
    ]
    sheet(rows, sys.argv[1])
