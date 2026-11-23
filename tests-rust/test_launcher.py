"""Exercise the double-click launcher with an Explorer-like stale PATH."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest


@unittest.skipUnless(os.name == "nt", "Windows batch launcher")
class LauncherTests(unittest.TestCase):
    def test_finds_cargo_without_cargo_in_inherited_path(self):
        root = Path(__file__).resolve().parents[1]
        environment = os.environ.copy()
        environment["PATH"] = str(Path(environment["SYSTEMROOT"]) / "System32")
        with tempfile.TemporaryDirectory() as folder:
            result = subprocess.run(
                f'"{environment["COMSPEC"]}" /d /s /c ""{root / "start-rust.bat"}" --check"',
                cwd=folder, env=environment, input="\n", text=True,
                capture_output=True, timeout=30,
            )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertRegex(result.stdout, r"cargo \d+\.\d+", result.stdout + result.stderr)
        self.assertNotIn("not recognized", result.stdout + result.stderr)


if __name__ == "__main__":
    unittest.main()
