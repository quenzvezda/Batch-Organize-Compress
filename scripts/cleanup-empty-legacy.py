"""Remove only empty, explicitly named legacy runtime directories in this checkout."""
import argparse
import json
from pathlib import Path

parser = argparse.ArgumentParser()
parser.add_argument("--apply", action="store_true")
args = parser.parse_args()
root = Path(__file__).resolve().parents[1]
for name in ("temp", "temp_extract", "bin", "input", "output", "logs", "sessions"):
    path = root / name
    if not path.exists():
        continue
    status = "kept_nonempty"
    if path.is_symlink() or path.is_junction():
        status = "kept_link"
    elif path.is_dir() and not any(path.iterdir()):
        status = "empty"
        if args.apply:
            try:
                path.rmdir()  # Non-recursive: fails safely if a file appears meanwhile.
                status = "removed_empty"
            except OSError as error:
                status = f"kept: {error}"
    print(json.dumps({"path": str(path), "status": status}))
