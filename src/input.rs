use crate::{
    archive::{self, Found},
    model::{Job, Kind, Session, detected_media_kind, is_system_file},
    paths, planner,
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{BTreeSet, HashSet},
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
    /// The folders and files below Input, relative to it, in walk order: each folder before
    /// its contents, names sorted within a folder. Links are left out.
    pub entries: Vec<PathBuf>,
    /// What each of `entries` is (same index).
    pub kinds: Vec<EntryKind>,
    /// The size in bytes of each of `entries` (same index); 0 for a folder.
    pub sizes: Vec<u64>,
    /// Files a converting batch leaves out, relative to Input: neither media, nor archive
    /// volumes, nor system files (`model::SYSTEM_FILES`). A copy-only batch copies them.
    pub others: Vec<PathBuf>,
    pub other_bytes: u64,
    /// The archive sets found (`archive::discover` of each folder holding a volume), so the
    /// inventory can list one by its first volume (`Command::ListArchives`).
    pub archives: Vec<Found>,
}

/// What an inventory entry is, for the Input inventory's tree and icons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    Folder,
    Image,
    Video,
    /// A volume of an archive set, the first or a later one.
    Archive,
    /// Any other file, system files included.
    Other,
}

impl EntryKind {
    /// The kind of a file by its name alone, for a list that only shows it: unlike the scan,
    /// no content is read, so a TypeScript `.ts` file counts as a video here.
    pub fn of_file_name(path: &Path) -> Self {
        match crate::model::media_kind(path) {
            Some(Kind::Image) => Self::Image,
            Some(Kind::Video) => Self::Video,
            _ if is_archive_volume(path) => Self::Archive,
            _ => Self::Other,
        }
    }
}

/// A file named like an archive or a later volume of a set.
fn is_archive_volume(path: &Path) -> bool {
    archive::format_of(path).is_some() || archive::later_volume(path).is_some()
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
        kinds: Vec::new(),
        sizes: Vec::new(),
        others: Vec::new(),
        other_bytes: 0,
        archives: Vec::new(),
    };
    let mut archive_parents = BTreeSet::new();
    for entry in WalkDir::new(&input).follow_links(false).sort_by_file_name() {
        let entry = entry.context("Cannot scan Input")?;
        if entry.depth() == 1 && entry.file_type().is_dir() {
            inventory.top_level_folders += 1;
        }
        let file_type = entry.file_type();
        if entry.depth() == 0 || !(file_type.is_file() || file_type.is_dir()) {
            continue;
        }
        let path = entry.path();
        let relative = path.strip_prefix(&input)?.to_owned();
        if file_type.is_dir() {
            inventory.entries.push(relative);
            inventory.kinds.push(EntryKind::Folder);
            inventory.sizes.push(0);
            continue;
        }
        // Read with the directory listing on Windows, so free for every file.
        let bytes = entry.metadata()?.len();
        let kind = match detected_media_kind(path) {
            Some(Kind::Image) => {
                inventory.images += 1;
                inventory.image_bytes += bytes;
                EntryKind::Image
            }
            Some(Kind::Video) => {
                inventory.videos += 1;
                inventory.video_bytes += bytes;
                EntryKind::Video
            }
            _ if is_archive_volume(path) => {
                archive_parents.insert(path.parent().context("Missing archive parent")?.to_owned());
                EntryKind::Archive
            }
            _ if is_system_file(path) => EntryKind::Other,
            _ => {
                inventory.others.push(relative.clone());
                inventory.other_bytes += bytes;
                EntryKind::Other
            }
        };
        inventory.entries.push(relative);
        inventory.kinds.push(kind);
        inventory.sizes.push(bytes);
    }
    let mut archives = Vec::new();
    for parent in archive_parents {
        archives.extend(archive::discover(&parent)?);
    }
    inventory.archive_sets = archives.len();
    inventory.archives = archives.clone();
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

/// What moving the files and folders dropped on the window into Input would do
/// (`Command::InspectDrop`), counted before the confirmation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DropInspection {
    /// The files that would move (a dropped file counts itself), their bytes, and the folders
    /// (a dropped folder and every folder below it).
    pub files: usize,
    pub bytes: u64,
    pub folders: usize,
    /// An item that would move is on another drive or share than Input, so its files are
    /// copied, verified and deleted one by one instead of renamed.
    pub cross_volume: bool,
    /// Items whose name Input already holds, or an item dropped before them took: skipped
    /// whole, as `Move to Archived originals` skips a file whose target exists.
    pub collisions: Vec<PathBuf>,
    /// Items that cannot move into Input, with why.
    pub rejected: Vec<(PathBuf, String)>,
}

