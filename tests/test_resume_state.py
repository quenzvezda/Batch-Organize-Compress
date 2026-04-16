import os
import shutil
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(__file__), '..', 'src'))

from unittest import mock

from main import (
    _apply_pause_snapshot,
    _get_resume_item_counts,
    _get_resume_staged_lists,
    _get_resume_staged_counts,
    _get_resume_archive_count,
)


class TestResumeStateCounts(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp()
        self.extract_staging = os.path.join(self.tmp, 'temp_extract')
        os.makedirs(os.path.join(self.extract_staging, 'archive'))
        with open(os.path.join(self.extract_staging, 'archive', 'a.jpg'), 'w', encoding='utf-8') as f:
            f.write('x')
        with open(os.path.join(self.extract_staging, 'archive', 'b.mp4'), 'w', encoding='utf-8') as f:
            f.write('x')

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def test_counts_are_derived_from_staged_extract_when_lists_are_empty(self):
        state = {"extract_staging": self.extract_staging}

        images, videos = _get_resume_item_counts(state)

        self.assertEqual(images, 1)
        self.assertEqual(videos, 1)

    def test_counts_include_saved_remaining_and_staged_items(self):
        state = {
            "extract_staging": self.extract_staging,
            "remaining_images": ["orig1.jpg"],
            "remaining_videos": ["orig1.mp4"],
        }

        images, videos = _get_resume_item_counts(state)

        self.assertEqual(images, 2)
        self.assertEqual(videos, 2)

    def test_saved_staged_lists_override_rescan_when_present(self):
        state = {
            "extract_staging": self.extract_staging,
            "remaining_staged_images": ["cached.jpg"],
            "remaining_staged_videos": ["cached.mp4"],
        }

        images, videos = _get_resume_staged_lists(state)

        self.assertEqual(images, ["cached.jpg"])
        self.assertEqual(videos, ["cached.mp4"])

    def test_staged_counts_are_derived_from_extract_staging_when_session_counts_are_zero(self):
        state = {
            "extract_staging": self.extract_staging,
            "staged_image_count": 0,
            "staged_video_count": 0,
            "remaining_staged_images": [],
            "remaining_staged_videos": [],
        }

        images, videos = _get_resume_staged_counts(state)

        self.assertEqual(images, 1)
        self.assertEqual(videos, 1)

    def test_archive_count_is_reported_for_paused_extract(self):
        state = {
            "extract_staging": self.extract_staging,
            "remaining_archives": ["B.zip", "C.zip"],
        }

        self.assertEqual(_get_resume_archive_count(state), 2)

    def test_extract_pause_snapshot_excludes_future_conversion_queues(self):
        session = {
            "remaining_archives": [],
            "remaining_images": ["orig.jpg"],
            "remaining_videos": ["orig.mp4"],
            "remaining_staged_images": ["staged.jpg"],
            "remaining_staged_videos": ["staged.mp4"],
            "img_success": 0,
            "img_failed": 0,
            "vid_success": 0,
            "vid_failed": 0,
        }

        with mock.patch("main.save_session") as mock_save:
            _apply_pause_snapshot(
                session,
                os.path.join(self.tmp, "session.json"),
                phase="extract",
                archive_tracker=["B.zip", "C.zip"],
                img_tracker=["orig.jpg"],
                vid_tracker=["orig.mp4"],
                staged_img_tracker=["staged.jpg"],
                staged_vid_tracker=["staged.mp4"],
                img_success=0,
                img_failed=0,
                vid_success=0,
                vid_failed=0,
            )

        saved_session = mock_save.call_args.args[0]
        self.assertEqual(saved_session["remaining_archives"], ["B.zip", "C.zip"])
        self.assertEqual(saved_session["remaining_images"], [])
        self.assertEqual(saved_session["remaining_videos"], [])
        self.assertEqual(saved_session["remaining_staged_images"], [])
        self.assertEqual(saved_session["remaining_staged_videos"], [])


if __name__ == "__main__":
    unittest.main()
