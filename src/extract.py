import os
import shutil
import zipfile
import tarfile
import subprocess
from time import perf_counter
from dataclasses import dataclass, field

from console import print_success, print_error, print_warning
from file_utils import format_size

ARCHIVE_EXTENSIONS = ('.zip', '.rar', '.7z', '.tar', '.tar.gz', '.tar.bz2', '.tar.xz')


@dataclass
class ExtractionResult:
    succeeded: list = field(default_factory=list)   # archive paths that succeeded
    failed: list = field(default_factory=list)       # list of (archive_path, reason)
    remaining_archives: list = field(default_factory=list)


def _dest_name_for(archive_path: str) -> str:
    """Return the output folder name for an archive by stripping its extension."""
    base = os.path.basename(archive_path)
    for compound in ('.tar.gz', '.tar.bz2', '.tar.xz'):
        if base.lower().endswith(compound):
            return base[: -len(compound)]
    return os.path.splitext(base)[0]


def _candidate_rar_tools() -> list[str]:
    """Return possible RAR tool paths, preferring the bundled local install."""
    candidates: list[str] = []
    project_root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    local_appdata = os.environ.get("LOCALAPPDATA", "")
    if local_appdata:
        candidates.extend([
            os.path.join(local_appdata, "UnRAR", "UnRAR.exe"),
            os.path.join(local_appdata, "UnRAR", "unrar.exe"),
        ])
    candidates.extend([
        os.path.join(project_root, "bin", "UnRAR.exe"),
        os.path.join(project_root, "bin", "unrar.exe"),
    ])
    candidates.extend([
        shutil.which("unrar"),
        shutil.which("UnRAR"),
    ])
    seen: set[str] = set()
    unique_candidates: list[str] = []
    for candidate in candidates:
        if not candidate:
            continue
        normalized = os.path.normcase(os.path.normpath(candidate))
        if normalized in seen:
            continue
        seen.add(normalized)
        unique_candidates.append(candidate)
    return unique_candidates


def _find_unrar_tool() -> str | None:
    """Return the first usable UnRAR executable path, or None."""
    for tool in _candidate_rar_tools():
        if os.path.isfile(tool) and os.path.basename(tool).lower().startswith("unrar"):
            return tool
    return None


def _folder_stats(folder_path: str) -> tuple[int, int]:
    """Return (file_count, total_bytes) for files beneath folder_path."""
    file_count = 0
    total_bytes = 0
    for root, _, files in os.walk(folder_path):
        for name in files:
            file_count += 1
            try:
                total_bytes += os.path.getsize(os.path.join(root, name))
            except OSError:
                continue
    return file_count, total_bytes


def _has_extracted_files(folder_path: str) -> bool:
    """Return True when folder_path contains at least one extracted file."""
    file_count, _ = _folder_stats(folder_path)
    return file_count > 0


def _extract_rar_with_unrar(archive_path: str, dest_dir: str, password: str | None) -> None:
    """Extract a RAR archive with the native UnRAR CLI."""
    tool = _find_unrar_tool()
    if not tool:
        raise FileNotFoundError("UnRAR executable not found")

    pwd_arg = "-p-" if not password else f"-p{password}"
    command = [
        tool,
        "x",
        "-y",
        "-o+",
        pwd_arg,
        archive_path,
        dest_dir,
    ]
    result = subprocess.run(
        command,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
        errors="replace",
        creationflags=subprocess.CREATE_NO_WINDOW,
    )
    if result.returncode != 0:
        output = "\n".join(part.strip() for part in (result.stdout, result.stderr) if part and part.strip())
        if not output:
            output = f"UnRAR exited with code {result.returncode}"
        raise RuntimeError(output)


def _try_once(archive_path: str, dest_dir: str, password) -> None:
    """Single extraction attempt with one password. Raises on any failure."""
    lower = archive_path.lower()

    if lower.endswith(('.tar.gz', '.tar.bz2', '.tar.xz', '.tar')):
        with tarfile.open(archive_path) as tf:
            tf.extractall(dest_dir)
        return

    ext = os.path.splitext(lower)[1]

    if ext == '.zip':
        with zipfile.ZipFile(archive_path, 'r') as zf:
            pwd_bytes = password.encode('utf-8') if isinstance(password, str) else password
            zf.extractall(dest_dir, pwd=pwd_bytes)
        return

    if ext == '.7z':
        import py7zr
        with py7zr.SevenZipFile(archive_path, mode='r', password=password) as sz:
            sz.extractall(path=dest_dir)
        return

    if ext == '.rar':
        _extract_rar_with_unrar(archive_path, dest_dir, password)
        return

    raise ValueError(f"Unsupported archive format: {ext}")


