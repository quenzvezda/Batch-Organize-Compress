"""Inline every image of the preview template as a data URI: one self-contained file."""
import base64, os, re
ROOT = os.path.normpath(os.path.join(os.path.dirname(__file__), ".."))
html = open(os.path.join(ROOT, "src", "preview.template.html"), encoding="utf-8").read()
cache = {}
def uri(m):
    path = m.group(1)
    if path not in cache:
        data = open(os.path.join(ROOT, path), "rb").read()
        mime = "image/svg+xml" if path.endswith(".svg") else "image/png"
        cache[path] = f"data:{mime};base64,{base64.b64encode(data).decode()}"
    return f'src="{cache[path]}"'
out = re.sub(r'src="([^"]+\.(?:svg|png))"', uri, html)
open(os.path.join(ROOT, "preview.html"), "w", encoding="utf-8").write(out)
print(len(cache), "assets inlined,", len(out), "bytes")
