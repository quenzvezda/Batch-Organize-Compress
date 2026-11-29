"""Tiny PNG encode/decode (RGBA8 / RGB8, non-interlaced) with the standard library."""
import struct
import zlib


def encode(w, h, rgba):
    """rgba: bytes/bytearray of length w*h*4."""
    raw = bytearray()
    stride = w * 4
    for y in range(h):
        raw.append(0)
        raw += rgba[y * stride:(y + 1) * stride]

    def chunk(t, d):
        c = struct.pack(">I", len(d)) + t + d
        return c + struct.pack(">I", zlib.crc32(t + d) & 0xFFFFFFFF)

    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(bytes(raw), 9)) + chunk(b"IEND", b""))


def decode(data):
    assert data[:8] == b"\x89PNG\r\n\x1a\n"
    pos = 8
    idat = b""
    w = h = ct = 0
    plte = None
    while pos < len(data):
        n, t = struct.unpack(">I4s", data[pos:pos + 8])
        d = data[pos + 8:pos + 8 + n]
        pos += 12 + n
        if t == b"IHDR":
            w, h, bd, ct, _, _, il = struct.unpack(">IIBBBBB", d)
            assert bd == 8 and il == 0, (bd, il)
        elif t == b"PLTE":
            plte = d
        elif t == b"IDAT":
            idat += d
    bpp = {6: 4, 2: 3, 0: 1, 4: 2, 3: 1}[ct]
    raw = zlib.decompress(idat)
    stride = w * bpp
    out = bytearray(h * stride)
    prev = bytearray(stride)
    p = 0
    for y in range(h):
        f = raw[p]
        line = bytearray(raw[p + 1:p + 1 + stride])
        p += 1 + stride
        for i in range(stride):
            a = line[i - bpp] if i >= bpp else 0
            b = prev[i]
            c = prev[i - bpp] if i >= bpp else 0
            if f == 1:
                line[i] = (line[i] + a) & 255
            elif f == 2:
                line[i] = (line[i] + b) & 255
            elif f == 3:
                line[i] = (line[i] + ((a + b) >> 1)) & 255
            elif f == 4:
                pa, pb, pc = abs(b - c), abs(a - c), abs(a + b - 2 * c)
                pr = a if pa <= pb and pa <= pc else (b if pb <= pc else c)
                line[i] = (line[i] + pr) & 255
        out[y * stride:(y + 1) * stride] = line
        prev = line
    rgba = bytearray(w * h * 4)
    for i in range(w * h):
        if ct == 6:
            rgba[i * 4:i * 4 + 4] = out[i * 4:i * 4 + 4]
        elif ct == 2:
            rgba[i * 4:i * 4 + 3] = out[i * 3:i * 3 + 3]
            rgba[i * 4 + 3] = 255
        elif ct == 0:
            v = out[i]
            rgba[i * 4:i * 4 + 4] = bytes((v, v, v, 255))
        elif ct == 4:
            v = out[i * 2]
            rgba[i * 4:i * 4 + 4] = bytes((v, v, v, out[i * 2 + 1]))
        elif ct == 3:
            k = out[i]
            rgba[i * 4:i * 4 + 3] = plte[k * 3:k * 3 + 3]
            rgba[i * 4 + 3] = 255
    return w, h, rgba


def upscale(w, h, rgba, k):
    out = bytearray(w * k * h * k * 4)
    W = w * k
    for y in range(h * k):
        sy = y // k
        for x in range(W):
            sx = x // k
            o = (y * W + x) * 4
            s = (sy * w + sx) * 4
            out[o:o + 4] = rgba[s:s + 4]
    return W, h * k, out


class Canvas:
    """RGBA canvas for contact sheets."""

    def __init__(self, w, h, bg=(255, 255, 255, 255)):
        self.w, self.h = w, h
        self.px = bytearray(bytes(bg) * (w * h))

    def fill(self, x0, y0, x1, y1, col):
        for y in range(max(0, y0), min(self.h, y1)):
            o = (y * self.w + max(0, x0)) * 4
            n = max(0, min(self.w, x1) - max(0, x0))
            self.px[o:o + n * 4] = bytes(col) * n

    def blit(self, x, y, w, h, rgba):
        """Alpha-composite rgba (straight alpha) at x, y."""
        for j in range(h):
            yy = y + j
            if not 0 <= yy < self.h:
                continue
            for i in range(w):
                xx = x + i
                if not 0 <= xx < self.w:
                    continue
                s = (j * w + i) * 4
                a = rgba[s + 3]
                if a == 0:
                    continue
                o = (yy * self.w + xx) * 4
                if a == 255:
                    self.px[o:o + 3] = rgba[s:s + 3]
                    self.px[o + 3] = 255
                    continue
                af = a / 255
                for c in range(3):
                    self.px[o + c] = round(rgba[s + c] * af + self.px[o + c] * (1 - af))
                self.px[o + 3] = 255

    def save(self, path):
        with open(path, "wb") as f:
            f.write(encode(self.w, self.h, self.px))
