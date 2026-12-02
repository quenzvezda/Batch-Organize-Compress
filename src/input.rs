use crate::{
    archive::{self, Found},
    model::{Job, Kind, Session, detected_media_kind, is_system_file},
    paths, planner,
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};
use walkdir::WalkDir;

#[derive(Debug, Clone)]
pub struct Inventory {
    pub input: PathBuf,
    pub top_level_folders: usize,
    pub images: usize,
    pub videos: usize,
    pub image_bytes: u64,
    pub video_bytes: u64,
    pub archive_sets: usize,
    pub entries: Vec<PathBuf>,
    /// Files a converting batch leaves out, relative to Input: neither media, nor archive
    /// volumes, nor system files (`model::SYSTEM_FILES`). A copy-only batch copies them.
    pub others: Vec<PathBuf>,
    pub other_bytes: u64,
}

/// Inventory is deliberately independent of output, conversion tools, and checkpoints.
pub fn scan(input: &Path) -> Result<(Inventory, Vec<Found>)> {
    let input = paths::input_folder(input)?;
    let mut inventory = Inventory {
        input: input.clone(),
        top_level_folders: 0,
        images: 0,
        videos: 0,
        image_bytes: 0,
        video_bytes: 0,
        archive_sets: 0,
        entries: Vec::new(),
        others: Vec::new(),
        other_bytes: 0,
    };
    let mut archive_parents = BTreeSet::new();
    for entry in WalkDir::new(&input).follow_links(false).sort_by_file_name() {
        let entry = entry.context("Cannot scan Input")?;
        if entry.depth() == 1 && entry.file_type().is_dir() {
            inventory.top_level_folders += 1;
        }
        if entry.depth() > 0 && (entry.file_type().is_file() || entry.file_type().is_dir()) {
            inventory
                .entries
                .push(entry.path().strip_prefix(&input)?.to_owned());
        }
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        match detected_media_kind(path) {
            Some(Kind::Image) => {
                inventory.images += 1;
                inventory.image_bytes += entry.metadata()?.len();
            }
            Some(Kind::Video) => {
                inventory.videos += 1;
                inventory.video_bytes += entry.metadata()?.len();
            }
            _ if archive::format_of(path).is_some() || archive::later_volume(path).is_some() => {
                archive_parents.insert(path.parent().context("Missing archive parent")?.to_owned());
            }
            _ if is_system_file(path) => {}
            _ => {
                inventory.others.push(path.strip_prefix(&input)?.to_owned());
                inventory.other_bytes += entry.metadata()?.len();
            }
        }
    }
    let mut archives = Vec::new();
    for parent in archive_parents {
        archives.extend(archive::discover(&parent)?);
    }
    inventory.archive_sets = archives.len();
    Ok((inventory, archives))
}

/// The extensions of `paths` by count, most common first, e.g. `webp ×20, pdf ×5, txt ×1`.
/// Past `shown` types the rest is summed up as `and N more types`.
pub fn extension_counts(paths: &[PathBuf], shown: usize) -> String {
    let mut counts = std::collections::BTreeMap::<String, usize>::new();
    for path in paths {
        let ext = path.extension().map_or_else(
            || "no extension".into(),
            |e| e.to_string_lossy().to_lowercase(),
        );
        *counts.entry(ext).or_default() += 1;
    }
    let mut counts: Vec<_> = counts.into_iter().collect();
    counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut text = counts
        .iter()
        .take(shown)
        .map(|(ext, n)| format!("{ext} ×{n}"))
        .collect::<Vec<_>>()
        .join(", ");
    match counts.len().saturating_sub(shown) {
        0 => {}
        1 => text.push_str(" and 1 more type"),
        n => text.push_str(&format!(" and {n} more types")),
    }
    text
}

/// Files to move from Input to the same relative path below Archived originals
/// (`Input/A/notes.txt` → `Archived originals/A/notes.txt`), as extraction does with archive
/// volumes. `mover::Mover` moves them, one `move_other` each.
#[derive(Debug, Clone)]
pub struct Moves {
    /// The canonical Input folder.
    pub input: PathBuf,
    /// Archived originals, checked to be apart from Input and Output.
    pub archived: PathBuf,
    /// Relative to both, in the order they are moved.
    pub files: Vec<PathBuf>,
}

