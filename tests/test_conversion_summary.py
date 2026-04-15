import os
import sys
import tempfile
import unittest


sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "src"))

from file_utils import build_conversion_summary, format_size, get_total_size


class ConversionSummaryTests(unittest.TestCase):
    def test_get_total_size_sums_all_matching_files(self):
        with tempfile.TemporaryDirectory() as temp_dir:
            first_path = os.path.join(temp_dir, "image.jpg")
            second_dir = os.path.join(temp_dir, "nested")
            second_path = os.path.join(second_dir, "clip.mp4")
            os.makedirs(second_dir, exist_ok=True)

            with open(first_path, "wb") as file:
                file.write(b"a" * 1024)

            with open(second_path, "wb") as file:
                file.write(b"b" * 2048)

            self.assertEqual(get_total_size([first_path, second_path]), 3072)

    def test_build_conversion_summary_includes_sizes_counts_and_success_state(self):
        summary_text, summary_color = build_conversion_summary(
            input_size=1024 ** 3,
            output_size=220 * 1024 ** 2,
            image_count=12,
            video_count=3,
            failed_count=0,
        )

        self.assertEqual(summary_color, "#10B981")
        self.assertIn("Successfully converted this batch", summary_text)
        self.assertIn(format_size(1024 ** 3), summary_text)
        self.assertIn(format_size(220 * 1024 ** 2), summary_text)
        self.assertIn("12 images", summary_text)
        self.assertIn("3 videos", summary_text)


if __name__ == "__main__":
    unittest.main()
