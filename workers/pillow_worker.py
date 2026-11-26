"""One request, one conversion. Scheduling and output publication belong to Rust."""
import json
import sys
from PIL import Image


def main():
    try:
        # Rust writes UTF-8; text-mode stdin would decode it with the ANSI code page.
        request = json.load(sys.stdin.buffer)
        if request["version"] != 1:
            raise ValueError("Unsupported worker protocol")
        with Image.open(request["input"]) as source:
            exif = source.info.get("exif")
            image = source.convert("RGB")
            try:
                image.thumbnail(tuple(request["resolution"]))
                args = {"format": "JPEG", "quality": request["quality"], "optimize": True}
                if exif:
                    args["exif"] = exif
                image.save(request["output"], **args)
            finally:
                image.close()
        print(json.dumps({"version": 1, "job_id": request["job_id"], "ok": True}), flush=True)
        return 0
    except Exception as error:
        print(json.dumps({"version": 1, "ok": False, "error": str(error)}), flush=True)
        return 1


if __name__ == "__main__":
    sys.exit(main())
