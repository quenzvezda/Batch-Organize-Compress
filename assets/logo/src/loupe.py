"""Nearest-neighbour upscale of small previews, to judge real pixels."""
import sys
import png
src, k, dst = sys.argv[1], int(sys.argv[2]), sys.argv[3]
w, h, px = png.decode(open(src, "rb").read())
W, H, big = png.upscale(w, h, px, k)
open(dst, "wb").write(png.encode(W, H, big))
print(w, h, "->", W, H)
