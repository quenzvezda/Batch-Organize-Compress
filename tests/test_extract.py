import io
import os
import sys
import shutil
import tempfile
import zipfile
import unittest
import threading
import time
from unittest import mock

sys.path.insert(0, os.path.join(os.path.dirname(__file__), '..', 'src'))

from extract import (
    ARCHIVE_EXTENSIONS,
    ExtractionResult,
    _dest_name_for,
    check_rar_available,
    try_extract_archive,
    auto_extract_archives,
)
from pause_controller import PauseController


def _make_zip(path, files: dict):
    """Create an unencrypted ZIP at path with {filename: content_str} dict."""
    os.makedirs(os.path.dirname(path) or '.', exist_ok=True)
    with zipfile.ZipFile(path, 'w', zipfile.ZIP_DEFLATED) as zf:
        for fname, content in files.items():
            zf.writestr(fname, content)


def _make_7z(path, files: dict, password=None):
    """Create a 7z at path with {filename: content_str} dict via py7zr."""
    import py7zr
    os.makedirs(os.path.dirname(path) or '.', exist_ok=True)
    with py7zr.SevenZipFile(path, 'w', password=password) as sz:
        for fname, content in files.items():
            buf = io.BytesIO(content.encode('utf-8') if isinstance(content, str) else content)
            sz.writef(buf, fname)


class TestDestNameFor(unittest.TestCase):
    def test_zip(self):
        self.assertEqual(_dest_name_for('ABC.zip'), 'ABC')

    def test_rar(self):
        self.assertEqual(_dest_name_for('photos.rar'), 'photos')

    def test_seven_z(self):
        self.assertEqual(_dest_name_for('My Archive.7z'), 'My Archive')

    def test_tar_gz(self):
        self.assertEqual(_dest_name_for('archive.tar.gz'), 'archive')

    def test_tar_bz2(self):
        self.assertEqual(_dest_name_for('data.tar.bz2'), 'data')

    def test_tar_xz(self):
        self.assertEqual(_dest_name_for('stuff.tar.xz'), 'stuff')

    def test_path_with_directory(self):
        self.assertEqual(_dest_name_for('/some/path/My File.zip'), 'My File')


