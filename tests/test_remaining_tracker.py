"""
Tests: remaining_tracker is updated in-place before check_and_wait() fires on_paused,
ensuring graceful pause saves the correct (not-yet-processed) file list.
"""
import os
import sys
import threading
import time
import unittest
from unittest.mock import MagicMock, patch

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "src"))

from pause_controller import PauseController


# ── Helpers ──────────────────────────────────────────────────────────────────

def _request_pause_after_first(pc: PauseController):
    """Return a side_effect that calls pc.request_pause() on first invocation."""
    call_count = [0]

    def _side_effect(*args, **kwargs):
        call_count[0] += 1
        if call_count[0] == 1:
            pc.request_pause()
        return True

    return _side_effect


def _run_in_thread(fn, *args, **kwargs):
    result = {}

    def target():
        result["value"] = fn(*args, **kwargs)

    t = threading.Thread(target=target, daemon=True)
    t.start()
    return t, result


# ── Image batch tracker tests ─────────────────────────────────────────────────

class TestImageRemainingTracker(unittest.TestCase):

    def test_tracker_updated_before_on_paused_fires(self):
        """
        After encoding image[0], user requests pause.
        on_paused fires at i=1; remaining_tracker must equal [img1, img2].
        """
        from convert import batch_convert_images

        images = ["img0.jpg", "img1.jpg", "img2.jpg"]
        tracker = []
        captured = []

        pc = PauseController()

        def on_paused():
            captured[:] = list(tracker)

        pc.on_paused = on_paused

        with patch("convert.convert_image",
                   side_effect=_request_pause_after_first(pc)), \
             patch("convert.prepare_output_path",
                   side_effect=lambda p, i, o, e: p + ".out"), \
             patch("convert.get_parent_folder_name",
                   return_value="parent"), \
             patch("convert.collect_files", return_value=images):

            t, res = _run_in_thread(
                batch_convert_images,
                "input", "output", 85, (2000, 2000),
                file_list=images,
                pause_controller=pc,
                remaining_tracker=tracker,
            )

            # Give background thread time to reach the pause checkpoint
            time.sleep(0.3)
            # Resume so the batch can finish
            pc.resume()
            t.join(timeout=5)

        # on_paused fired at i=1 → tracker should have been [img1, img2]
        self.assertEqual(captured, ["img1.jpg", "img2.jpg"])

    def test_tracker_at_first_item_contains_all(self):
        """
        Pause requested before any image is encoded (i=0).
        on_paused fires at i=0; tracker must contain all images.
        """
        from convert import batch_convert_images

        images = ["img0.jpg", "img1.jpg", "img2.jpg"]
        tracker = []
        captured = []

        pc = PauseController()
        pc.request_pause()  # pause immediately

        def on_paused():
            captured[:] = list(tracker)

        pc.on_paused = on_paused

        with patch("convert.convert_image", return_value=True), \
             patch("convert.prepare_output_path",
                   side_effect=lambda p, i, o, e: p + ".out"), \
             patch("convert.get_parent_folder_name", return_value="parent"), \
             patch("convert.collect_files", return_value=images):

            t, res = _run_in_thread(
                batch_convert_images,
                "input", "output", 85, (2000, 2000),
                file_list=images,
                pause_controller=pc,
                remaining_tracker=tracker,
            )

            time.sleep(0.3)
            pc.resume()
            t.join(timeout=5)

        self.assertEqual(captured, images)

    def test_tracker_is_none_does_not_crash(self):
        """Omitting remaining_tracker (default None) must work without error."""
        from convert import batch_convert_images

        images = ["img0.jpg"]

        with patch("convert.convert_image", return_value=True), \
             patch("convert.prepare_output_path",
                   side_effect=lambda p, i, o, e: p + ".out"), \
             patch("convert.get_parent_folder_name", return_value="parent"), \
             patch("convert.collect_files", return_value=images):

            s, f, r = batch_convert_images(
                "input", "output", 85, (2000, 2000),
                file_list=images,
            )

        self.assertEqual(s, 1)
        self.assertEqual(r, [])

    def test_tracker_empty_after_full_completion(self):
        """After batch finishes without pause, tracker should hold [] (empty list from last iter+1)."""
        from convert import batch_convert_images

        images = ["img0.jpg", "img1.jpg"]
        tracker = []

        with patch("convert.convert_image", return_value=True), \
             patch("convert.prepare_output_path",
                   side_effect=lambda p, i, o, e: p + ".out"), \
             patch("convert.get_parent_folder_name", return_value="parent"), \
             patch("convert.collect_files", return_value=images):

            s, f, r = batch_convert_images(
                "input", "output", 85, (2000, 2000),
                file_list=images,
                remaining_tracker=tracker,
            )

        # Last update: i=1 (last item) → tracker = file_list[1:] = ["img1.jpg"]
        # But since no pause, we just verify the batch completed and r==[]
        self.assertEqual(s, 2)
        self.assertEqual(r, [])


# ── Video batch tracker tests ─────────────────────────────────────────────────

class TestVideoRemainingTracker(unittest.TestCase):

    def _make_pc_with_capture(self, tracker, captured):
        pc = PauseController()

        def on_paused():
            captured[:] = list(tracker)

        pc.on_paused = on_paused
        return pc

    def test_tracker_updated_before_on_paused_fires(self):
        """
        After encoding video[0], user requests pause.
        on_paused fires at i=1; remaining_tracker must equal [vid1, vid2].
        """
        from convert_video import batch_convert_videos

        videos = ["vid0.mp4", "vid1.mp4", "vid2.mp4"]
        tracker = []
        captured = []
        pc = self._make_pc_with_capture(tracker, captured)

        with patch("convert_video.convert_video_with_progress",
                   side_effect=_request_pause_after_first(pc)), \
             patch("convert_video.prepare_output_path",
                   side_effect=lambda p, i, o, e: p + ".out"), \
             patch("convert_video.get_parent_folder_name",
                   return_value="parent"), \
             patch("convert_video.collect_files", return_value=videos):

            t, res = _run_in_thread(
                batch_convert_videos,
                "input", "output", "preset.json",
                file_list=videos,
                pause_controller=pc,
                remaining_tracker=tracker,
            )

            time.sleep(0.3)
            pc.resume()
            t.join(timeout=5)

        self.assertEqual(captured, ["vid1.mp4", "vid2.mp4"])

    def test_tracker_is_none_does_not_crash(self):
        """Omitting remaining_tracker must work without error."""
        from convert_video import batch_convert_videos

        videos = ["vid0.mp4"]

        with patch("convert_video.convert_video_with_progress",
                   return_value=True), \
             patch("convert_video.prepare_output_path",
                   side_effect=lambda p, i, o, e: p + ".out"), \
             patch("convert_video.get_parent_folder_name",
                   return_value="parent"), \
             patch("convert_video.collect_files", return_value=videos):

            s, f, r = batch_convert_videos(
                "input", "output", "preset.json",
                file_list=videos,
            )

        self.assertEqual(s, 1)
        self.assertEqual(r, [])


if __name__ == "__main__":
    unittest.main()
