"""Tests for get_parent_folder_name utility."""
import os
import sys
import pytest

sys.path.insert(0, os.path.join(os.path.dirname(__file__), '..', 'src'))
from file_utils import get_parent_folder_name


def test_returns_first_level_subfolder():
    input_folder = r"C:\input"
    file_path = r"C:\input\AlbumA\photo.jpg"
    assert get_parent_folder_name(file_path, input_folder) == "AlbumA"


def test_returns_first_segment_for_deeply_nested_file():
    input_folder = r"C:\input"
    file_path = r"C:\input\AlbumB\sub\deep\photo.jpg"
    assert get_parent_folder_name(file_path, input_folder) == "AlbumB"


def test_returns_filename_when_file_is_directly_in_input_folder():
    input_folder = r"C:\input"
    file_path = r"C:\input\photo.jpg"
    assert get_parent_folder_name(file_path, input_folder) == "photo.jpg"


def test_handles_unicode_folder_names():
    input_folder = r"C:\input"
    file_path = r"C:\input\小丁 (Xiao Ding) - Album\video.mp4"
    assert get_parent_folder_name(file_path, input_folder) == "小丁 (Xiao Ding) - Album"