/// The moves of `files` (relative to the canonical `input`) to below `archived`. Archived
/// originals is checked first (`paths::inspect_archived_originals`; `output` may be empty), so
/// nothing moves when it lies inside Input or Output. A path that is not plainly relative
/// (`..`, a root) is refused, since a checkpoint can be edited by hand.
pub fn moves_to_archived(
    input: &Path,
    archived: &Path,
    output: &Path,
    files: Vec<PathBuf>,
) -> Result<Moves> {
    let archived = paths::inspect_archived_originals(archived, input, output)?;
    for file in &files {
        ensure!(
            file.components().next().is_some()
                && file.components().all(|c| matches!(c, Component::Normal(_))),
            "Not a file below Input: {}",
            paths::display(file)
        );
    }
    Ok(Moves {
        input: input.to_owned(),
        archived,
        files,
    })
}

/// The files a converting batch leaves out (`Inventory::others`, scanned again here), to move
/// to Archived originals.
pub fn others_to_archive(input: &Path, archived: &Path) -> Result<Moves> {
    let (inventory, _) = scan(input)?;
    moves_to_archived(&inventory.input, archived, Path::new(""), inventory.others)
}

/// Move one file to `target` without replacing anything there. On one volume a move is a
/// rename; across volumes the file is copied, flushed and compared before the source is
/// deleted, so an interruption leaves it in one place or the other, never lost. `copied`
/// counts the bytes of such a copy as they are written (a rename adds nothing).
pub(crate) fn move_other(source: &Path, target: &Path, copied: &AtomicU64) -> Result<()> {
    let parent = target.parent().context("Missing target folder")?;
    fs::create_dir_all(parent)?;
    missing(target)?;
    let before = planner::fingerprint(source)?;
    match rename_new(source, target) {
        Ok(()) => return Ok(()),
        // ERROR_NOT_SAME_DEVICE: Archived originals is on another drive or share.
        Err(error) if error.raw_os_error() == Some(17) => {}
        Err(error) => return Err(error.into()),
    }
    copy_original(source, target, Some(copied))?;
    ensure!(
        planner::fingerprint(target)?.0 == before.0 && planner::fingerprint(source)? == before,
        "The file changed while it was being moved"
    );
    fs::remove_file(source).context("Copied, but cannot remove the file from Input")
}

pub fn default_archived_originals(input: &Path) -> PathBuf {
    input
        .parent()
        .filter(|parent| parent.is_absolute())
        .map_or_else(PathBuf::new, |parent| parent.join("archived-originals"))
}

pub(crate) type Fingerprint = (u64, u128);

pub(crate) fn original_fingerprints(job: &Job) -> Result<Vec<Fingerprint>> {
    std::iter::once(&job.input)
        .chain(&job.volumes)
        .map(|path| {
            ensure!(
                fs::symlink_metadata(path)?.is_file(),
                "Archive volume is no longer a regular file: {}",
                paths::display(path)
            );
            planner::fingerprint(path)
        })
        .collect()
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Volume {
    source: Fingerprint,
    archived: Fingerprint,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Receipt {
    // Path component of a private temporary folder on the archive destination volume.
    directory: std::ffi::OsString,
    volumes: Vec<Volume>,
}

fn receipt_path(staging: &Path) -> PathBuf {
    staging
        .parent()
        .expect("Archive staging has a workspace parent")
        .parent()
        .expect("Archive staging has a workspace")
        .join("converted")
        .join(staging.file_name().expect("Archive staging has a name"))
        .with_extension("archived.json")
}

fn held_volumes(staging: &Path) -> PathBuf {
    receipt_path(staging).with_extension("originals")
}

pub fn has_receipt(staging: &Path) -> Result<bool> {
    receipt_path(staging).try_exists().map_err(Into::into)
}

fn missing(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
        Ok(_) => anyhow::bail!("Destination already exists: {}", paths::display(path)),
    }
}

/// Move on the same volume without replacing anything at the destination.
#[cfg(windows)]
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

    let from: Vec<u16> = from.as_os_str().encode_wide().chain([0]).collect();
    let to: Vec<u16> = to.as_os_str().encode_wide().chain([0]).collect();
    // Both buffers are NUL-terminated and remain live for the call.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    if fs::symlink_metadata(to).is_ok() {
        return Err(io::Error::from(io::ErrorKind::AlreadyExists));
    }
    fs::rename(from, to)
}