class TestTryExtractZip(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp()

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def test_extract_unencrypted_zip(self):
        zip_path = os.path.join(self.tmp, 'test.zip')
        _make_zip(zip_path, {'hello.txt': 'hello world'})
        dest = os.path.join(self.tmp, 'out')

        ok, reason = try_extract_archive(zip_path, dest, passwords=[])

        self.assertTrue(ok)
        self.assertEqual(reason, '')
        self.assertTrue(os.path.isfile(os.path.join(dest, 'hello.txt')))

    def test_extract_zip_with_subdirectory(self):
        zip_path = os.path.join(self.tmp, 'multi.zip')
        _make_zip(zip_path, {'a.txt': 'aaa', 'sub/c.txt': 'ccc'})
        dest = os.path.join(self.tmp, 'out')

        ok, _ = try_extract_archive(zip_path, dest, passwords=[])

        self.assertTrue(ok)
        self.assertTrue(os.path.isfile(os.path.join(dest, 'a.txt')))
        self.assertTrue(os.path.isfile(os.path.join(dest, 'sub', 'c.txt')))

    def test_returns_false_for_corrupt_zip(self):
        corrupt_path = os.path.join(self.tmp, 'corrupt.zip')
        with open(corrupt_path, 'wb') as f:
            f.write(b'not a zip file at all')
        dest = os.path.join(self.tmp, 'out')

        ok, reason = try_extract_archive(corrupt_path, dest, passwords=[])

        self.assertFalse(ok)
        self.assertNotEqual(reason, '')

    def test_dest_dir_cleaned_up_on_failure(self):
        corrupt_path = os.path.join(self.tmp, 'corrupt.zip')
        with open(corrupt_path, 'wb') as f:
            f.write(b'not a zip file at all')
        dest = os.path.join(self.tmp, 'out')

        try_extract_archive(corrupt_path, dest, passwords=[])

        self.assertFalse(os.path.isdir(dest))

    def test_no_password_tried_first_for_unencrypted(self):
        zip_path = os.path.join(self.tmp, 'plain.zip')
        _make_zip(zip_path, {'x.txt': 'data'})
        dest = os.path.join(self.tmp, 'out')

        # Should succeed even with wrong passwords in vault
        ok, _ = try_extract_archive(zip_path, dest, passwords=['wrong1', 'wrong2'])

        self.assertTrue(ok)

    @mock.patch("extract._try_once")
    def test_empty_extraction_does_not_count_as_success(self, mock_try_once):
        zip_path = os.path.join(self.tmp, 'empty.zip')
        _make_zip(zip_path, {'x.txt': 'data'})
        dest = os.path.join(self.tmp, 'out')

        def side_effect(archive_path, dest_dir, password):
            os.makedirs(dest_dir, exist_ok=True)
            if password == 'correct':
                with open(os.path.join(dest_dir, 'x.txt'), 'w', encoding='utf-8') as f:
                    f.write('data')

        mock_try_once.side_effect = side_effect

        ok, reason = try_extract_archive(zip_path, dest, passwords=['wrong1', 'correct'])

        self.assertTrue(ok)
        self.assertEqual(reason, '')
        self.assertTrue(os.path.isfile(os.path.join(dest, 'x.txt')))


class TestTryExtract7z(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp()

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def test_extract_unencrypted_7z(self):
        sz_path = os.path.join(self.tmp, 'test.7z')
        _make_7z(sz_path, {'hello.txt': 'hello world'})
        dest = os.path.join(self.tmp, 'out')

        ok, reason = try_extract_archive(sz_path, dest, passwords=[])

        self.assertTrue(ok)
        self.assertTrue(os.path.isfile(os.path.join(dest, 'hello.txt')))

    def test_extract_encrypted_7z_correct_password(self):
        sz_path = os.path.join(self.tmp, 'encrypted.7z')
        _make_7z(sz_path, {'secret.txt': 'top secret'}, password='correct')
        dest = os.path.join(self.tmp, 'out')

        ok, _ = try_extract_archive(sz_path, dest, passwords=['wrong1', 'correct'])

        self.assertTrue(ok)
        self.assertTrue(os.path.isfile(os.path.join(dest, 'secret.txt')))

    def test_extract_encrypted_7z_all_passwords_wrong(self):
        sz_path = os.path.join(self.tmp, 'locked.7z')
        _make_7z(sz_path, {'secret.txt': 'top secret'}, password='realpass')
        dest = os.path.join(self.tmp, 'out')

        ok, reason = try_extract_archive(sz_path, dest, passwords=['wrong1', 'wrong2'])

        self.assertFalse(ok)
        self.assertNotEqual(reason, '')

    def test_extract_encrypted_7z_empty_password_list(self):
        sz_path = os.path.join(self.tmp, 'locked2.7z')
        _make_7z(sz_path, {'data.txt': 'data'}, password='secret')
        dest = os.path.join(self.tmp, 'out')

        ok, _ = try_extract_archive(sz_path, dest, passwords=[])

        self.assertFalse(ok)

    def test_dest_cleaned_after_failed_7z_password(self):
        sz_path = os.path.join(self.tmp, 'locked3.7z')
        _make_7z(sz_path, {'data.txt': 'data'}, password='secret')
        dest = os.path.join(self.tmp, 'out')

        try_extract_archive(sz_path, dest, passwords=['nope'])

        self.assertFalse(os.path.isdir(dest))


class TestAutoExtractArchives(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp()
        self.input_dir = os.path.join(self.tmp, 'input')
        self.staging_dir = os.path.join(self.tmp, 'staging')
        os.makedirs(self.input_dir)

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def test_empty_input_folder(self):
        result = auto_extract_archives(self.input_dir, self.staging_dir, passwords=[])
        self.assertEqual(result.succeeded, [])
        self.assertEqual(result.failed, [])

    def test_non_archive_files_are_ignored(self):
        with open(os.path.join(self.input_dir, 'photo.jpg'), 'w') as f:
            f.write('fake jpg')
        result = auto_extract_archives(self.input_dir, self.staging_dir, passwords=[])
        self.assertEqual(result.succeeded, [])
        self.assertEqual(result.failed, [])

    def test_single_zip_extracted_to_named_subfolder(self):
        zip_path = os.path.join(self.input_dir, 'ABC.zip')
        _make_zip(zip_path, {'img.jpg': 'fake image data'})

        result = auto_extract_archives(self.input_dir, self.staging_dir, passwords=[])

        self.assertEqual(len(result.succeeded), 1)
        self.assertEqual(len(result.failed), 0)
        self.assertTrue(os.path.isdir(os.path.join(self.staging_dir, 'ABC')))
        self.assertTrue(os.path.isfile(os.path.join(self.staging_dir, 'ABC', 'img.jpg')))

    def test_multiple_archives_mixed_results(self):
        good_zip = os.path.join(self.input_dir, 'Good.zip')
        _make_zip(good_zip, {'a.txt': 'hello'})
        bad_zip = os.path.join(self.input_dir, 'Bad.zip')
        with open(bad_zip, 'wb') as f:
            f.write(b'corrupt data')

        result = auto_extract_archives(self.input_dir, self.staging_dir, passwords=[])

        self.assertEqual(len(result.succeeded), 1)
        self.assertEqual(len(result.failed), 1)
        self.assertIn(good_zip, result.succeeded)
        self.assertEqual(result.failed[0][0], bad_zip)

    def test_rar_skipped_when_rar_unavailable(self):
        rar_path = os.path.join(self.input_dir, 'archive.rar')
        with open(rar_path, 'wb') as f:
            f.write(b'fake rar')

        result = auto_extract_archives(
            self.input_dir, self.staging_dir, passwords=[], rar_available=False
        )

        self.assertEqual(result.succeeded, [])
        self.assertEqual(len(result.failed), 1)
        self.assertIn('unrar', result.failed[0][1])

    def test_result_is_extraction_result_instance(self):
        result = auto_extract_archives(self.input_dir, self.staging_dir, passwords=[])
        self.assertIsInstance(result, ExtractionResult)

    def test_status_callback_called_with_archive_name(self):
        zip_path = os.path.join(self.input_dir, 'A.zip')
        _make_zip(zip_path, {'x.txt': 'x'})
        calls = []
        auto_extract_archives(
            self.input_dir, self.staging_dir, passwords=[],
            status_callback=lambda s: calls.append(s)
        )
        self.assertTrue(any('A.zip' in c for c in calls))

    def test_7z_with_correct_password_from_vault(self):
        sz_path = os.path.join(self.input_dir, 'Secret.7z')
        _make_7z(sz_path, {'doc.txt': 'secret content'}, password='mypass')

        result = auto_extract_archives(
            self.input_dir, self.staging_dir,
            passwords=['wrong1', 'mypass', 'wrong2']
        )

        self.assertEqual(len(result.succeeded), 1)
        self.assertTrue(os.path.isfile(
            os.path.join(self.staging_dir, 'Secret', 'doc.txt')
        ))

    def test_7z_with_all_wrong_passwords_reports_failure(self):
        sz_path = os.path.join(self.input_dir, 'Locked.7z')
        _make_7z(sz_path, {'doc.txt': 'data'}, password='realpass')

        result = auto_extract_archives(
            self.input_dir, self.staging_dir,
            passwords=['wrong1', 'wrong2']
        )

        self.assertEqual(len(result.succeeded), 0)
        self.assertEqual(len(result.failed), 1)

    def test_extract_pauses_with_remaining_archive_queue(self):
        archives = [
            os.path.join(self.input_dir, 'A.zip'),
            os.path.join(self.input_dir, 'B.zip'),
            os.path.join(self.input_dir, 'C.zip'),
        ]
        for path in archives:
            _make_zip(path, {'x.txt': 'data'})

        tracker = []
        captured = []
        call_count = [0]
        pc = PauseController()

        def on_paused():
            captured[:] = list(tracker)

        pc.on_paused = on_paused

        def side_effect(archive_path, dest_dir, passwords):
            call_count[0] += 1
            os.makedirs(dest_dir, exist_ok=True)
            with open(os.path.join(dest_dir, 'x.txt'), 'w', encoding='utf-8') as f:
                f.write('data')
            if call_count[0] == 1:
                pc.request_pause()
            return True, ''

        def run_extract():
            from extract import auto_extract_archives
            return auto_extract_archives(
                self.input_dir,
                self.staging_dir,
                passwords=[],
                pause_controller=pc,
                archive_paths=archives,
                remaining_tracker=tracker,
            )

        with mock.patch('extract.try_extract_archive', side_effect=side_effect):
            result_box = {}

            def target():
                result_box['value'] = run_extract()

            t = threading.Thread(target=target, daemon=True)
            t.start()
            time.sleep(0.3)
            pc.resume()
            t.join(timeout=5)

        result = result_box['value']
        self.assertEqual(captured, archives[1:])
        self.assertEqual(result.succeeded, archives)
        self.assertEqual(result.remaining_archives, [])

    def test_pause_on_last_archive_enters_paused_state(self):
        archive = os.path.join(self.input_dir, 'Last.rar')
        with open(archive, 'wb') as f:
            f.write(b'fake rar')

        tracker = []
        paused = []
        pc = PauseController()

        def on_paused():
            paused.append(True)

        pc.on_paused = on_paused

        def side_effect(archive_path, dest_dir, passwords):
            os.makedirs(dest_dir, exist_ok=True)
            with open(os.path.join(dest_dir, 'x.txt'), 'w', encoding='utf-8') as f:
                f.write('data')
            pc.request_pause()
            return True, ''

        result_box = {}

        with mock.patch('extract.try_extract_archive', side_effect=side_effect):
            def target():
                result_box['value'] = auto_extract_archives(
                    self.input_dir,
                    self.staging_dir,
                    passwords=[],
                    pause_controller=pc,
                    archive_paths=[archive],
                    remaining_tracker=tracker,
                )

            t = threading.Thread(target=target, daemon=True)
            t.start()
            time.sleep(0.3)
            self.assertTrue(paused)  # pause_pipeline should have fired
            pc.resume()
            t.join(timeout=5)

        result = result_box['value']
        self.assertEqual(result.succeeded, [archive])
        self.assertEqual(result.remaining_archives, [])

    def test_pause_checkpoint_blocks_before_next_archive_if_request_was_missed_after_extract(self):
        archives = [
            os.path.join(self.input_dir, 'A.zip'),
            os.path.join(self.input_dir, 'B.zip'),
        ]
        for path in archives:
            _make_zip(path, {'x.txt': 'data'})

        calls = []
        statuses = []

        class DelayedPauseController:
            def __init__(self):
                self._pause_requested = False
                self._resume_event = threading.Event()
                self._resume_event.clear()

            def request_pause(self):
                self._pause_requested = True

            def resume(self):
                self._pause_requested = False
                self._resume_event.set()

            def check_and_wait(self):
                if self._pause_requested:
                    self._resume_event.wait(timeout=5)
                    self._resume_event.clear()
                return False

            @property
            def is_stop_requested(self):
                return False

            @property
            def is_pause_requested(self):
                # Simulate a race where the post-extract pause check misses the request.
                return False

        pc = DelayedPauseController()

        def side_effect(archive_path, dest_dir, passwords):
            calls.append(archive_path)
            os.makedirs(dest_dir, exist_ok=True)
            with open(os.path.join(dest_dir, 'x.txt'), 'w', encoding='utf-8') as f:
                f.write('data')
            if len(calls) == 1:
                pc.request_pause()
            return True, ''

        with mock.patch('extract.try_extract_archive', side_effect=side_effect):
            result_box = {}

            def target():
                result_box['value'] = auto_extract_archives(
                    self.input_dir,
                    self.staging_dir,
                    passwords=[],
                    pause_controller=pc,
                    archive_paths=archives,
                    status_callback=lambda text: statuses.append(text),
                )

            t = threading.Thread(target=target, daemon=True)
            t.start()
            time.sleep(0.3)

            self.assertEqual(calls, [archives[0]])
            self.assertEqual(statuses, [f'Extracting: A.zip (1/2)'])

            pc.resume()
            t.join(timeout=5)

        self.assertEqual(result_box['value'].succeeded, archives)
        self.assertEqual(result_box['value'].remaining_archives, [])

    def test_archive_extensions_constant_covers_common_formats(self):
        for ext in ('.zip', '.rar', '.7z', '.tar', '.tar.gz'):
            self.assertIn(ext, ARCHIVE_EXTENSIONS)


class TestRarToolDetection(unittest.TestCase):
    @mock.patch.dict(os.environ, {"LOCALAPPDATA": r"C:\Users\Test\AppData\Local"}, clear=False)
    @mock.patch("extract.os.path.isfile", side_effect=lambda p: p.lower().endswith("unrar.exe"))
    @mock.patch("extract.shutil.which", return_value=None)
    def test_check_rar_available_prefers_local_unrar_install(self, mock_which, mock_isfile):
        import rarfile

        original_tool = rarfile.UNRAR_TOOL
        try:
            self.assertTrue(check_rar_available())
            self.assertEqual(
                rarfile.UNRAR_TOOL,
                r"C:\Users\Test\AppData\Local\UnRAR\UnRAR.exe",
            )
        finally:
            rarfile.UNRAR_TOOL = original_tool

    @mock.patch.dict(os.environ, {}, clear=True)
    @mock.patch("extract.os.path.isfile", side_effect=lambda p: p.lower().endswith(r"bin\unrar.exe"))
    @mock.patch("extract.shutil.which", return_value=None)
    def test_check_rar_available_falls_back_to_bundled_bin(self, mock_which, mock_isfile):
        import rarfile

        original_tool = rarfile.UNRAR_TOOL
        try:
            self.assertTrue(check_rar_available())
            self.assertIn("bin", rarfile.UNRAR_TOOL.lower())
        finally:
            rarfile.UNRAR_TOOL = original_tool

    @mock.patch("extract.subprocess.run")
    @mock.patch("extract._find_unrar_tool", return_value=r"C:\Users\Test\AppData\Local\UnRAR\UnRAR.exe")
    def test_extract_rar_uses_no_window_flag(self, mock_find_tool, mock_run):
        mock_run.return_value = mock.Mock(returncode=0, stdout="", stderr="")

        from extract import _extract_rar_with_unrar

        _extract_rar_with_unrar(r"C:\archive.rar", r"C:\out", "secret")

        self.assertTrue(mock_run.called)
        self.assertEqual(
            mock_run.call_args.kwargs.get("creationflags"),
            __import__("subprocess").CREATE_NO_WINDOW,
        )


if __name__ == "__main__":
    unittest.main()
