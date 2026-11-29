"""One geometry source for every output: CapyKoma strokes, SVG, PNG and ICO.

Units are grid units on a 48 x 48 grid (y down). Every shape is a rounded rectangle,
optionally rotated about its centre. A shape with `knock > 0` erases a ring of that
width (plus its own area) from everything drawn before it, then draws itself.
"""
import math
from dataclasses import dataclass, field

GRID = 48
PAD = 4


@dataclass
class RR:
    cx: float
    cy: float
    w: float
    h: float
    r: float = 4.0
    rot: float = 0.0  # degrees, clockwise on screen (SVG rotate)
    role: str = "n"  # "n" neutral, "a" accent
    knock: float = 0.0
    group: str | None = None  # shapes in one group knock out as a union

    @staticmethod
    def box(x0, y0, x1, y1, **kw):
        return RR((x0 + x1) / 2, (y0 + y1) / 2, x1 - x0, y1 - y0, **kw)

    def local(self, x, y):
        t = math.radians(self.rot)
        dx, dy = x - self.cx, y - self.cy
        c, s = math.cos(t), math.sin(t)
        return dx * c + dy * s, -dx * s + dy * c

    def sdf(self, x, y, grow=0.0):
        lx, ly = self.local(x, y)
        r = self.r + grow
        qx = abs(lx) - (self.w / 2 + grow) + r
        qy = abs(ly) - (self.h / 2 + grow) + r
        ox, oy = max(qx, 0.0), max(qy, 0.0)
        return math.hypot(ox, oy) + min(max(qx, qy), 0.0) - r

    def corners(self, grow=0.0):
        hw, hh = self.w / 2 + grow, self.h / 2 + grow
        t = math.radians(self.rot)
        c, s = math.cos(t), math.sin(t)
        out = []
        for lx, ly in ((-hw, -hh), (hw, -hh), (hw, hh), (-hw, hh)):
            out.append((self.cx + lx * c - ly * s, self.cy + lx * s + ly * c))
        return out

    def bbox(self):
        # Exact for rounded corners: inset rectangle corners +- r.
        inset = self.corners(grow=-self.r)
        xs = [p[0] for p in inset]
        ys = [p[1] for p in inset]
        return min(xs) - self.r, min(ys) - self.r, max(xs) + self.r, max(ys) + self.r


@dataclass
class Mark:
    key: str
    title: str
    direction: str
    shapes: list = field(default_factory=list)
    note: str = ""


def check(mark, step=0.25):
    """Padding, minimum gap between separate shapes, minimum thickness."""
    issues = []
    for s in mark.shapes:
        x0, y0, x1, y1 = s.bbox()
        if x0 < PAD - 1e-6 or y0 < PAD - 1e-6 or x1 > GRID - PAD + 1e-6 or y1 > GRID - PAD + 1e-6:
            issues.append(f"padding: shape at ({s.cx},{s.cy}) bbox ({x0:.1f},{y0:.1f},{x1:.1f},{y1:.1f})")
        if min(s.w, s.h) < 4:
            issues.append(f"thin: shape at ({s.cx},{s.cy}) {s.w}x{s.h}")
    # gaps between shapes that do not overlap and are not in one group
    n = len(mark.shapes)
    for i in range(n):
        for j in range(i + 1, n):
            a, b = mark.shapes[i], mark.shapes[j]
            if a.group and a.group == b.group:
                continue
            if b.knock >= 4:
                continue  # the later shape cuts its own 4u gap
            best = 1e9
            y = 0.0
            while y <= GRID:
                x = 0.0
                while x <= GRID:
                    da, db = a.sdf(x, y), b.sdf(x, y)
                    if da > -0.01 and db > -0.01:
                        best = min(best, da + db)
                    elif da < 0 and db < 0:
                        best = -1
                    x += step
                y += step
            if best >= 0 and best < 4 - 0.15:
                issues.append(f"gap {best:.2f}u between shapes {i} and {j}")
    return issues


# ---------------------------------------------------------------------------------------
# Round 1 sketches: three or more per direction.

TILT = -math.degrees(math.atan(1 / 4))  # 1:4 grid slope, leaning left (-14.04 deg)


