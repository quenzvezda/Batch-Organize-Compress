use crate::{
    archive::{self, Found},
    model::{Job, Kind, Session, media_kind},
    paths, planner,
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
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
        match media_kind(path) {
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
            _ => {}
        }
    }
    let mut archives = Vec::new();
    for parent in archive_parents {
        archives.extend(archive::discover(&parent)?);
    }
    inventory.archive_sets = archives.len();
    Ok((inventory, archives))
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

/// Use a link when possible and a flushed, no-replace copy across drives or shares.
fn copy_original(source: &Path, target: &Path) -> Result<()> {
    if fs::hard_link(source, target).is_ok() {
        return Ok(());
    }
    missing(target)?;
    let mut source = fs::File::open(source)?;
    let mut temp =
        tempfile::NamedTempFile::new_in(target.parent().context("Missing archive folder")?)?;
    io::copy(&mut source, &mut temp)?;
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
            copy_original(source, &temp)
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
