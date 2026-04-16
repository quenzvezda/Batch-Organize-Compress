"""
Tests for collect_files: natural-sort ordering guarantee.
"""
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "src"))

from file_utils import collect_files


class TestCollectFilesOrder(unittest.TestCase):

    def _make_files(self, tmp, names):
        """Create empty files in tmp dir and return their paths."""
        paths = []
        for name in names:
            p = os.path.join(tmp, name)
            open(p, "w").close()
            paths.append(p)
        return paths

    def test_single_dir_natural_sort(self):
        """Files in a single dir come back in natural sort order."""
        with tempfile.TemporaryDirectory() as tmp:
            # Create out-of-order
            for name in ["img10.jpg", "img2.jpg", "img1.jpg", "img20.jpg"]:
                open(os.path.join(tmp, name), "w").close()

            result = collect_files(tmp, (".jpg",))
            basenames = [os.path.basename(p) for p in result]
            self.assertEqual(basenames, ["img1.jpg", "img2.jpg", "img10.jpg", "img20.jpg"])

    def test_subdirectory_natural_sort(self):
        """Subdirectory names are also walked in natural sort order."""
        with tempfile.TemporaryDirectory() as tmp:
            for sub in ["album10", "album2", "album1"]:
                os.makedirs(os.path.join(tmp, sub))
                open(os.path.join(tmp, sub, "a.jpg"), "w").close()

            result = collect_files(tmp, (".jpg",))
            # Expect album1/a.jpg, album2/a.jpg, album10/a.jpg
            parent_names = [p.split(os.sep)[-2] for p in result]
            self.assertEqual(parent_names, ["album1", "album2", "album10"])

    def test_files_across_subdirs_natural_sort(self):
        """Files within same sub-dir are sorted naturally."""
        with tempfile.TemporaryDirectory() as tmp:
            sub = os.path.join(tmp, "album")
            os.makedirs(sub)
            for name in ["photo3.jpg", "photo1.jpg", "photo12.jpg", "photo2.jpg"]:
                open(os.path.join(sub, name), "w").close()

            result = collect_files(tmp, (".jpg",))
            basenames = [os.path.basename(p) for p in result]
            self.assertEqual(basenames, ["photo1.jpg", "photo2.jpg", "photo3.jpg", "photo12.jpg"])

    def test_extension_filter_still_works(self):
        """Natural sort doesn't break extension filtering."""
        with tempfile.TemporaryDirectory() as tmp:
            for name in ["b.mp4", "a.jpg", "c.jpg"]:
                open(os.path.join(tmp, name), "w").close()

            result = collect_files(tmp, (".jpg",))
            basenames = [os.path.basename(p) for p in result]
            self.assertIn("a.jpg", basenames)
            self.assertIn("c.jpg", basenames)
            self.assertNotIn("b.mp4", basenames)
            self.assertEqual(basenames, ["a.jpg", "c.jpg"])

    def test_empty_folder_returns_empty(self):
        with tempfile.TemporaryDirectory() as tmp:
            result = collect_files(tmp, (".jpg",))
            self.assertEqual(result, [])


if __name__ == "__main__":
    unittest.main()
