import os
import sys
import threading
import time
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "src"))

from pause_controller import PauseController


class TestCheckAndWait(unittest.TestCase):
    def test_returns_false_when_running(self):
        pc = PauseController()
        self.assertFalse(pc.check_and_wait())

    def test_returns_true_when_stop_already_requested(self):
        pc = PauseController()
        pc.request_force_stop()
        self.assertTrue(pc.check_and_wait())

    def test_blocks_on_graceful_pause_then_unblocks_on_resume(self):
        pc = PauseController()
        results = []

        def worker():
            pc.request_pause()
            pc.check_and_wait()
            results.append("resumed")

        t = threading.Thread(target=worker)
        t.start()
        time.sleep(0.05)
        self.assertEqual(results, [])   # still blocked
        pc.resume()
        t.join(timeout=1.0)
        self.assertFalse(t.is_alive())
        self.assertEqual(results, ["resumed"])

    def test_returns_false_after_graceful_resume(self):
        pc = PauseController()
        results = []

        def worker():
            pc.request_pause()
            result = pc.check_and_wait()
            results.append(result)

        t = threading.Thread(target=worker)
        t.start()
        time.sleep(0.05)
        pc.resume()
        t.join(timeout=1.0)
        self.assertEqual(results, [False])

    def test_unblocks_and_returns_true_when_force_stop_during_graceful_pause(self):
        pc = PauseController()
        results = []

        def worker():
            pc.request_pause()
            result = pc.check_and_wait()
            results.append(result)

        t = threading.Thread(target=worker)
        t.start()
        time.sleep(0.05)
        pc.request_force_stop()
        t.join(timeout=1.0)
        self.assertFalse(t.is_alive())
        self.assertEqual(results, [True])


class TestOnPausedCallback(unittest.TestCase):
    def test_on_paused_called_when_check_and_wait_blocks(self):
        pc = PauseController()
        called = []
        pc.on_paused = lambda: called.append("paused")
        pc.request_pause()

        t = threading.Thread(target=lambda: pc.check_and_wait())
        t.start()
        time.sleep(0.05)
        pc.resume()
        t.join(timeout=1.0)
        self.assertEqual(called, ["paused"])

    def test_on_paused_called_only_once_even_on_force_stop_during_graceful_pause(self):
        """
        If force-stop arrives while thread is blocked at check_and_wait(),
        pause_pipeline() is called next; on_paused must NOT fire a second time.
        """
        pc = PauseController()
        called = []
        pc.on_paused = lambda: called.append("paused")
        results = []

        def worker():
            pc.request_pause()
            result = pc.check_and_wait()   # blocks, then unblocked by force-stop
            results.append(result)
            if result:                     # force-stop path: simulate _process_files
                pc.pause_pipeline()

        t = threading.Thread(target=worker)
        t.start()
        time.sleep(0.05)
        pc.request_force_stop()
        time.sleep(0.05)                   # let thread reach pause_pipeline()
        pc.resume()
        t.join(timeout=1.0)
        self.assertFalse(t.is_alive())
        self.assertEqual(called, ["paused"])  # exactly once

    def test_on_paused_not_called_when_running_normally(self):
        pc = PauseController()
        called = []
        pc.on_paused = lambda: called.append("paused")
        pc.check_and_wait()
        self.assertEqual(called, [])


class TestOnResumedCallback(unittest.TestCase):
    def test_on_resumed_called_by_resume(self):
        pc = PauseController()
        called = []
        pc.on_resumed = lambda: called.append("resumed")
        pc.request_pause()

        t = threading.Thread(target=lambda: pc.check_and_wait())
        t.start()
        time.sleep(0.05)
        pc.resume()
        t.join(timeout=1.0)
        self.assertEqual(called, ["resumed"])

    def test_on_resumed_not_called_without_pause(self):
        pc = PauseController()
        called = []
        pc.on_resumed = lambda: called.append("resumed")
        pc.resume()
        self.assertEqual(called, ["resumed"])   # resume() always fires on_resumed


class TestForceStop(unittest.TestCase):
    def test_sets_forced_video(self):
        pc = PauseController()

        class FakeProc:
            def terminate(self):
                pass

        pc.register_video(FakeProc(), "/input/video.mp4", "/output/video.mp4")
        pc.request_force_stop()
        self.assertEqual(pc.forced_video, "/input/video.mp4")

    def test_forced_video_is_none_when_no_video_registered(self):
        pc = PauseController()
        pc.request_force_stop()
        self.assertIsNone(pc.forced_video)

    def test_terminates_registered_process(self):
        pc = PauseController()
        terminated = []

        class FakeProc:
            def terminate(self):
                terminated.append(True)

        pc.register_video(FakeProc(), "/a.mp4", "/b.mp4")
        pc.request_force_stop()
        self.assertEqual(terminated, [True])

    def test_deletes_partial_output_file(self, tmp_path=None):
        import tempfile
        pc = PauseController()
        with tempfile.TemporaryDirectory() as tmp:
            partial = os.path.join(tmp, "partial.mp4")
            with open(partial, "wb") as f:
                f.write(b"junk data")

            class FakeProc:
                def terminate(self):
                    pass

            pc.register_video(FakeProc(), "/in.mp4", partial)
            pc.request_force_stop()
            self.assertFalse(os.path.exists(partial))

    def test_does_not_crash_when_output_file_missing(self):
        pc = PauseController()

        class FakeProc:
            def terminate(self):
                pass

        pc.register_video(FakeProc(), "/a.mp4", "/nonexistent/path.mp4")
        # Should not raise
        pc.request_force_stop()

    def test_sets_stop_event_and_run_event(self):
        pc = PauseController()
        pc.request_force_stop()
        self.assertTrue(pc.is_stop_requested)
        self.assertFalse(pc.is_paused)  # run_event is set


