# Pipeline fixtures

The JSON files record the output of the former Python implementation at commit
79fc7e3. Each case maps a destination path to the original file's relative path
(its test contents), or to null for a directory. Tests use these recorded trees
to check the Rust planner and copy pipeline, including the original sort and
numbering behavior, without importing the retired application.

`photos.zip` and `moon.tar.gz` hold synthetic files whose contents are their
paths within the archive. The latter is copied to the input as `月.tar.gz` to
exercise Unicode archive names.
