import os
import re
import subprocess
from file_utils import collect_files, prepare_output_path, get_parent_folder_name
from console import print_success, print_error, print_warning

VIDEO_EXTENSIONS = ('.mp4', '.avi', '.mov', '.mkv')

HANDBRAKE_PROGRESS_RE = re.compile(r"Encoding:.*?(\d+\.\d+)\s*%")
HANDBRAKE_ETA_RE = re.compile(r"ETA\s+(\d+h\d+m\d+s)")
HANDBRAKE_STATS_RE = re.compile(r"(\d+\.\d+\s*fps).*?(ETA\s+\d+h\d+m\d+s)")


def extract_metadata(input_path, metadata_file):
    command = [
        "ffprobe", "-v", "error", "-select_streams", "v:0",
        "-show_entries", "stream_tags=creation_time",
        "-of", "default=nw=1:nk=1", input_path
    ]
    with open(metadata_file, "w", encoding="utf-8") as file:
        subprocess.run(command, stdout=file, stderr=subprocess.DEVNULL,
                       check=True, creationflags=subprocess.CREATE_NO_WINDOW)


def apply_metadata(metadata_file, output_video_path):
    with open(metadata_file, "r", encoding="utf-8") as file:
        creation_time = file.readline().strip()

    if not creation_time:
        print_warning(f"No creation_time metadata found for {os.path.basename(output_video_path)}, skipping metadata apply.")
        return

    temp_path = output_video_path + "_temp.mp4"
    try:
        command = [
            "ffmpeg", "-i", output_video_path, "-c", "copy",
            "-metadata", f"creation_time={creation_time}", "-y",
            temp_path
        ]
        subprocess.run(command, check=True, stdout=subprocess.DEVNULL,
                       stderr=subprocess.DEVNULL, creationflags=subprocess.CREATE_NO_WINDOW)
        os.replace(temp_path, output_video_path)
    finally:
        if os.path.exists(temp_path):
            try:
                os.remove(temp_path)
            except OSError:
                pass


def convert_video_with_progress(input_path, output_path, preset_file,
                                status_callback=None, detail_progress_callback=None,
                                stats_callback=None, pause_controller=None):
    metadata_file = os.path.splitext(input_path)[0] + ".txt"
    file_name = os.path.basename(input_path)
    process = None

    try:
        extract_metadata(input_path, metadata_file)

        command = [
            "HandBrakeCLI", "-i", input_path, "-o", output_path,
            "--preset-import-file", preset_file,
        ]

        process = subprocess.Popen(
            command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
            encoding='utf-8', errors='replace', bufsize=1,
            creationflags=subprocess.CREATE_NO_WINDOW
        )

        if pause_controller:
            pause_controller.register_video(process, input_path, output_path)

        buffer = ""
        for char in iter(lambda: process.stdout.read(1), ""):
            if char == "\r" or char == "\n":
                if buffer.strip():
                    match = HANDBRAKE_PROGRESS_RE.search(buffer)
                    if match:
                        percent = float(match.group(1)) / 100.0
                        if detail_progress_callback:
                            detail_progress_callback(percent)
                            
                        stats_match = HANDBRAKE_STATS_RE.search(buffer)
                        if stats_match and stats_callback:
                            fps = stats_match.group(1)
                            eta = stats_match.group(2)
                            stats_callback(f"{fps} | {eta}")

                        if status_callback:
                            status_callback(f"Encoding {file_name}")
                buffer = ""
            else:
                buffer += char

        process.wait()
        if process.returncode != 0:
            raise subprocess.CalledProcessError(process.returncode, command)

        if detail_progress_callback:
            detail_progress_callback(1.0)
        if stats_callback:
            stats_callback("Completed")

        # Apply metadata (non-fatal — video is already compressed successfully)
        try:
            apply_metadata(metadata_file, output_path)
        except Exception as e:
            print_warning(f"Failed to apply metadata to {file_name} (non-critical): {e}")

    except Exception as e:
        print_error(f"Error converting video {file_name}: {e}")
        if status_callback:
            status_callback(f"Error converting {file_name}")
        return False
    finally:
        # Always clean up subprocess to release file handles
        if process is not None:
            try:
                if process.poll() is None:
                    process.terminate()
                    try:
                        process.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait(timeout=5)
            except Exception:
                pass
        if pause_controller:
            pause_controller.unregister_video()
        # Clean up metadata file
        if os.path.exists(metadata_file):
            try:
                os.remove(metadata_file)
            except OSError:
                pass

    return True


def batch_convert_videos(input_folder, output_folder, preset_file,
                         status_callback=None, progress_callback=None, detail_progress_callback=None,
                         stats_callback=None, folder_callback=None,
                         file_list=None, pause_controller=None,
                         remaining_tracker=None):
    """
    Konversi semua video dalam folder input ke folder output.

    Args:
        file_list: explicit list of input paths; if None, collected from input_folder.
        pause_controller: PauseController instance for graceful/force-stop support.

    Returns (success_count, failed_count, remaining_files).
    remaining_files is empty on normal completion; non-empty after a force-stop.
    """
    video_files = file_list if file_list is not None else collect_files(input_folder, VIDEO_EXTENSIONS)
    total_videos = len(video_files)

    if total_videos == 0:
        if status_callback:
            status_callback("No videos to convert.")
        print_success("No videos to convert.")
        return 0, 0, []

    failed_count = 0
    remaining: list = []

    for i, input_path in enumerate(video_files):
        # Update mutable tracker so on_paused closure sees the precise remaining list
        if remaining_tracker is not None:
            remaining_tracker[:] = video_files[i:]
        # Pause / stop checkpoint — checked before processing each video
        if pause_controller:
            should_stop = pause_controller.check_and_wait()
            if should_stop:
                remaining = video_files[i:]
                break

        try:
            output_path = prepare_output_path(input_path, input_folder, output_folder, '.mp4')

            parent_folder = get_parent_folder_name(input_path, input_folder)
            if folder_callback:
                folder_callback(parent_folder)

            success = convert_video_with_progress(
                input_path, output_path, preset_file,
                status_callback, detail_progress_callback, stats_callback,
                pause_controller=pause_controller,
            )

            if not success:
                if pause_controller and pause_controller.is_stop_requested:
                    # Force-stop killed this video — re-queue it for resume
                    remaining = video_files[i:]
                    break
                failed_count += 1
            else:
                print_success(f"Successfully converted: {os.path.basename(input_path)}")
        except Exception as e:
            failed_count += 1
            print_error(f"Unexpected error processing {os.path.basename(input_path)}: {e}")

        if progress_callback:
            progress_callback((i + 1) / total_videos)

    success_count = (total_videos - len(remaining)) - failed_count

    if not remaining:
        summary = f"Converted {success_count}/{total_videos} videos."
        if failed_count > 0:
            summary += f" ({failed_count} failed)"
            print_warning(summary)
        else:
            print_success(summary)
        if status_callback:
            status_callback(summary)

    return success_count, failed_count, remaining
