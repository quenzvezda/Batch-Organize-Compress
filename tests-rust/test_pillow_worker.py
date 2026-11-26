import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from PIL import Image

WORKER = Path(__file__).resolve().parents[1] / "workers" / "pillow_worker.py"


class PillowWorkerTests(unittest.TestCase):
    def request(self, request):
        return subprocess.run([sys.executable, str(WORKER)], input=json.dumps(request), text=True, capture_output=True, timeout=10)

    def test_converts_one_job_and_releases_input(self):
        with tempfile.TemporaryDirectory() as folder:
            source = Path(folder) / "source.png"
            output = Path(folder) / "partial.jpg"
            with Image.new("RGBA", (80, 40), "red") as image:
                image.save(source)
            result = self.request(dict(version=1, job_id="test", input=str(source), output=str(output), quality=85, resolution=[20, 20]))
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(json.loads(result.stdout)["job_id"], "test")
            with Image.open(output) as image:
                self.assertEqual(image.size, (20, 10))
                self.assertEqual(image.mode, "RGB")
            source.unlink()

    def test_reads_raw_utf8_paths_like_the_rust_engine_sends(self):
        with tempfile.TemporaryDirectory() as folder:
            parent = Path(folder) / "魔女"
            parent.mkdir()
            source = parent / "魔女 1.png"
            output = parent / "魔女 1.jpg"
            with Image.new("RGB", (8, 8), "blue") as image:
                image.save(source)
            # serde_json does not escape non-ASCII, so neither may the test.
            payload = json.dumps(dict(version=1, job_id="cjk", input=str(source), output=str(output), quality=85, resolution=[4, 4]), ensure_ascii=False)
            result = subprocess.run([sys.executable, str(WORKER)], input=payload.encode("utf-8"), capture_output=True, timeout=10)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertTrue(output.is_file())

    def test_invalid_protocol_fails_without_writing_output(self):
        with tempfile.TemporaryDirectory() as folder:
            output = Path(folder) / "unused.jpg"
            result = self.request(dict(version=2, output=str(output)))
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse(json.loads(result.stdout)["ok"])
            self.assertFalse(output.exists())


if __name__ == "__main__":
    unittest.main()
