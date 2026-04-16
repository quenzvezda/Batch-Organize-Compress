import os
import sys
import json
import shutil
import tempfile
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "src"))

from session_state import save_session, load_session, clear_session, session_exists, verify_session


def _make_session(tmp_dir, **overrides):
    """Build a minimal valid session dict using real paths from tmp_dir."""
    input_folder = os.path.join(tmp_dir, "input")
    temp_folder = os.path.join(tmp_dir, "temp")
    os.makedirs(input_folder, exist_ok=True)
    os.makedirs(temp_folder, exist_ok=True)

    state = {
        "version": 1,
        "run_id": "2026-04-16_12-00-00",
        "paused_at": "2026-04-16T12:30:00",
        "input_folder": input_folder,
        "output_folder": os.path.join(tmp_dir, "output"),
        "temp_folder": temp_folder,
        "preset_file": os.path.join(tmp_dir, "preset.json"),
        "quality": 85,
        "resolution": [2000, 2000],
        "do_convert": True,
        "do_reorganize": True,
        "do_rename": True,
        "play_sound": True,
        "sound_repeat": 1,
        "do_shutdown": False,
        "shutdown_delay_minutes": 1,
        "remaining_images": [],
        "remaining_videos": [],
        "img_success": 0,
        "img_failed": 0,
        "vid_success": 0,
        "vid_failed": 0,
        "image_count": 0,
        "video_count": 0,
        "input_convert_size": 0,
    }
    state.update(overrides)
    return state


class TestSessionExists(unittest.TestCase):
    def setUp(self):
        self.tmp_dir = tempfile.mkdtemp()
        self.session_path = os.path.join(self.tmp_dir, "sessions", "session.json")

    def tearDown(self):
        shutil.rmtree(self.tmp_dir, ignore_errors=True)

    def test_returns_false_when_no_file(self):
        self.assertFalse(session_exists(self.session_path))

    def test_returns_true_after_save(self):
        state = _make_session(self.tmp_dir)
        save_session(state, self.session_path)
        self.assertTrue(session_exists(self.session_path))


class TestSaveAndLoad(unittest.TestCase):
    def setUp(self):
        self.tmp_dir = tempfile.mkdtemp()
        self.session_path = os.path.join(self.tmp_dir, "sessions", "session.json")

    def tearDown(self):
        shutil.rmtree(self.tmp_dir, ignore_errors=True)

    def test_roundtrip_preserves_all_fields(self):
        state = _make_session(self.tmp_dir, img_success=5, vid_failed=2)
        save_session(state, self.session_path)
        loaded = load_session(self.session_path)
        self.assertEqual(loaded["img_success"], 5)
        self.assertEqual(loaded["vid_failed"], 2)
        self.assertEqual(loaded["quality"], 85)
        self.assertEqual(loaded["resolution"], [2000, 2000])

    def test_roundtrip_preserves_remaining_lists(self):
        imgs = ["/a/b.jpg", "/a/c.jpg"]
        vids = ["/a/d.mp4"]
        state = _make_session(self.tmp_dir, remaining_images=imgs, remaining_videos=vids)
        save_session(state, self.session_path)
        loaded = load_session(self.session_path)
        self.assertEqual(loaded["remaining_images"], imgs)
        self.assertEqual(loaded["remaining_videos"], vids)

    def test_load_returns_none_for_missing_file(self):
        self.assertIsNone(load_session(self.session_path))

    def test_load_returns_none_for_corrupted_file(self):
        os.makedirs(os.path.dirname(self.session_path), exist_ok=True)
        with open(self.session_path, "w") as f:
            f.write("not valid json {{{{")
        self.assertIsNone(load_session(self.session_path))


class TestSaveAtomic(unittest.TestCase):
    def setUp(self):
        self.tmp_dir = tempfile.mkdtemp()
        self.session_path = os.path.join(self.tmp_dir, "sessions", "session.json")

    def tearDown(self):
        shutil.rmtree(self.tmp_dir, ignore_errors=True)

    def test_save_creates_parent_directory(self):
        state = _make_session(self.tmp_dir)
        save_session(state, self.session_path)
        self.assertTrue(os.path.isfile(self.session_path))

    def test_save_does_not_leave_temp_file_behind(self):
        state = _make_session(self.tmp_dir)
        save_session(state, self.session_path)
        sessions_dir = os.path.dirname(self.session_path)
        files = os.listdir(sessions_dir)
        # Only the final JSON file should exist (no .tmp artifacts)
        self.assertEqual(len(files), 1)
        self.assertEqual(files[0], "session.json")

    def test_existing_file_overwritten_on_resave(self):
        state = _make_session(self.tmp_dir, img_success=3)
        save_session(state, self.session_path)
        state["img_success"] = 10
        save_session(state, self.session_path)
        loaded = load_session(self.session_path)
        self.assertEqual(loaded["img_success"], 10)