/// One dropped item, as `check_drop` finds it.
pub(crate) enum Dropped {
    /// It can move from `source` (canonical) to `target`, Input joined with its name.
    Move {
        source: PathBuf,
        target: PathBuf,
        cross_volume: bool,
    },
    /// Input already holds `target`, or an item before it took that name.
    Collision(PathBuf),
    Rejected(String),
}

/// Why a link or junction is left where it is: following it could move files that live
/// elsewhere, and a copy of the link itself is not what was dropped.
pub const DROP_LINK: &str = "A link or junction, not a file or folder: not moved";

/// Check one dropped item against the canonical `input`: it still exists, is a plain file or
/// folder, is neither Input nor inside it nor around it (a folder cannot move into itself),
/// and its name is free in Input. `names` holds the names taken by the items before it, in
/// lowercase as Windows names ignore case. Checked when the drop is inspected and again when
/// the move reaches the item, since Explorer may change it in between.
pub(crate) fn check_drop(item: &Path, input: &Path, names: &mut HashSet<String>) -> Dropped {
    let kind = match fs::symlink_metadata(item) {
        Ok(metadata) => metadata.file_type(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Dropped::Rejected("It no longer exists".into());
        }
        Err(error) => return Dropped::Rejected(format!("Cannot read it: {error}")),
    };
    // A junction is a link here too (`is_symlink` covers every name-surrogate reparse point).
    if kind.is_symlink() || !(kind.is_file() || kind.is_dir()) {
        return Dropped::Rejected(DROP_LINK.into());
    }
    let source = match item.canonicalize() {
        Ok(source) => source,
        Err(error) => return Dropped::Rejected(format!("Cannot read it: {error}")),
    };
    if source == input {
        return Dropped::Rejected("This is the Input folder itself".into());
    }
    if source.starts_with(input) {
        return Dropped::Rejected("It is already inside Input".into());
    }
    if input.starts_with(&source) {
        return Dropped::Rejected("It contains Input, and a folder cannot move into itself".into());
    }
    let Some(name) = source.file_name() else {
        return Dropped::Rejected("A drive or share cannot be moved".into());
    };
    let target = input.join(name);
    let taken = !names.insert(name.to_string_lossy().to_lowercase());
    // A target that cannot be read counts as taken: nothing is ever replaced.
    if taken
        || !matches!(fs::symlink_metadata(&target), Err(e) if e.kind() == io::ErrorKind::NotFound)
    {
        return Dropped::Collision(target);
    }
    Dropped::Move {
        cross_volume: volume(&source) != volume(input),
        source,
        target,
    }
}

/// The drive or share of a canonical path (its prefix), without case. A rename can only move
/// within one; a folder mounted inside a drive is another volume this cannot see, which the
/// rename then reports (`not_same_device`).
fn volume(path: &Path) -> Option<String> {
    match path.components().next()? {
        Component::Prefix(prefix) => Some(prefix.as_os_str().to_string_lossy().to_lowercase()),
        _ => None,
    }
}

/// The content of a dropped item, relative to the folder it was dropped from, so each path
/// starts with the item's name and is also its place in Input.
#[derive(Debug, Default)]
pub(crate) struct Walked {
    /// Files with their sizes; a dropped file is the only one.
    pub files: Vec<(PathBuf, u64)>,
    /// Folders, each before the ones inside it (a dropped folder first).
    pub folders: Vec<PathBuf>,
    /// Links and junctions inside a dropped folder: a rename of the folder moves them along,
    /// a move file by file leaves them (`DROP_LINK`).
    pub links: Vec<PathBuf>,
}

