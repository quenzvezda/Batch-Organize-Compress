import os
import sys
import json
import shutil
import tempfile
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(__file__), '..', 'src'))

from password_vault import load_passwords, save_passwords


class TestLoadPasswords(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp()
        self.config_path = os.path.join(self.tmp, 'config', 'archive_passwords.json')

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def test_returns_empty_list_when_file_missing(self):
        self.assertEqual(load_passwords(self.config_path), [])
        self.assertTrue(os.path.isfile(self.config_path))
        with open(self.config_path, "r", encoding="utf-8") as f:
            self.assertEqual(json.load(f), {"passwords": []})

    def test_copies_example_template_when_present(self):
        example_path = self.config_path.replace(".json", ".example.json")
        os.makedirs(os.path.dirname(example_path), exist_ok=True)
        with open(example_path, "w", encoding="utf-8") as f:
            json.dump({"passwords": ["template-pass"]}, f)

        self.assertEqual(load_passwords(self.config_path), ["template-pass"])
        with open(self.config_path, "r", encoding="utf-8") as f:
            self.assertEqual(json.load(f), {"passwords": ["template-pass"]})

    def test_returns_passwords_from_valid_file(self):
        os.makedirs(os.path.dirname(self.config_path), exist_ok=True)
        with open(self.config_path, 'w') as f:
            json.dump({"passwords": ["abc", "def"]}, f)
        self.assertEqual(load_passwords(self.config_path), ["abc", "def"])

    def test_returns_empty_list_for_corrupt_json(self):
        os.makedirs(os.path.dirname(self.config_path), exist_ok=True)
        with open(self.config_path, 'w') as f:
            f.write("not valid {{json")
        self.assertEqual(load_passwords(self.config_path), [])

    def test_returns_empty_list_for_missing_key(self):
        os.makedirs(os.path.dirname(self.config_path), exist_ok=True)
        with open(self.config_path, 'w') as f:
            json.dump({"other_key": "value"}, f)
        self.assertEqual(load_passwords(self.config_path), [])

    def test_converts_non_string_values_to_strings(self):
        os.makedirs(os.path.dirname(self.config_path), exist_ok=True)
        with open(self.config_path, 'w') as f:
            json.dump({"passwords": [123, 456]}, f)
        self.assertEqual(load_passwords(self.config_path), ["123", "456"])


class TestSavePasswords(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp()
        self.config_path = os.path.join(self.tmp, 'config', 'archive_passwords.json')

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def test_roundtrip(self):
        passwords = ["pass1", "pass2", "secret!"]
        save_passwords(passwords, self.config_path)
        self.assertEqual(load_passwords(self.config_path), passwords)

    def test_creates_parent_directory(self):
        save_passwords(["pw"], self.config_path)
        self.assertTrue(os.path.isfile(self.config_path))

    def test_no_temp_files_left_behind(self):
        save_passwords(["pw"], self.config_path)
        files = os.listdir(os.path.dirname(self.config_path))
        self.assertEqual(len(files), 1)
        self.assertEqual(files[0], 'archive_passwords.json')

    def test_overwrites_existing_file(self):
        save_passwords(["old"], self.config_path)
        save_passwords(["new1", "new2"], self.config_path)
        self.assertEqual(load_passwords(self.config_path), ["new1", "new2"])

    def test_saves_empty_list(self):
        save_passwords([], self.config_path)
        self.assertEqual(load_passwords(self.config_path), [])

    def test_unicode_passwords(self):
        passwords = ["pässwörd", "パスワード", "密码"]
        save_passwords(passwords, self.config_path)
        self.assertEqual(load_passwords(self.config_path), passwords)


if __name__ == "__main__":
    unittest.main()
