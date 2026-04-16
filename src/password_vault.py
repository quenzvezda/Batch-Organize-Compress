import os
import json
import tempfile
import shutil


def ensure_password_vault(config_path: str) -> None:
    """Create the runtime password vault from the example file or a skeleton."""
    if os.path.isfile(config_path):
        return
    dir_path = os.path.dirname(config_path)
    if dir_path:
        os.makedirs(dir_path, exist_ok=True)
    base, ext = os.path.splitext(config_path)
    example_path = f"{base}.example{ext}"
    if os.path.isfile(example_path):
        shutil.copyfile(example_path, config_path)
        return
    with open(config_path, "w", encoding="utf-8") as f:
        json.dump({"passwords": []}, f, indent=2, ensure_ascii=False)


def load_passwords(config_path: str) -> list:
    """Load passwords from config file. Returns [] if file missing or invalid."""
    try:
        ensure_password_vault(config_path)
        with open(config_path, 'r', encoding='utf-8') as f:
            data = json.load(f)
        return [str(p) for p in data.get("passwords", [])]
    except (FileNotFoundError, json.JSONDecodeError, Exception):
        return []


def save_passwords(passwords: list, config_path: str) -> None:
    """Atomically save passwords list to config file."""
    dir_path = os.path.dirname(config_path)
    if dir_path:
        os.makedirs(dir_path, exist_ok=True)
    data = {"passwords": list(passwords)}
    with tempfile.NamedTemporaryFile(
        'w', dir=dir_path or '.', suffix='.tmp', delete=False, encoding='utf-8'
    ) as tf:
        json.dump(data, tf, indent=2, ensure_ascii=False)
        tmp_path = tf.name
    os.replace(tmp_path, config_path)