class TestClearSession(unittest.TestCase):
    def setUp(self):
        self.tmp_dir = tempfile.mkdtemp()
        self.session_path = os.path.join(self.tmp_dir, "sessions", "session.json")

    def tearDown(self):
        shutil.rmtree(self.tmp_dir, ignore_errors=True)

    def test_clear_removes_file(self):
        state = _make_session(self.tmp_dir)
        save_session(state, self.session_path)
        self.assertTrue(session_exists(self.session_path))
        clear_session(self.session_path)
        self.assertFalse(session_exists(self.session_path))

    def test_clear_does_not_raise_when_file_missing(self):
        # Should be safe to call even if no file exists
        try:
            clear_session(self.session_path)
        except Exception as e:
            self.fail(f"clear_session raised {e!r} when file was missing")


class TestVerifySession(unittest.TestCase):
    def setUp(self):
        self.tmp_dir = tempfile.mkdtemp()

    def tearDown(self):
        shutil.rmtree(self.tmp_dir, ignore_errors=True)

    def test_returns_empty_list_for_valid_state(self):
        state = _make_session(self.tmp_dir)
        issues = verify_session(state)
        self.assertEqual(issues, [])

    def test_detects_missing_input_folder(self):
        state = _make_session(self.tmp_dir)
        state["input_folder"] = "/nonexistent/path/input"
        issues = verify_session(state)
        self.assertTrue(any("input" in i.lower() for i in issues))

    def test_detects_missing_temp_folder(self):
        state = _make_session(self.tmp_dir, img_success=1)
        state["temp_folder"] = "/nonexistent/path/temp"
        issues = verify_session(state)
        self.assertTrue(any("temp" in i.lower() for i in issues))

    def test_does_not_require_temp_before_conversion_starts(self):
        extract_staging = os.path.join(self.tmp_dir, "temp_extract")
        os.makedirs(os.path.join(extract_staging, "archive"), exist_ok=True)
        with open(os.path.join(extract_staging, "archive", "a.jpg"), "w", encoding="utf-8") as f:
            f.write("")

        state = _make_session(
            self.tmp_dir,
            temp_folder="/nonexistent/path/temp",
            remaining_images=[],
            remaining_videos=[],
            remaining_staged_images=[os.path.join(extract_staging, "archive", "a.jpg")],
        )
        state["extract_staging"] = extract_staging

        issues = verify_session(state)

        self.assertEqual(issues, [])

    def test_ignores_empty_remaining_lists(self):
        state = _make_session(self.tmp_dir, remaining_images=[], remaining_videos=[])
        issues = verify_session(state)
        self.assertEqual(issues, [])

    def test_detects_missing_remaining_image_file(self):
        # Create a real file so the other passes, leave one missing
        input_folder = os.path.join(self.tmp_dir, "input")
        os.makedirs(input_folder, exist_ok=True)
        real_img = os.path.join(input_folder, "exists.jpg")
        with open(real_img, "w") as f:
            f.write("")
        missing_img = os.path.join(input_folder, "ghost.jpg")

        state = _make_session(self.tmp_dir, remaining_images=[real_img, missing_img])
        issues = verify_session(state)
        self.assertTrue(any("ghost.jpg" in i for i in issues))

    def test_detects_missing_remaining_video_file(self):
        input_folder = os.path.join(self.tmp_dir, "input")
        missing_vid = os.path.join(input_folder, "ghost.mp4")
        state = _make_session(self.tmp_dir, remaining_videos=[missing_vid])
        issues = verify_session(state)
        self.assertTrue(any("ghost.mp4" in i for i in issues))

    def test_does_not_flag_existing_remaining_files(self):
        input_folder = os.path.join(self.tmp_dir, "input")
        os.makedirs(input_folder, exist_ok=True)
        real_img = os.path.join(input_folder, "real.jpg")
        with open(real_img, "w") as f:
            f.write("")
        state = _make_session(self.tmp_dir, remaining_images=[real_img])
        issues = verify_session(state)
        self.assertEqual(issues, [])


if __name__ == "__main__":
    unittest.main()
