"""Exercise the release workflow's helper: tag check, SHA256SUMS.txt and release notes."""
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[2] / "scripts/release-assets.ps1"

CHANGELOG = """# Changelog

## Unreleased

- Not released yet.

## [0.3.0](https://example.invalid/releases/tag/v0.3.0) — 2026-12-10

- Newest change.
- Second line with ### inside.

### Fixed

- A fix.

## [0.2.0](https://example.invalid/releases/tag/v0.2.0) — 2026-12-05

- Middle change — with a dash.


## [0.1.0](https://example.invalid/releases/tag/v0.1.0) — 2026-12-01

- First release.
"""


def powershell():
    # The workflow runs PowerShell 7; fall back to Windows PowerShell where pwsh is missing.
    return shutil.which("pwsh") or str(Path(os.environ["SYSTEMROOT"]) / "System32/WindowsPowerShell/v1.0/powershell.exe")


@unittest.skipUnless(os.name == "nt", "Windows PowerShell release helper")
class ReleaseAssetsTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        (self.root / "CHANGELOG.md").write_text(CHANGELOG, encoding="utf-8")
        self.out = self.root / "target" / "installer"

    def run_script(self, tag, action):
        return subprocess.run([powershell(), "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(SCRIPT),
                               "-Tag", tag, "-Action", action, "-Root", str(self.root)],
                              capture_output=True, text=True, timeout=120)

    def write_manifest(self, version):
        (self.root / "Cargo.toml").write_text(
            f'[package]\nname = "batch-mover"\nversion = "{version}"\nedition = "2021"\n\n[workspace]\n',
            encoding="utf-8")
        (self.root / "src").mkdir(exist_ok=True)
        (self.root / "src" / "main.rs").write_text("fn main() {}\n", encoding="utf-8")

    def notes(self, tag):
        result = self.run_script(tag, "notes")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        return (self.out / "notes.md").read_bytes().decode("utf-8")

    @unittest.skipUnless(shutil.which("cargo"), "needs cargo for cargo metadata")
    def test_check_accepts_matching_tag_and_rejects_a_mismatch(self):
        self.write_manifest("0.3.0")
        ok = self.run_script("v0.3.0", "check")
        self.assertEqual(ok.returncode, 0, ok.stdout + ok.stderr)
        mismatch = self.run_script("v0.3.1", "check")
        self.assertNotEqual(mismatch.returncode, 0)
        self.assertIn("does not match Cargo.toml version 0.3.0", mismatch.stdout)

    def test_rejects_a_tag_without_v_prefix(self):
        result = self.run_script("0.3.0", "notes")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("is not a release tag", result.stdout)

    def test_notes_of_the_newest_section_stop_at_the_next_version(self):
        self.assertEqual(self.notes("v0.3.0"),
                         "- Newest change.\n- Second line with ### inside.\n\n### Fixed\n\n- A fix.\n")

    def test_notes_of_a_middle_section_drop_surrounding_blank_lines(self):
        self.assertEqual(self.notes("v0.2.0"), "- Middle change — with a dash.\n")

    def test_notes_of_the_last_section_run_to_the_end(self):
        self.assertEqual(self.notes("v0.1.0"), "- First release.\n")

    def test_notes_fail_without_a_section_for_the_version(self):
        result = self.run_script("v0.2.1", "notes")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("CHANGELOG.md has no section for 0.2.1", result.stdout)
        self.assertFalse((self.out / "notes.md").exists())

    def test_sums_list_installer_and_zip_in_sha256sum_format(self):
        self.out.mkdir(parents=True)
        files = {"BatchMover-Setup-0.3.0.exe": b"installer", "BatchMover-0.3.0-portable.zip": b"zip"}
        for name, data in files.items():
            (self.out / name).write_bytes(data)
        result = self.run_script("v0.3.0", "sums")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        expected = "".join(f"{hashlib.sha256(data).hexdigest()}  {name}\n" for name, data in files.items())
        self.assertEqual((self.out / "SHA256SUMS.txt").read_bytes(), expected.encode("ascii"))

    def test_sums_fail_when_an_output_is_missing(self):
        self.out.mkdir(parents=True)
        (self.out / "BatchMover-Setup-0.3.0.exe").write_bytes(b"installer")
        result = self.run_script("v0.3.0", "sums")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("BatchMover-0.3.0-portable.zip", result.stdout)


if __name__ == "__main__":
    unittest.main()