def try_extract_archive(archive_path: str, dest_dir: str, passwords: list) -> tuple:
    """
    Try extracting with no password first, then each password in passwords.
    Returns (True, '') on success; (False, last_error_str) on failure.
    Cleans up dest_dir on failure.
    """
    last_error = "Unknown error"
    for password in [None] + list(passwords):
        try:
            if os.path.isdir(dest_dir):
                shutil.rmtree(dest_dir)
            os.makedirs(dest_dir, exist_ok=True)
            _try_once(archive_path, dest_dir, password)
            if not _has_extracted_files(dest_dir):
                last_error = "Extraction completed but produced no files"
                continue
            return True, ""
        except Exception as e:
            last_error = str(e)
            continue

    if os.path.isdir(dest_dir):
        shutil.rmtree(dest_dir)
    return False, last_error


def check_rar_available() -> bool:
    """Return True if a usable UnRAR executable is found."""
    try:
        try:
            import rarfile
        except ImportError:
            rarfile = None
        tool = _find_unrar_tool()
        if tool:
            if rarfile is not None:
                rarfile.UNRAR_TOOL = tool
            return True
        return False
    except Exception:
        return False


def auto_extract_archives(
    input_folder: str,
    staging_dir: str,
    passwords: list,
    status_callback=None,
    rar_available: bool = True,
    pause_controller=None,
    archive_paths: list[str] | None = None,
    remaining_tracker=None,
) -> ExtractionResult:
    """
    Scan input_folder for archive files and extract each to staging_dir/<name>/.
    RAR archives are skipped (and marked failed) when rar_available is False.
    Returns ExtractionResult with succeeded and failed lists.
    """
    result = ExtractionResult()
    os.makedirs(staging_dir, exist_ok=True)

    try:
        if archive_paths is not None:
            archives = []
            for archive_path in archive_paths:
                lower = archive_path.lower()
                if lower.endswith('.rar') and not rar_available:
                    print_warning(f"Skipping RAR (unrar not found): {os.path.basename(archive_path)}")
                    result.failed.append((archive_path, "unrar tool not found"))
                    continue
                archives.append(archive_path)
        else:
            entries = sorted(os.listdir(input_folder))
            archives = []
            for fname in entries:
                fpath = os.path.join(input_folder, fname)
                if not os.path.isfile(fpath):
                    continue
                lower = fname.lower()
                if not any(lower.endswith(ext) for ext in ARCHIVE_EXTENSIONS):
                    continue
                if lower.endswith('.rar') and not rar_available:
                    print_warning(f"Skipping RAR (unrar not found): {fname}")
                    result.failed.append((fpath, "unrar tool not found"))
                    continue
                archives.append(fpath)
    except OSError as e:
        print_error(f"Cannot scan input folder for archives: {e}")
        return result

    for i, archive_path in enumerate(archives):
        remaining = archives[i:]
        if remaining_tracker is not None:
            remaining_tracker[:] = remaining
        if pause_controller and hasattr(pause_controller, "check_and_wait"):
            should_stop = pause_controller.check_and_wait()
            if should_stop:
                result.remaining_archives = remaining
                return result

        fname = os.path.basename(archive_path)
        if status_callback:
            status_callback(f"Extracting: {fname} ({i + 1}/{len(archives)})")

        dest_name = _dest_name_for(archive_path)
        dest_dir = os.path.join(staging_dir, dest_name)

        start = perf_counter()
        success, reason = try_extract_archive(archive_path, dest_dir, passwords)
        elapsed = perf_counter() - start

        if success:
            extracted_count, extracted_bytes = _folder_stats(dest_dir)
            if extracted_count == 0:
                print_warning(f"Extracted: {fname} → {dest_name}/, but no files were produced")
            else:
                print_success(
                    f"Extracted: {fname} → {dest_name}/ "
                    f"({extracted_count} files, {format_size(extracted_bytes)}, {elapsed:.2f}s)"
                )
            result.succeeded.append(archive_path)
        else:
            n = len(passwords) + 1  # +1 for the no-password attempt
            print_error(f"Failed to extract {fname}: {n} password attempt(s). {reason}")
            result.failed.append((archive_path, reason))

        remaining = archives[i + 1 :]
        if remaining_tracker is not None:
            remaining_tracker[:] = remaining
        if pause_controller:
            if pause_controller.is_stop_requested:
                result.remaining_archives = remaining
                return result
            if pause_controller.is_pause_requested:
                pause_controller.pause_pipeline()
                if pause_controller.is_stop_requested:
                    result.remaining_archives = remaining
                    return result

    if remaining_tracker is not None:
        remaining_tracker[:] = []
    result.remaining_archives = []
    return result