/// Walk a checked item (`Dropped::Move::source`) without following links.
pub(crate) fn walk_drop(source: &Path) -> Result<Walked> {
    let parent = source
        .parent()
        .context("A drive or share cannot be moved")?;
    let mut walked = Walked::default();
    for entry in WalkDir::new(source).follow_links(false).sort_by_file_name() {
        let entry = entry.with_context(|| format!("Cannot read {}", paths::display(source)))?;
        let relative = entry.path().strip_prefix(parent)?.to_owned();
        let kind = entry.file_type();
        if kind.is_dir() {
            walked.folders.push(relative);
        } else if kind.is_file() {
            walked.files.push((relative, entry.metadata()?.len()));
        } else {
            walked.links.push(relative);
        }
    }
    Ok(walked)
}

/// Inspect dropped `items` for a move into `input` (`DropInspection`). Fails only when Input
/// is not an existing folder; an item that cannot be read is rejected with the reason.
pub fn inspect_drop(items: &[PathBuf], input: &Path) -> Result<DropInspection> {
    let input = paths::input_folder(input)?;
    let mut names = HashSet::new();
    let mut found = DropInspection::default();
    for item in items {
        match check_drop(item, &input, &mut names) {
            Dropped::Rejected(why) => found.rejected.push((item.clone(), why)),
            Dropped::Collision(_) => found.collisions.push(item.clone()),
            Dropped::Move {
                source,
                cross_volume,
                ..
            } => match walk_drop(&source) {
                Ok(walked) => {
                    found.files += walked.files.len();
                    found.bytes += walked.files.iter().map(|(_, size)| size).sum::<u64>();
                    found.folders += walked.folders.len();
                    found.cross_volume |= cross_volume;
                }
                Err(error) => found.rejected.push((item.clone(), format!("{error:#}"))),
            },
        }
    }
    Ok(found)
}

/// Move one file to `target` without replacing anything there. On one volume a move is a
/// rename; across volumes the file is copied, flushed and compared before the source is
/// deleted, so an interruption leaves it in one place or the other, never lost. `copied`
/// counts the bytes of such a copy as they are written (a rename adds nothing).
pub(crate) fn move_other(source: &Path, target: &Path, copied: &AtomicU64) -> Result<()> {
    move_file(source, target, copied, false)
}

/// `move_other`, or with `across` the way it moves a file to another volume even on one
/// volume (no rename, no hard link), so tests cover that copy on a single drive.
pub(crate) fn move_file(
    source: &Path,
    target: &Path,
    copied: &AtomicU64,
    across: bool,
) -> Result<()> {
    let parent = target.parent().context("Missing target folder")?;
    fs::create_dir_all(parent)?;
    missing(target)?;
    let before = planner::fingerprint(source)?;
    if across {
        copy_bytes(source, target, Some(copied))?;
    } else {
        match rename_new(source, target) {
            Ok(()) => return Ok(()),
            // The target is on another drive or share.
            Err(error) if not_same_device(&error) => {}
            Err(error) => return Err(error.into()),
        }
        copy_original(source, target, Some(copied))?;
    }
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

/// ERROR_NOT_SAME_DEVICE (EXDEV elsewhere): a rename cannot reach the target's volume.
pub(crate) fn not_same_device(error: &io::Error) -> bool {
    error.raw_os_error() == Some(if cfg!(windows) { 17 } else { 18 })
}

/// Move on the same volume without replacing anything at the destination. A folder moves
/// whole, with everything in it.
#[cfg(windows)]
pub(crate) fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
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
pub(crate) fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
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
    copy_bytes(source, target, copied)
}