/// Counts the bytes read through it, for the progress of a copy.
struct Counted<'a, R>(R, &'a AtomicU64);
impl<R: Read> Read for Counted<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let n = self.0.read(buffer)?;
        self.1.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

/// Use a link when possible and a flushed, no-replace copy across drives or shares. `copied`
/// counts the bytes copied so far.
fn copy_original(source: &Path, target: &Path, copied: Option<&AtomicU64>) -> Result<()> {
    if fs::hard_link(source, target).is_ok() {
        return Ok(());
    }
    missing(target)?;
    let source = fs::File::open(source)?;
    let mut temp =
        tempfile::NamedTempFile::new_in(target.parent().context("Missing archive folder")?)?;
    let unused = AtomicU64::new(0);
    let mut reader = Counted(&source, copied.unwrap_or(&unused));
    io::copy(&mut reader, &mut temp)?;
    if let Ok(modified) = source.metadata()?.modified() {
        temp.as_file().set_modified(modified)?;
    }
    temp.as_file().sync_all()?;
    temp.persist_noclobber(target)
        .map_err(|error| error.error)?;
    Ok(())
}

/// Commit a verified extraction. Save a receipt before publishing either destination, then
/// keep originals in Input until both destinations are complete. Publication can be resumed
/// from the receipt if the application closes between moves.
pub(crate) fn commit_archive(
    session: &Session,
    index: usize,
    before_extraction: Option<&[Fingerprint]>,
) -> Result<()> {
    let job = &session.jobs[index];
    let archived = &session
        .archive_setup
        .as_ref()
        .context("Missing archive setup")?
        .archived_originals;
    let source_parent = job.input.parent().context("Missing archive parent")?;
    let relative = source_parent.strip_prefix(&session.config.input)?;
    let target_parent = archived.join(relative);
    ensure!(
        session.config.input.canonicalize()? == session.config.input
            && source_parent.canonicalize()? == source_parent
            && archived.canonicalize()? == *archived,
        "Input or Archived originals changed since extraction started"
    );
    paths::check_folder(archived, &target_parent)?;
    fs::create_dir_all(&target_parent)?;
    ensure!(
        target_parent.canonicalize()? == target_parent,
        "Archived originals contains a linked folder at the destination"
    );
    let originals: Vec<_> = std::iter::once(&job.input).chain(&job.volumes).collect();
    let targets = originals
        .iter()
        .map(|path| {
            ensure!(
                path.parent() == Some(source_parent),
                "Archive volumes must share a folder"
            );
            Ok(target_parent.join(path.file_name().context("Missing volume name")?))
        })
        .collect::<Result<Vec<_>>>()?;
    let receipt = receipt_path(&job.staging);
    let Receipt { directory, volumes } = if receipt.try_exists()? {
        serde_json::from_reader(fs::File::open(&receipt)?)?
    } else {
        missing(&job.output)?;
        for path in &targets {
            missing(path)?;
        }
        let before_copy = original_fingerprints(job)?;
        ensure!(
            before_copy.first() == Some(&(job.source_size, job.source_modified))
                && before_extraction.is_none_or(|previous| previous == before_copy),
            "An archive volume changed while it was being extracted"
        );
        let staging = tempfile::Builder::new()
            .prefix(".batch-mover-")
            .tempdir_in(&target_parent)?;
        let directory = staging
            .path()
            .file_name()
            .context("Missing temporary archive folder")?
            .to_owned();
        let mut volumes = Vec::with_capacity(originals.len());
        for ((source, target), before) in originals.iter().zip(&targets).zip(before_copy) {
            let temp = staging
                .path()
                .join(target.file_name().context("Missing volume name")?);
            copy_original(source, &temp, None)
                .with_context(|| format!("Cannot archive {}", paths::display(source)))?;
            ensure!(
                planner::fingerprint(source)? == before,
                "Archive volume changed while being copied"
            );
            volumes.push(Volume {
                source: before,
                archived: planner::fingerprint(&temp)?,
            });
        }
        let record = Receipt { directory, volumes };
        let mut temp =
            tempfile::NamedTempFile::new_in(receipt.parent().context("Missing workspace")?)?;
        serde_json::to_writer(&mut temp, &record)?;
        temp.flush()?;
        temp.as_file().sync_all()?;
        temp.persist_noclobber(&receipt)
            .map_err(|error| error.error)?;
        let _ = staging.keep();
        record
    };

    ensure!(
        volumes.len() == originals.len(),
        "Archive receipt does not match the volume set"
    );
    let folder = Path::new(&directory);
    ensure!(
        folder.file_name() == Some(directory.as_os_str())
            && directory.to_string_lossy().starts_with(".batch-mover-"),
        "Invalid archive receipt folder"
    );
    let staging = target_parent.join(folder);
    if staging.try_exists()? {
        ensure!(
            staging.canonicalize()? == staging,
            "Temporary archive folder was replaced by a link"
        );
    }
    for (target, record) in targets.iter().zip(&volumes) {
        let staged = staging.join(target.file_name().context("Missing volume name")?);
        if staged.try_exists()? {
            ensure!(
                fs::symlink_metadata(&staged)?.is_file()
                    && planner::fingerprint(&staged)? == record.archived,
                "Temporary archive volume changed: {}",
                paths::display(&staged)
            );
            rename_new(&staged, target).with_context(|| {
                format!("Cannot publish archived volume {}", paths::display(target))
            })?;
        }
        ensure!(
            fs::symlink_metadata(target)?.is_file()
                && planner::fingerprint(target)? == record.archived,
            "Archived volume changed: {}",
            paths::display(target)
        );
    }
    if staging.try_exists()? {
        fs::remove_dir(&staging).context("Cannot remove the empty temporary archive folder")?;
    }
    if job.staging.try_exists()? {
        rename_new(&job.staging, &job.output).with_context(|| {
            format!(
                "Cannot publish extracted folder {}",
                paths::display(&job.output)
            )
        })?;
    }
    ensure!(
        job.output.canonicalize()? == job.output && job.output.is_dir(),
        "The extracted folder changed before archiving completed"
    );

    let held = held_volumes(&job.staging);
    fs::create_dir_all(&held)?;
    let mut moves = Vec::new();
    for (source, record) in originals.iter().zip(volumes) {
        let held_path = held.join(source.file_name().context("Missing volume name")?);
        if held_path.try_exists()? {
            ensure!(
                !source.try_exists()? && planner::fingerprint(&held_path)? == record.source,
                "The input volume changed during an interrupted move: {}",
                paths::display(source)
            );
        } else {
            ensure!(
                fs::symlink_metadata(source)?.is_file()
                    && planner::fingerprint(source)? == record.source,
                "Input volume changed: {}",
                paths::display(source)
            );
            moves.push((*source, held_path));
        }
    }
    for (index, (source, held_path)) in moves.iter().enumerate() {
        if let Err(error) = rename_new(source, held_path) {
            for (source, held_path) in moves[..index].iter().rev() {
                rename_new(held_path, source).with_context(|| {
                    format!("Cannot restore input volume {}", paths::display(source))
                })?;
            }
            return Err(error)
                .with_context(|| format!("Cannot move input volume {}", paths::display(source)));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, bytes: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    #[test]
    fn scan_lists_the_files_a_converting_batch_leaves_out() {
        let root = tempfile::tempdir().unwrap();
        let input = root.path().join("in");
        write(&input.join("A/photo.jpg"), b"jpg");
        write(&input.join("A/clip.webm"), b"webm");
        write(&input.join("A/notes.txt"), b"notes");
        write(&input.join("A/Thumbs.db"), b"db");
        write(&input.join("B/scan.PDF"), b"pdf!");
        write(&input.join("B/raw.heic"), b"heic");
        write(&input.join("set.zip"), b"PK");
        // TypeScript is not a video; an MPEG transport stream with the same extension is.
        write(&input.join("B/app.ts"), b"let x = 1;");
        let mut stream = vec![0u8; 188 * 2];
        (stream[0], stream[188]) = (0x47, 0x47);
        write(&input.join("B/clip.ts"), &stream);
        let (inventory, _) = scan(&input).unwrap();
        let others: Vec<_> = inventory
            .others
            .iter()
            .map(|p| display_relative(p))
            .collect();
        assert_eq!(
            others,
            ["A/notes.txt", "B/app.ts", "B/raw.heic", "B/scan.PDF"]
        );
        assert_eq!(inventory.other_bytes, 23);
        assert_eq!(inventory.videos, 2);
        assert_eq!(
            extension_counts(&inventory.others, 5),
            "heic ×1, pdf ×1, ts ×1, txt ×1"
        );
    }

    #[test]
    fn extension_counts_orders_by_count_and_sums_up_the_rest() {
        let paths: Vec<PathBuf> = ["a.webp", "b.WEBP", "c.pdf", "README", "d.txt", "e.heic"]
            .into_iter()
            .map(PathBuf::from)
            .collect();
        assert_eq!(
            extension_counts(&paths, 2),
            "webp ×2, heic ×1 and 3 more types"
        );
        assert_eq!(
            extension_counts(&paths[..4], 9),
            "webp ×2, no extension ×1, pdf ×1"
        );
    }

    #[test]
    fn others_go_to_the_same_relative_path_below_archived_originals() {
        let root = tempfile::tempdir().unwrap();
        let (input, archived) = (root.path().join("in"), root.path().join("archived"));
        write(&input.join("A/notes.txt"), b"notes");
        write(&input.join("A/photo.jpg"), b"jpg");
        write(&input.join("B/sub/scan.pdf"), b"pdf");
        let moves = others_to_archive(&input, &archived).unwrap();
        assert_eq!(moves.input, input.canonicalize().unwrap());
        assert!(moves.archived.is_absolute());
        let files: Vec<_> = moves.files.iter().map(|p| display_relative(p)).collect();
        assert_eq!(
            files,
            ["A/notes.txt", "B/sub/scan.pdf"],
            "media stays in Input"
        );
        // Archived originals inside Input or Output is refused before anything moves.
        assert!(others_to_archive(&input, &input.join("A")).is_err());
        let output = root.path().join("out");
        fs::create_dir_all(&output).unwrap();
        let output = output.canonicalize().unwrap();
        assert!(moves_to_archived(&moves.input, &output.join("x"), &output, Vec::new()).is_err());
        // A path out of Input, as a hand-edited checkpoint could hold, is refused.
        for bad in ["../escape.txt", ""] {
            assert!(
                moves_to_archived(&moves.input, &archived, Path::new(""), vec![bad.into()])
                    .is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn move_other_never_replaces_and_counts_nothing_for_a_rename() {
        let root = tempfile::tempdir().unwrap();
        write(&root.path().join("in/a.txt"), b"new");
        write(&root.path().join("out/a.txt"), b"old");
        write(&root.path().join("in/b.txt"), b"bee");
        let copied = AtomicU64::new(0);
        let error = move_other(
            &root.path().join("in/a.txt"),
            &root.path().join("out/a.txt"),
            &copied,
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("already exists"), "{error:#}");
        assert_eq!(fs::read(root.path().join("out/a.txt")).unwrap(), b"old");
        assert_eq!(fs::read(root.path().join("in/a.txt")).unwrap(), b"new");
        move_other(
            &root.path().join("in/b.txt"),
            &root.path().join("out/sub/b.txt"),
            &copied,
        )
        .unwrap();
        assert_eq!(fs::read(root.path().join("out/sub/b.txt")).unwrap(), b"bee");
        assert!(!root.path().join("in/b.txt").exists());
        assert_eq!(copied.load(Ordering::Relaxed), 0, "one volume: a rename");
    }

    #[test]
    fn a_counted_copy_reports_its_bytes() {
        let root = tempfile::tempdir().unwrap();
        write(&root.path().join("a.bin"), &[7u8; 3000]);
        let copied = AtomicU64::new(0);
        let source = fs::File::open(root.path().join("a.bin")).unwrap();
        let mut sink = Vec::new();
        io::copy(&mut Counted(&source, &copied), &mut sink).unwrap();
        assert_eq!((sink.len(), copied.load(Ordering::Relaxed)), (3000, 3000));
    }

    fn display_relative(path: &Path) -> String {
        path.to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/")
    }
}