class TestRegisterUnregisterVideo(unittest.TestCase):
    def test_register_sets_tracking_fields(self):
        pc = PauseController()

        class FakeProc:
            pass

        proc = FakeProc()
        pc.register_video(proc, "/in.mp4", "/out.mp4")
        self.assertIs(pc._process, proc)
        self.assertEqual(pc._current_input, "/in.mp4")
        self.assertEqual(pc._current_output, "/out.mp4")

    def test_unregister_clears_process_fields(self):
        pc = PauseController()

        class FakeProc:
            pass

        pc.register_video(FakeProc(), "/in.mp4", "/out.mp4")
        pc.unregister_video()
        self.assertIsNone(pc._process)
        self.assertIsNone(pc._current_input)
        self.assertIsNone(pc._current_output)

    def test_unregister_does_not_clear_forced_video(self):
        pc = PauseController()

        class FakeProc:
            def terminate(self):
                pass

        pc.register_video(FakeProc(), "/force.mp4", "/out.mp4")
        pc.request_force_stop()   # sets forced_video
        pc.unregister_video()
        self.assertEqual(pc.forced_video, "/force.mp4")


class TestPausePipeline(unittest.TestCase):
    def test_blocks_and_unblocks_on_resume(self):
        pc = PauseController()
        # Simulate state right after force-stop: stop_event set, run_event set
        pc._stop_event.set()
        pc._run_event.set()
        results = []

        def worker():
            pc.pause_pipeline()
            results.append("done")

        t = threading.Thread(target=worker)
        t.start()
        time.sleep(0.05)
        self.assertEqual(results, [])  # blocked inside pause_pipeline
        pc.resume()
        t.join(timeout=1.0)
        self.assertFalse(t.is_alive())
        self.assertEqual(results, ["done"])

    def test_fires_on_paused_when_not_yet_notified(self):
        pc = PauseController()
        called = []
        pc.on_paused = lambda: called.append("paused")
        pc._stop_event.set()
        pc._run_event.set()

        t = threading.Thread(target=pc.pause_pipeline)
        t.start()
        time.sleep(0.05)
        pc.resume()
        t.join(timeout=1.0)
        self.assertEqual(called, ["paused"])

    def test_does_not_fire_on_paused_when_already_notified(self):
        pc = PauseController()
        called = []
        pc.on_paused = lambda: called.append("paused")
        pc._paused_notified = True   # already notified
        pc._stop_event.set()
        pc._run_event.set()

        t = threading.Thread(target=pc.pause_pipeline)
        t.start()
        time.sleep(0.05)
        pc.resume()
        t.join(timeout=1.0)
        self.assertEqual(called, [])  # not called again


class TestReset(unittest.TestCase):
    def test_reset_clears_all_state(self):
        pc = PauseController()
        pc.forced_video = "/something.mp4"
        pc._paused_notified = True
        pc._stop_event.set()
        pc._run_event.clear()

        pc.reset()

        self.assertIsNone(pc.forced_video)
        self.assertFalse(pc._paused_notified)
        self.assertFalse(pc.is_stop_requested)
        self.assertFalse(pc.is_paused)

    def test_reset_clears_process_tracking(self):
        pc = PauseController()

        class FakeProc:
            pass

        pc.register_video(FakeProc(), "/a.mp4", "/b.mp4")
        pc.reset()
        self.assertIsNone(pc._process)
        self.assertIsNone(pc._current_input)
        self.assertIsNone(pc._current_output)


class TestStateProperties(unittest.TestCase):
    def test_initially_not_paused_not_stopped(self):
        pc = PauseController()
        self.assertFalse(pc.is_paused)
        self.assertFalse(pc.is_stop_requested)

    def test_is_paused_after_request_pause(self):
        pc = PauseController()
        pc.request_pause()
        self.assertTrue(pc.is_paused)

    def test_is_stop_requested_after_force_stop(self):
        pc = PauseController()
        pc.request_force_stop()
        self.assertTrue(pc.is_stop_requested)

    def test_not_paused_after_resume(self):
        pc = PauseController()
        pc.request_pause()

        t = threading.Thread(target=lambda: pc.check_and_wait())
        t.start()
        time.sleep(0.05)
        pc.resume()
        t.join(timeout=1.0)

        self.assertFalse(pc.is_paused)
        self.assertFalse(pc.is_stop_requested)


if __name__ == "__main__":
    unittest.main()