/// The flushed, no-replace copy of `copy_original`, without trying a link first.
fn copy_bytes(source: &Path, target: &Path, copied: Option<&AtomicU64>) -> Result<()> {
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
        // Not `.heic`, which is an image in builds with the `heic` feature.
        write(&input.join("B/raw.dng"), b"dng!");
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
            ["A/notes.txt", "B/app.ts", "B/raw.dng", "B/scan.PDF"]
        );
        assert_eq!(inventory.other_bytes, 23);
        assert_eq!(inventory.videos, 2);
        assert_eq!(
            extension_counts(&inventory.others, 5),
            "dng ×1, pdf ×1, ts ×1, txt ×1"
        );
    }

    #[test]
    fn scan_records_the_kind_and_size_of_every_entry() {
        let root = tempfile::tempdir().unwrap();
        let input = root.path().join("in");
        write(&input.join("A/photo.jpg"), b"jpg!");
        write(&input.join("A/sub/clip.mp4"), b"mp4mp4");
        write(&input.join("A/Thumbs.db"), b"db");
        write(&input.join("set.part2.rar"), b"Rar!x");
        write(&input.join("notes.txt"), b"hello");
        fs::create_dir_all(input.join("Empty")).unwrap();
        let (inventory, _) = scan(&input).unwrap();
        let listed: Vec<_> = inventory
            .entries
            .iter()
            .zip(&inventory.kinds)
            .zip(&inventory.sizes)
            .map(|((path, kind), size)| (display_relative(path), *kind, *size))
            .collect();
        use EntryKind::*;
        assert_eq!(
            listed,
            [
                ("A".to_owned(), Folder, 0),
                ("A/Thumbs.db".to_owned(), Other, 2),
                ("A/photo.jpg".to_owned(), Image, 4),
                ("A/sub".to_owned(), Folder, 0),
                ("A/sub/clip.mp4".to_owned(), Video, 6),
                ("Empty".to_owned(), Folder, 0),
                ("notes.txt".to_owned(), Other, 5),
                ("set.part2.rar".to_owned(), Archive, 5),
            ]
        );
        assert_eq!(EntryKind::of_file_name(Path::new("x/app.ts")), Video);
        assert_eq!(EntryKind::of_file_name(Path::new("a.7z.002")), Archive);
        assert_eq!(EntryKind::of_file_name(Path::new("a.PNG")), Image);
        assert_eq!(EntryKind::of_file_name(Path::new("README")), Other);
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

    #[test]
    fn a_drop_is_counted_and_items_that_cannot_move_into_input_are_named() {
        let root = tempfile::tempdir().unwrap();
        let (input, drop) = (root.path().join("in"), root.path().join("drop"));
        write(&input.join("taken.jpg"), b"old");
        write(&input.join("A/inside.jpg"), b"in");
        write(&drop.join("loose.txt"), b"12345");
        write(&drop.join("Album/x.jpg"), b"xx");
        write(&drop.join("Album/sub/y.jpg"), b"yyy");
        fs::create_dir_all(drop.join("Album/empty")).unwrap();
        write(&drop.join("taken.jpg"), b"new");
        write(&drop.join("other/LOOSE.txt"), b"same name");
        let items: Vec<PathBuf> = [
            drop.join("loose.txt"),
            drop.join("Album"),
            drop.join("taken.jpg"),
            drop.join("other/LOOSE.txt"),
            input.join("A/inside.jpg"),
            input.clone(),
            root.path().to_owned(),
            drop.join("gone.txt"),
        ]
        .into();
        let found = inspect_drop(&items, &input).unwrap();
        assert_eq!(
            (found.files, found.bytes, found.folders, found.cross_volume),
            (3, 10, 3, false)
        );
        assert_eq!(found.collisions, [items[2].clone(), items[3].clone()]);
        let rejected: Vec<_> = found.rejected.iter().map(|(_, why)| why.as_str()).collect();
        assert_eq!(
            rejected,
            [
                "It is already inside Input",
                "This is the Input folder itself",
                "It contains Input, and a folder cannot move into itself",
                "It no longer exists"
            ]
        );
        assert!(
            inspect_drop(&items, &drop.join("loose.txt")).is_err(),
            "Input is a file"
        );
        let walked = walk_drop(&drop.join("Album").canonicalize().unwrap()).unwrap();
        let folders: Vec<_> = walked.folders.iter().map(|p| display_relative(p)).collect();
        assert_eq!(folders, ["Album", "Album/empty", "Album/sub"]);
        assert_eq!(walked.files[0], (PathBuf::from("Album/sub/y.jpg"), 3));
    }

    #[cfg(windows)]
    #[test]
    fn volumes_are_compared_by_drive_or_share() {
        assert_eq!(
            volume(Path::new(r"\\?\C:\a")),
            volume(Path::new(r"\\?\c:\b"))
        );
        assert_ne!(
            volume(Path::new(r"\\?\C:\a")),
            volume(Path::new(r"\\?\D:\a"))
        );
        assert_ne!(
            volume(Path::new(r"\\?\UNC\nas\photos\a")),
            volume(Path::new(r"\\?\UNC\nas\videos\a"))
        );
    }

    fn display_relative(path: &Path) -> String {
        path.to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/")
    }
}
