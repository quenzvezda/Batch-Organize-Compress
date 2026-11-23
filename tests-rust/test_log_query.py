import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / "scripts/query-logs.ps1"


@unittest.skipUnless(os.name == "nt", "Windows PowerShell query")
class QueryTests(unittest.TestCase):
    def test_filters_rotated_logs_and_tolerates_truncated_tail(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            records = [dict(timestamp=f"2026-11-23T12:00:0{i}Z", sequence=i,
                            instance_id="instance", batch_id="batch-a", job_id="job-a",
                            level="ERROR" if i == 2 else "INFO", event=event, data={"i": i})
                       for i, event in enumerate(["job_started", "conversion_staged", "engine_error", "output_published"])]
            (root / "instance.0000.jsonl").write_text("\n".join(json.dumps(r) for r in records[:2]) + "\n", encoding="utf-8")
            (root / "instance.0001.jsonl").write_text("\n".join(json.dumps(r) for r in records[2:]) + '\n{"timestamp":', encoding="utf-8")
            powershell = Path(os.environ["SYSTEMROOT"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
            def query(*args):
                result = subprocess.run([str(powershell), "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(SCRIPT),
                                         "-LogDir", folder, "-Json", *args], capture_output=True, text=True, timeout=20)
                self.assertEqual(result.returncode, 0, result.stderr)
                return [json.loads(line) for line in result.stdout.splitlines() if line.strip()]
            with (root / "instance.0001.jsonl").open("a", encoding="utf-8"):
                self.assertEqual(len(query("-BatchId", "batch-a")), 4)
            self.assertEqual(query("-Level", "ERROR")[0]["event"], "engine_error")
            self.assertEqual(query("-Event", "*staged")[0]["job_id"], "job-a")
            self.assertEqual(query("-Limit", "1")[0]["event"], "output_published")
            self.assertEqual(query("-Since", "2026-11-23T12:00:03Z")[0]["sequence"], 3)


if __name__ == "__main__":
    unittest.main()