def round1():
    m = []
    # A. Align
    m.append(Mark("A1", "Pair, one crooked", "A", [
        RR(29, 19, 22, 30),
        RR(19, 27, 22, 30, rot=TILT, role="a", knock=4),
    ], "One squared card behind, the crooked one in front."))
    m.append(Mark("A2", "Stack of three", "A", [
        RR.box(16, 4, 40, 30),
        RR.box(16, 12, 40, 38, knock=4),
        RR(17, 29, 20, 26, rot=TILT, role="a", knock=4),
    ], "Two squared cards in register (top edge peeks), crooked card in front."))
    m.append(Mark("A3", "Row, first one leaning", "A", [
        RR(12, 26, 8, 26, rot=TILT, role="a"),
        RR.box(23, 13, 31, 39),
        RR.box(35, 13, 43, 39),
    ], "Three cards on one baseline; the first still leans."))
    m.append(Mark("A4", "Slabs (hamburger check)", "A", [
        RR.box(6, 36, 42, 44),
        RR.box(6, 24, 42, 32),
        RR(24, 13, 34, 8, rot=-7, role="a"),
    ], "Three wide cards seen edge-on; the top one is off."))
    # B. Folder flow
    m.append(Mark("B1", "Folder, card going in", "B", [
        RR(31, 17, 18, 24, rot=12, role="a"),
        RR.box(4, 20, 44, 42, group="f", knock=4),
        RR.box(4, 14, 22, 26, group="f", knock=4),
    ], "A crooked card behind a folder, about to be filed."))
    m.append(Mark("B2", "Folder, tab is the crooked card", "B", [
        RR.box(4, 18, 44, 42),
        RR(13, 10, 18, 8, rot=TILT, role="a", knock=4),
    ], "The folder's tab is a separate card that is not squared yet."))
    m.append(Mark("B3", "Steps into a folder", "B", [
        RR(12, 12, 12, 12, rot=TILT, role="a"),
        RR.box(24, 12, 36, 24),
        RR.box(4, 28, 44, 42, knock=4),
    ], "Cards step left to right, from crooked to squared, into a folder."))
    # C. Unpack
    m.append(Mark("C1", "Open box, card rising", "C", [
        RR.box(24, 4, 38, 22, role="a"),
        RR.box(6, 26, 42, 42),
        RR(12, 15, 14, 8, rot=-24),
    ], "An opened box (lid flap open), one card rising out squared."))
    m.append(Mark("C2", "Box, ordered cards out", "C", [
        RR.box(10, 8, 22, 30),
        RR.box(26, 4, 38, 30, role="a"),
        RR.box(6, 26, 42, 42, knock=4),
    ], "Two cards come out of a box in order."))
    m.append(Mark("C3", "Messy in the box, squared out", "C", [
        RR(15, 20, 12, 20, rot=TILT, role="a"),
        RR.box(4, 26, 26, 42, knock=4),
        RR.box(30, 14, 44, 42),
    ], "Crooked card still in the box, squared card standing outside."))
    return m


def round2():
    m = []
    m.append(Mark("P", "Pair (A1 refined)", "A", [
        RR.box(20, 4, 42, 32),
        RR(20, 28, 22, 28, rot=TILT, role="a", knock=4),
    ], "Squared card behind, crooked card in front; equal card size."))
    m.append(Mark("S", "Stray underneath", "A", [
        RR(19, 20, 22, 28, rot=TILT, role="a"),
        RR.box(18, 14, 40, 44, knock=4),
    ], "A squared stack with one card still sticking out crookedly from under it."))
    m.append(Mark("T", "Pair + step (three)", "A", [
        RR.box(24, 4, 42, 26),
        RR.box(18, 10, 36, 32, knock=4),
        RR(17, 31, 18, 22, rot=TILT, role="a", knock=4),
    ], "Two squared cards stepping neatly, the front card still crooked."))
    m.append(Mark("F", "Folder + crooked card", "A+B", [
        RR.box(14, 10, 44, 38, group="f"),
        RR.box(14, 6, 28, 16, group="f"),
        RR(17, 30, 20, 24, rot=TILT, role="a", knock=4),
    ], "Hybrid: a squared folder behind, the crooked card in front."))
    return m


def round3():
    m = []
    m.append(Mark("PL", "Pair, leaning away", "A", [
        RR.box(20, 4, 42, 32),
        RR(20, 28, 22, 28, rot=TILT, role="a", knock=4),
    ], "Round 2 P."))
    m.append(Mark("PR", "Pair, settling in", "A", [
        RR.box(20, 4, 42, 32),
        RR(19, 28.5, 22, 28, rot=-TILT, role="a", knock=4),
    ], "The crooked card tilts toward the squared one, as if settling onto it."))
    m.append(Mark("FR", "Folder + card settling in", "A+B", [
        RR.box(16, 9, 44, 36, group="f"),
        RR.box(16, 5, 29, 14, group="f"),
        RR(18, 30, 20, 25, rot=-TILT, role="a", knock=4),
    ], "Hybrid: folder behind, crooked card in front."))
    return m


def final():
    """The recommended mark: "Align", a squared card and the crooked one in front."""
    return Mark("ALIGN", "Align", "A", [
        RR.box(22, 4, 42, 30),
        RR(18, 29.5, 20, 26, rot=TILT, role="a", knock=4),
    ], "Squared card behind; the crooked (accent) card in front, cut free by a 4-unit gap.")


if __name__ == "__main__":
    print("final", check(final()), [tuple(round(v, 2) for v in s.bbox()) for s in final().shapes])
    for mk in round3():
        print(mk.key, mk.title, check(mk) or "ok", [tuple(round(v, 1) for v in s.bbox()) for s in mk.shapes])
    for mk in round2():
        print(mk.key, mk.title, check(mk) or "ok", [tuple(round(v, 1) for v in s.bbox()) for s in mk.shapes])
    for mk in round1():
        print(mk.key, mk.title, check(mk) or "ok")
