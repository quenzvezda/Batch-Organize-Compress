from PIL import Image
import os
import time
from file_utils import collect_files, prepare_output_path, get_parent_folder_name
from console import print_success, print_error

IMAGE_EXTENSIONS = ('.png', '.jpeg', '.jpg', '.bmp', '.gif')


def convert_image(input_path, output_path, quality, max_resolution):
    """
    Konversi gambar ke format JPG dengan kualitas tertentu, mempertahankan aspek rasio,
    dan mempertahankan metadata EXIF. Returns True on success, False on failure.
    """
    try:
        img = Image.open(input_path)
        exif_data = img.info.get('exif', None)

        if img.mode != 'RGB':
            img = img.convert('RGB')

        img.thumbnail(max_resolution)

        save_args = {'format': 'JPEG', 'quality': quality, 'optimize': True}
        if exif_data:
            save_args['exif'] = exif_data

        img.save(output_path, **save_args)
        return True
    except Exception as e:
        print_error(f"Error processing image {input_path}: {e}")
        return False


def _format_eta(seconds):
    """Format seconds into a human-readable ETA string."""
    if seconds < 0:
        return "calculating..."
    minutes, secs = divmod(int(seconds), 60)
    hours, minutes = divmod(minutes, 60)
    if hours > 0:
        return f"ETA {hours}h{minutes:02d}m{secs:02d}s"
    if minutes > 0:
        return f"ETA {minutes}m{secs:02d}s"
    return f"ETA {secs}s"


def batch_convert_images(input_folder, output_folder, quality, max_resolution,
                         status_callback=None, progress_callback=None,
                         detail_progress_callback=None, stats_callback=None,
                         folder_callback=None):
    """
    Konversi semua gambar dalam folder input ke folder output.
    Returns (success_count, failed_count).
    """
    image_files = collect_files(input_folder, IMAGE_EXTENSIONS)
    total_images = len(image_files)

    if total_images == 0:
        if status_callback:
            status_callback("No images to convert.")
        print_success("No images to convert.")
        return 0, 0

    cumulative_time = 0.0
    failed_count = 0

    for i, input_path in enumerate(image_files, start=1):
        file_name = os.path.basename(input_path)
        parent_folder = get_parent_folder_name(input_path, input_folder)
        if folder_callback:
            folder_callback(parent_folder)
        if status_callback:
            status_callback(f"Converting image: {file_name}")

        start_time = time.perf_counter()

        output_path = prepare_output_path(input_path, input_folder, output_folder, '.jpg')
        success = convert_image(input_path, output_path, quality, max_resolution)

        elapsed = time.perf_counter() - start_time
        cumulative_time += elapsed
        avg_time = cumulative_time / i
        remaining = (total_images - i) * avg_time

        if success:
            print_success(f"Successfully converted: {file_name}")
        else:
            failed_count += 1

        if detail_progress_callback:
            detail_progress_callback(i / total_images)

        if progress_callback:
            progress_callback(i / total_images)

        if stats_callback:
            eta_str = _format_eta(remaining)
            stats_callback(f"{i}/{total_images} | {eta_str}")

    success_count = total_images - failed_count

    if stats_callback:
        stats_callback("")

    summary = f"Converted {success_count}/{total_images} images."
    if failed_count > 0:
        summary += f" ({failed_count} failed)"
    if status_callback:
        status_callback(summary)
    print_success(summary)

    return success_count, failed_count