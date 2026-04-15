import os
import logging
from datetime import datetime

LOG_DIR = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "logs")
os.makedirs(LOG_DIR, exist_ok=True)

logger = logging.getLogger("AppLog")
logger.setLevel(logging.INFO)
logger.propagate = False

_formatter = logging.Formatter(
    '%(asctime)s [%(levelname)s] %(message)s',
    datefmt='%Y-%m-%d %H:%M:%S'
)

_current_log_file = None


def setup_run_log(run_id=None):
    """Create a per-run log file. Returns the log file path."""
    global _current_log_file
    if run_id is None:
        run_id = datetime.now().strftime("%Y-%m-%d_%H-%M-%S")

    run_log_file = os.path.join(LOG_DIR, f"batch_{run_id}.log")

    for handler in logger.handlers[:]:
        logger.removeHandler(handler)
        handler.close()

    file_handler = logging.FileHandler(run_log_file, encoding='utf-8')
    file_handler.setLevel(logging.INFO)
    file_handler.setFormatter(_formatter)
    logger.addHandler(file_handler)

    _current_log_file = run_log_file
    return run_log_file


def get_current_log_file():
    return _current_log_file


def print_header(title):
    logger.info(f"=== {title} ===")


def print_step(step_idx, total_steps, title):
    logger.info(f"Step {step_idx}/{total_steps}: {title}")


def print_success(message):
    logger.info(f"[SUCCESS] {message}")


def print_warning(message):
    logger.warning(f"[WARNING] {message}")


def print_error(message):
    logger.error(f"[ERROR] {message}")


def print_summary(img_success, img_failed, vid_success, vid_failed, elapsed_str, input_size=None, output_size=None, saved_size=None):
    """Log a comprehensive batch summary."""
    logger.info("=" * 50)
    logger.info("BATCH SUMMARY")
    logger.info(f"  Images: {img_success} converted, {img_failed} failed")
    logger.info(f"  Videos: {vid_success} converted, {vid_failed} failed")
    total_success = img_success + vid_success
    total_failed = img_failed + vid_failed
    logger.info(f"  Total:  {total_success} converted, {total_failed} failed")
    if input_size is not None and output_size is not None:
        logger.info(f"  Size:   {input_size} -> {output_size}")
    if saved_size is not None:
        logger.info(f"  Saved:  {saved_size}")
    logger.info(f"  Time:   {elapsed_str}")
    logger.info("=" * 50)
