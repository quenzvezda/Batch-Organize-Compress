import os
from natsort import natsorted


def collect_files(input_folder, extensions):
    """
    Walk through input_folder recursively and collect all files matching
    the given extensions, in natural sort order (dirs and files both).

    :param input_folder: Root folder to search.
    :param extensions: Tuple of file extensions to match (e.g. ('.png', '.jpg')).
    :return: List of absolute file paths in natural sort order.
    """
    result = []
    for root, dirs, files in os.walk(input_folder):
        dirs[:] = natsorted(dirs)   # ensure consistent walk order across subdirs
        for file in natsorted(files):
            if file.lower().endswith(extensions):
                result.append(os.path.join(root, file))
    return result


def get_total_size(file_paths):
    """Return the total size in bytes for the provided file paths."""
    total_size = 0
    for file_path in file_paths:
        if os.path.isfile(file_path):
            total_size += os.path.getsize(file_path)
    return total_size


def format_size(size_bytes):
    """Format a byte size into a human-readable string."""
    if size_bytes < 1024:
        return f"{size_bytes} B"

    value = float(size_bytes)
    for unit in ("KB", "MB", "GB", "TB"):
        value /= 1024
        if value < 1024 or unit == "TB":
            return f"{value:.2f} {unit}"


def build_conversion_summary(input_size, output_size, image_count, video_count, failed_count):
    """Build summary text and color for the conversion result."""
    saved_size = max(input_size - output_size, 0)
    media_parts = []

    if image_count:
        media_parts.append(f"{image_count} image{'s' if image_count != 1 else ''}")
    if video_count:
        media_parts.append(f"{video_count} video{'s' if video_count != 1 else ''}")

    status_text = "Successfully converted this batch"
    summary_color = "#10B981"
    if failed_count > 0:
        status_text = "Partially converted this batch"
        summary_color = "#F59E0B"

    summary_text = (
        f"{status_text} from {format_size(input_size)} to {format_size(output_size)} "
        f"(saved {format_size(saved_size)})"
    )

    if media_parts:
        summary_text += f" - {', '.join(media_parts)}"

    if failed_count > 0:
        summary_text += f" ({failed_count} failed)"

    return summary_text, summary_color


def get_parent_folder_name(file_path, input_folder):
    """
    Return the first path segment of file_path relative to input_folder.
    This is the top-level "album" folder name the file lives in.

    :param file_path: Absolute path of the file.
    :param input_folder: Root input folder.
    :return: First relative path segment (e.g. album folder name), or the
             filename itself if the file sits directly in input_folder.
    """
    rel = os.path.relpath(file_path, input_folder)
    parts = rel.split(os.sep)
    return parts[0]


def prepare_output_path(input_path, input_folder, output_folder, new_ext):
    """
    Build the output file path mirroring the input folder structure,
    creating intermediate directories as needed.

    :param input_path: Absolute path of the source file.
    :param input_folder: Root input folder.
    :param output_folder: Root output folder.
    :param new_ext: New file extension including dot (e.g. '.jpg').
    :return: Absolute path for the output file.
    """
    relative_path = os.path.relpath(os.path.dirname(input_path), input_folder)
    current_output_folder = os.path.join(output_folder, relative_path)
    os.makedirs(current_output_folder, exist_ok=True)
    file_name = os.path.basename(input_path)
    return os.path.join(current_output_folder, os.path.splitext(file_name)[0] + new_ext)
