use crate::{
    archive,
    image_convert::{is_animated_gif, is_animated_webp},
    model::*,
    paths, workspace,
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};
use uuid::Uuid;
use walkdir::WalkDir;

pub fn fingerprint(path: &Path) -> Result<(u64, u128)> {
    let m = fs::metadata(path)?;
    Ok((
        m.len(),
        m.modified()?.duration_since(UNIX_EPOCH)?.as_nanos(),
    ))
}

/// Natural order as the legacy modules sort names with `natsort.natsorted` (its default
/// algorithm): runs of ASCII digits compare as numbers, all other text by code point,
/// case-sensitively and with whitespace significant, so `notes 2.txt` < `notes 10.txt` <
/// `notes.txt`. Names with equal keys, such as `a01` and `a1`, fall back to plain order.
/// Not mirrored: natsort's Unicode normalization (NFD) and non-ASCII digits.
pub fn natural(a: &str, b: &str) -> Ordering {
    let (mut left, mut right) = (chunks(a), chunks(b));
    loop {
        match (left.next(), right.next()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            // Both keys alternate text and number from a text chunk, so kinds always match.
            (Some((l, number)), Some((r, _))) => {
                let order = if number {
                    let (l, r) = (l.trim_start_matches('0'), r.trim_start_matches('0'));
                    l.len().cmp(&r.len()).then_with(|| l.cmp(r))
                } else {
                    l.cmp(r)
                };
                if order != Ordering::Equal {
                    return order;
                }
            }
        }
    }
}

/// natsort's key: text and digit runs alternating, starting with text (empty when the name
/// starts with a digit), e.g. `12a` -> `"", 12, "a"`. `true` marks a digit run.
fn chunks(text: &str) -> impl Iterator<Item = (&str, bool)> {
    let lead = text.starts_with(|c: char| c.is_ascii_digit());
    let mut rest = text;
    let runs = std::iter::from_fn(move || {
        let number = rest.chars().next()?.is_ascii_digit();
        let end = rest
            .find(|c: char| c.is_ascii_digit() != number)
            .unwrap_or(rest.len());
        let (run, tail) = rest.split_at(end);
        rest = tail;
        Some((run, number))
    });
    lead.then_some(("", false)).into_iter().chain(runs)
}

/// The extension as legacy `os.path.splitext` splits it, dot included: `.gz` for
/// `a.tar.gz`, empty for `README` and for names that only start with dots, like `.gitignore`.
fn suffix(name: &str) -> &str {
    match name.rfind('.') {
        Some(dot) if name[..dot].chars().any(|c| c != '.') => &name[dot..],
        _ => "",
    }
}

/// True for a `.gif` name, in any case.
fn is_gif(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("gif"))
}

/// True for a `.webp` name, in any case.
fn is_webp(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("webp"))
}

/// Plan a batch from `config`. With Auto-extract on and archives directly in the source,
/// only the archive jobs are planned (`Session::extracting`): their folder names are checked
/// now, and the files follow with `plan_files` once every archive is extracted or failed.
pub fn plan(mut config: Config) -> Result<Session> {
    config.sound.validate()?;
    config.shutdown.validate()?;
    if config.convert {
        ensure!((1..=100).contains(&config.quality), "Quality must be 1–100");
        ensure!(
            config.resolution.iter().all(|v| *v > 0),
            "Resolution must be positive"
        );
    }
    let review = paths::inspect(&config)?;
    config.input = review.input;
    config.output = review.output;
    if config.preset.is_file() {
        config.preset = config.preset.canonicalize()?;
    }
    let id = Uuid::new_v4();
    let temp = workspace::root(&config.output, id, 2);
    ensure!(
        !temp.starts_with(&config.input) && !config.input.starts_with(&temp),
        "Input cannot overlap the temporary workspace"
    );
    let found = if config.auto_extract {
        archive::discover(&config.input)?
    } else {
        Vec::new()
    };
    archive::check_names(&config.input, &found)?;
    let mut session = Session {
        version: 2,
        id,
        config,
        state: BatchState::Ready,
        jobs: Vec::new(),
        completion_notified: false,
        folders: Vec::new(),
        skipped: Vec::new(),
        extracting: !found.is_empty(),
        archive_setup: None,
    };
    for archive in &found {
        let job = archive_job(&session, archive)?;
        session.jobs.push(job);
    }
    if !session.extracting {
        plan_files(&session)?.apply(&mut session);
    }
    Ok(session)
}

pub fn plan_extraction(
    mut config: Config,
    mut setup: ArchiveSetup,
    review: paths::Review,
    found: &[archive::Found],
) -> Result<Session> {
    ensure!(
        !found.is_empty(),
        "Scan Input for archives before extracting."
    );
    setup.archived_originals = paths::inspect_archived_originals(
        &setup.archived_originals,
        &review.input,
        &review.output,
    )?;
    config.input = review.input;
    config.output = review.output;
    config.auto_extract = false;
    let mut session = Session {
        version: 2,
        id: Uuid::new_v4(),
        config,
        state: BatchState::Running,
        jobs: Vec::with_capacity(found.len()),
        completion_notified: false,
        folders: Vec::new(),
        skipped: Vec::new(),
        extracting: true,
        archive_setup: Some(setup),
    };
    let workspace = workspace::session_root(&session);
    let archived = &session.archive_setup.as_ref().unwrap().archived_originals;
    ensure!(
        [&session.config.input, &session.config.output, archived]
            .into_iter()
            .filter(|path| !path.as_os_str().is_empty())
            .all(|path| !workspace.starts_with(path) && !path.starts_with(&workspace)),
        "Input, Output and Archived originals cannot overlap the extraction workspace"
    );
    for group in found.chunk_by(|left, right| left.path.parent() == right.path.parent()) {
        archive::check_names(
            group[0].path.parent().context("Missing archive folder")?,
            group,
        )?;
        for archive in group {
            let job = archive_job(&session, archive)?;
            session.jobs.push(job);
        }
    }
    Ok(session)
}

/// The job that extracts one archive of the source root into the batch workspace.
fn archive_job(s: &Session, found: &archive::Found) -> Result<Job> {
    let id = Uuid::new_v4();
    let (source_size, source_modified) = fingerprint(&found.path)?;
    let missing = found
        .missing
        .as_ref()
        .map(|first| format!("The first volume {first} of this multi-volume archive is missing."));
    Ok(Job {
        id,
        input: found.path.clone(),
        output: if s.archive_setup.is_some() {
            found
                .path
                .parent()
                .context("Missing archive folder")?
                .join(&found.name)
        } else {
            s.config.output.join(&found.name)
        },
        staging: workspace::job_path(workspace::anchor(s), s.id, id, Kind::Archive, s.version),
        kind: Kind::Archive,
        state: match &missing {
            Some(message) => JobState::Failed(message.clone()),
            None => JobState::Pending,
        },
        source_size,
        source_modified,
        step: Step::Convert,
        creation_time: None,
        creation_tag: None,
        archive: None,
        failure: missing.map(|_| ArchiveFailure::Corrupt),
        volumes: found.volumes.clone(),
        attempts: 0,
        output_size: None,
    })
}

/// The file jobs, empty folders and skipped system files of a plan. `apply` puts them into
/// the session beside its archive jobs, replacing an earlier plan; `append` adds the group
/// of one archive extracted after the batch started.
#[derive(Debug)]
pub struct Planned {
    pub jobs: Vec<Job>,
    pub folders: Vec<PathBuf>,
    pub skipped: Vec<PathBuf>,
}
impl Planned {
    pub fn apply(self, s: &mut Session) {
        s.jobs.retain(|j| j.kind == Kind::Archive);
        s.jobs.extend(self.jobs);
        s.folders = self.folders;
        s.skipped = self.skipped;
        s.extracting = false;
    }
    pub fn append(self, s: &mut Session) {
        s.jobs.extend(self.jobs);
        s.folders.extend(self.folders);
        s.skipped.extend(self.skipped);
        s.skipped
            .sort_by(|a, b| natural(&a.to_string_lossy(), &b.to_string_lossy()));
    }
}

/// Plan every file: the source tree plus the folder of each extracted archive, which acts
/// as a first-level folder named after the archive, as legacy staged it. The archives in
/// the source root (with their other volumes) are never planned themselves, extracted or
/// not. Archives elsewhere, or with Auto-extract off, are ordinary files.
pub fn plan_files(s: &Session) -> Result<Planned> {
    // Each source: the folder to walk, its relative path in the plan, and its archive job.
    let mut sources = vec![(s.config.input.clone(), PathBuf::new(), None)];
    for job in s.archives().filter(|j| j.state == JobState::Completed) {
        let name = job.output.strip_prefix(&s.config.output)?.to_path_buf();
        sources.push((job.staging.clone(), name, Some(job.id)));
    }
    plan_sources(s, &sources, false)
}

/// Plan only the files of `archive`, extracted after the batch started (Retry failed), to
/// be appended to the session. Every one of them lands below `<output>/<folder>`, a
/// first-level name the scan reserved for this archive (no source entry or other archive
/// has it), and Re-organize and Rename number per first-level folder. So they get the
/// outputs a plan of the whole source would give them, and no other job's output or number
/// changes. They are still checked against the outputs of the session's other jobs and its
/// empty folders, and against everything in the output now, including files published since
/// the scan. An archive without files to plan gives an empty group.
pub fn plan_archive(s: &Session, archive: Uuid) -> Result<Planned> {
    let job = s
        .archives()
        .find(|j| j.id == archive && j.state == JobState::Completed)
        .context("The archive is not extracted")?;
    let name = job.output.strip_prefix(&s.config.output)?.to_path_buf();
    ensure!(
        name.components().count() == 1,
        "An archive's folder must be a first-level folder of the output"
    );
    plan_sources(s, &[(job.staging.clone(), name, Some(job.id))], true)
}

/// Plan the files of `sources`: each a folder to walk, its relative path in the plan, and its
/// archive job. A whole plan (`append` false) replaces the session's files and must find some
/// (or a failed archive, to show it); an appended group may be empty and must not collide
/// with the files and empty folders the session already has.
fn plan_sources(
    s: &Session,
    sources: &[(PathBuf, PathBuf, Option<Uuid>)],
    append: bool,
) -> Result<Planned> {
    let config = &s.config;
    let members: HashSet<&Path> = s
        .archives()
        .flat_map(|j| std::iter::once(&j.input).chain(&j.volumes))
        .map(PathBuf::as_path)
        .collect();
    // Input file, relative path, kind and archive job of every planned file.
    let mut files = Vec::new();
    // Every input folder below the root, relative to it. Only copy-only batches use them.
    let mut directories = Vec::new();
    // Files left out, relative to the input: system files of a copy, or every file that is
    // not media (system files aside) when converting.
    let mut skipped = Vec::new();
    for (root, prefix, archive) in sources {
        if archive.is_some() {
            directories.push(prefix.clone());
        }
        for entry in WalkDir::new(root).follow_links(false) {
            let entry = entry.context("Cannot scan an input folder")?;
            let relative = prefix.join(entry.path().strip_prefix(root)?);
            if entry.depth() > 0 && entry.file_type().is_dir() {
                directories.push(relative);
                continue;
            }
            if !entry.file_type().is_file()
                || (archive.is_none() && entry.depth() == 1 && members.contains(entry.path()))
            {
                continue;
            }
            // Convert Off copies every file, like the legacy `copytree`, except system files;
            // converting keeps media only, so system files are dropped there anyway.
            // `detected_media_kind`, not the extension alone: TypeScript `.ts` is no video.
            let kind = match detected_media_kind(entry.path()) {
                _ if !config.convert && is_system_file(entry.path()) => {
                    skipped.push(relative);
                    continue;
                }
                _ if !config.convert => Kind::Copy,
                // A JPEG would keep only the first frame of an animated GIF, so it is copied
                // unchanged and keeps its `.gif` (docs/gif-conversion.md). Only `.gif` names
                // are read; the converter refuses an animated GIF under another extension.
                Some(Kind::Image) if is_gif(entry.path()) && is_animated_gif(entry.path()) => {
                    Kind::Copy
                }
                // Likewise an animated WebP (its VP8X header says so).
                Some(Kind::Image) if is_webp(entry.path()) && is_animated_webp(entry.path()) => {
                    Kind::Copy
                }
                Some(kind) => kind,
                // Not media: left out of a converting batch, and reported (`Session::skipped`).
                None if is_system_file(entry.path()) => continue,
                None => {
                    skipped.push(relative);
                    continue;
                }
            };
            files.push((entry.into_path(), relative, kind, *archive));
        }
    }
    files.sort_by(|a, b| natural(&a.1.to_string_lossy(), &b.1.to_string_lossy()));
    skipped.sort_by(|a, b| natural(&a.to_string_lossy(), &b.to_string_lossy()));
    // A batch whose only result is a failed archive still gets a queue, to show it.
    let failed_archive = s.archives().any(|j| matches!(j.state, JobState::Failed(_)));
    ensure!(
        append || !files.is_empty() || failed_archive,
        match (config.convert, s.archives().next().is_some()) {
            (true, false) => "No supported images or videos found",
            (true, true) =>
                "No supported images or videos found in the source folder or its archives",
            (false, false) => "No files found in the source folder",
            (false, true) => "No files found in the source folder or its archives",
        }
    );
    if files.iter().any(|(_, _, k, _)| *k == Kind::Video) {
        ensure!(
            config.preset.is_file(),
            "Choose a HandBrake preset JSON for video jobs"
        );
    }
    // Compute the old conversion -> reorganize -> rename sequence without
    // moving input files or creating temporary intermediate rename collisions.
    let mut relative_paths = Vec::new();
    let mut converted_names = HashSet::new();
    for (_, relative, kind, _) in &files {
        let mut relative = relative.clone();
        match kind {
            // An image whose transparency is used becomes `.webp` once converted; only
            // decoding shows that (engine `set_output_extension`).
            Kind::Image => relative.set_extension("jpg"),
            Kind::Video => relative.set_extension("mp4"),
            Kind::Copy | Kind::Archive => true, // Published unchanged, with its own extension.
        };
        ensure!(
            converted_names.insert(relative.to_string_lossy().to_lowercase()),
            "{} filename collision: {}",
            if config.convert { "Conversion" } else { "Copy" },
            relative.display()
        );
        relative_paths.push(relative);
    }
    let folders = if config.convert {
        Vec::new() // Legacy conversion wrote only media files, so no folder stays empty.
    } else {
        empty_folders(&directories, &relative_paths, config.reorganize)
    };
    let mut order: Vec<usize> = (0..files.len()).collect();
    order.sort_by(|a, b| {
        natural(
            &relative_paths[*a].to_string_lossy(),
            &relative_paths[*b].to_string_lossy(),
        )
    });
    if config.reorganize {
        let mut counters = HashMap::new();
        for &index in &order {
            let relative = &relative_paths[index];
            let parts: Vec<_> = relative.components().collect();
            if parts.len() < 2 {
                continue;
            }
            let directory = relative
                .parent()
                .context("Missing media directory")?
                .to_path_buf();
            let counter = counters.entry(directory).or_insert(0usize);
            *counter += 1;
            let child = if parts.len() == 2 {
                ".".to_owned()
            } else {
                parts[1..parts.len() - 1]
                    .iter()
                    .map(|p| p.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("_")
            };
            let name = relative
                .file_name()
                .context("Missing file name")?
                .to_string_lossy();
            relative_paths[index] = PathBuf::from(parts[0].as_os_str())
                .join(format!("{child}_{counter}{}", suffix(&name)));
        }
    }
    if config.rename {
        order.sort_by(|a, b| {
            natural(
                &relative_paths[*a].to_string_lossy(),
                &relative_paths[*b].to_string_lossy(),
            )
        });
        let mut counters = HashMap::new();
        for &index in &order {
            let relative = &relative_paths[index];
            if relative.components().count() != 2 {
                continue;
            }
            let parent = relative.parent().context("Missing album")?.to_path_buf();
            let counter = counters.entry(parent.clone()).or_insert(0usize);
            *counter += 1;
            let name = parent
                .file_name()
                .context("Missing album name")?
                .to_string_lossy();
            let file = relative
                .file_name()
                .context("Missing file name")?
                .to_string_lossy();
            relative_paths[index] = parent.join(format!("{name} {counter}{}", suffix(&file)));
        }
    }
    let destinations: Vec<PathBuf> = relative_paths
        .iter()
        .map(|relative| config.output.join(relative))
        .collect();
    let folders: Vec<PathBuf> = folders.iter().map(|f| config.output.join(f)).collect();
    // The outputs the other groups of this session already use, when one group is appended.
    // A whole plan replaces them.
    let existing: Vec<&Path> = s
        .jobs
        .iter()
        .filter(|j| append && j.kind != Kind::Archive)
        .map(|j| j.output.as_path())
        .collect();
    let existing_folders: Vec<&Path> = s
        .folders
        .iter()
        .filter(|_| append)
        .map(PathBuf::as_path)
        .collect();
    check_plan(
        &config.output,
        &destinations,
        &folders,
        &existing,
        &existing_folders,
    )?;
    let mut jobs = Vec::new();
    for ((input, _, kind, archive), destination) in files.into_iter().zip(destinations) {
        paths::check_destination(&config.output, &destination)?;
        let job_id = Uuid::new_v4();
        let staging = workspace::job_path(&config.output, s.id, job_id, kind, s.version);
        let (source_size, source_modified) = fingerprint(&input)?;
        jobs.push(Job {
            id: job_id,
            input,
            output: destination,
            staging,
            kind,
            state: JobState::Pending,
            source_size,
            source_modified,
            step: Step::Convert,
            creation_time: None,
            creation_tag: None,
            archive,
            failure: None,
            volumes: Vec::new(),
            attempts: 0,
            output_size: None,
        });
    }
    for folder in &folders {
        paths::check_folder(&config.output, folder)?;
    }
    Ok(Planned {
        jobs,
        folders,
        skipped,
    })
}

/// Input folders that hold no planned file, so publishing files would not recreate them.
/// A folder holding only skipped system files counts as empty, so it is kept. Without
/// Re-organize, legacy `copytree` copied every such folder, at any depth; only the deepest
/// ones are listed, since creating them creates their parents. With Re-organize, legacy
/// `remove_empty_subfolders` deleted every child folder and kept the parent albums, so only
/// first-level folders without any file below them remain.
fn empty_folders(directories: &[PathBuf], files: &[PathBuf], reorganize: bool) -> Vec<PathBuf> {
    let mut occupied = HashSet::new();
    for path in files.iter().chain(directories) {
        occupied.extend(path.ancestors().skip(1).map(Path::to_path_buf));
    }
    directories
        .iter()
        .filter(|folder| {
            if reorganize {
                folder.components().count() == 1
                    && !files.iter().any(|file| file.starts_with(folder))
            } else {
                !occupied.contains(*folder)
            }
        })
        .cloned()
        .collect()
}

/// Reject a plan whose outputs collide with each other or with the `existing` outputs and
/// empty folders of the session's other jobs: two files with one name, or a file named like
/// a folder that another output or an empty folder needs. Names compare case-insensitively,
/// as Windows does.
fn check_plan(
    output: &Path,
    destinations: &[PathBuf],
    folders: &[PathBuf],
    existing: &[&Path],
    existing_folders: &[&Path],
) -> Result<()> {
    let mut files: HashSet<String> = existing
        .iter()
        .map(|e| e.to_string_lossy().to_lowercase())
        .collect();
    for destination in destinations {
        if !files.insert(destination.to_string_lossy().to_lowercase()) {
            bail!("Output name collision: {}.", destination.display());
        }
    }
    let parents = destinations
        .iter()
        .map(PathBuf::as_path)
        .chain(existing.iter().copied())
        .filter_map(Path::parent);
    let folders = folders
        .iter()
        .map(PathBuf::as_path)
        .chain(existing_folders.iter().copied());
    for folder in parents.chain(folders) {
        for path in folder.ancestors().take_while(|p| *p != output) {
            if files.contains(&path.to_string_lossy().to_lowercase()) {
                bail!(
                    "Output name collision: {} would be both a file and a folder.",
                    path.display()
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn config(root: &Path) -> Config {
        Config {
            input: root.join("in"),
            output: root.join("out"),
            handbrake: "HandBrakeCLI".into(),
            sevenzip: "7z".into(),
            vault: "unused-vault.json".into(),
            preset: "missing".into(),
            convert: true,
            quality: 85,
            resolution: [2000, 2000],
            auto_extract: false,
            reorganize: false,
            rename: false,
            keep_modified_time: false,
            sound: SoundSettings::silent(),
            shutdown: ShutdownSettings::default(),
            parallel: Parallel::default(),
        }
    }
    /// Write each file (with its relative path as content) and create each empty folder.
    fn tree(c: &Config, files: &[&str], empty: &[&str]) {
        for relative in files {
            let path = c.input.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, relative).unwrap();
        }
        for relative in empty {
            fs::create_dir_all(c.input.join(relative)).unwrap();
        }
    }
    fn outputs(s: &Session) -> Vec<String> {
        let relative = |p: &PathBuf| {
            p.strip_prefix(&s.config.output)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        };
        s.jobs.iter().map(|j| relative(&j.output)).collect()
    }
    fn folders(s: &Session) -> Vec<String> {
        let mut folders: Vec<_> = s
            .folders
            .iter()
            .map(|p| {
                p.strip_prefix(&s.config.output)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        folders.sort();
        folders
    }
    #[test]
    fn rejects_conversion_collisions_and_nested_output() {
        let root = tempfile::tempdir().unwrap();
        let mut c = config(root.path());
        fs::create_dir_all(&c.input).unwrap();
        fs::write(c.input.join("same.png"), b"x").unwrap();
        fs::write(c.input.join("same.jpg"), b"x").unwrap();
        assert!(
            plan(c.clone())
                .unwrap_err()
                .to_string()
                .contains("collision")
        );
        c.rename = true;
        assert!(plan(c.clone()).is_err()); // Rename cannot hide a conversion collision.
        c.convert = false;
        c.rename = false;
        assert_eq!(plan(c.clone()).unwrap().jobs.len(), 2); // Copies keep both names.
        c.output = c.input.join("out");
        assert!(plan(c).is_err());
    }
    #[test]
    fn natural_order_and_existing_outputs_are_checked() {
        let root = tempfile::tempdir().unwrap();
        let c = config(root.path());
        fs::create_dir_all(&c.input).unwrap();
        fs::write(c.input.join("10.png"), b"x").unwrap();
        fs::write(c.input.join("2.png"), b"x").unwrap();
        let s = plan(c.clone()).unwrap();
        assert!(s.jobs[0].input.ends_with("2.png"));
        fs::create_dir_all(&c.output).unwrap();
        fs::write(c.output.join("2.jpg"), b"existing").unwrap();
        assert!(plan(c).is_err());
    }
    #[test]
    fn natural_order_matches_natsort() {
        // The order `natsort.natsorted` 8.4 returns for these names.
        let expected = [
            ".hidden",
            "Album 2 3.txt",
            "Thumbs.db",
            "a01",
            "a1",
            "desktop.ini",
            "notes 2.txt",
            "notes 10.txt",
            "notes.txt",
            "readme",
            "女巫 2.bmp",
            "女巫 10.gif",
        ];
        let mut names = expected;
        names.reverse();
        names.sort_by(|a, b| natural(a, b));
        assert_eq!(names, expected);
        assert_eq!(natural("12a", "12"), Ordering::Greater);
        assert_eq!(natural("", "a"), Ordering::Less);
        assert_eq!(natural("007", "8"), Ordering::Less);
    }
    #[test]
    fn suffix_follows_python_splitext() {
        for (name, ext) in [
            ("a.tar.gz", ".gz"),
            ("README", ""),
            (".gitignore", ""),
            ("..a", ""),
            ("Thumbs.db", ".db"),
            ("photo.JPG", ".JPG"),
        ] {
            assert_eq!(suffix(name), ext, "{name}");
        }
    }
    #[test]
    fn convert_off_plans_every_file_unchanged_without_any_tool() {
        let root = tempfile::tempdir().unwrap();
        let mut c = Config {
            convert: false,
            handbrake: "".into(),
            sevenzip: "7z".into(),
            vault: "unused-vault.json".into(),
            preset: "".into(),
            quality: 0, // Not used when copying.
            ..config(root.path())
        };
        tree(
            &c,
            &[
                "clip.MOV",
                "Album/photo.png",
                "Album/notes.txt",
                "Album/README",
            ],
            &[],
        );
        let s = plan(c.clone()).unwrap();
        assert!(s.jobs.iter().all(|j| j.kind == Kind::Copy));
        assert_eq!(
            outputs(&s),
            [
                "Album/README",
                "Album/notes.txt",
                "Album/photo.png",
                "clip.MOV"
            ]
        );
        assert!(
            s.jobs
                .iter()
                .all(|j| j.staging.extension().unwrap() == "copy")
        );
        c.rename = true;
        let s = plan(c.clone()).unwrap();
        // Non-media files share the album counter, as legacy rename numbered them.
        assert_eq!(
            outputs(&s),
            [
                "Album/Album 1",
                "Album/Album 2.txt",
                "Album/Album 3.png",
                "clip.MOV"
            ]
        );
        c.convert = true;
        c.quality = 85;
        let error = plan(c).unwrap_err().to_string();
        assert!(error.contains("preset"), "{error}"); // Converting the video needs one.
    }
    #[test]
    fn convert_off_without_files_is_rejected() {
        let root = tempfile::tempdir().unwrap();
        let c = Config {
            convert: false,
            ..config(root.path())
        };
        tree(&c, &[], &["Empty"]);
        let error = plan(c).unwrap_err().to_string();
        assert!(error.contains("No files"), "{error}");
    }
    #[test]
    fn empty_folders_follow_the_legacy_copy_and_reorganize() {
        let root = tempfile::tempdir().unwrap();
        let mut c = Config {
            convert: false,
            ..config(root.path())
        };
        tree(
            &c,
            &["Album/a.txt", "Album/Child/b.png", "Text/c.txt"],
            &[
                "Album/Empty/Deeper",
                "Album/Child/Empty",
                "Empty album/Sub",
                "Root empty",
            ],
        );
        let s = plan(c.clone()).unwrap();
        assert_eq!(
            folders(&s),
            [
                "Album/Child/Empty",
                "Album/Empty/Deeper",
                "Empty album/Sub",
                "Root empty"
            ]
        );
        c.reorganize = true;
        let s = plan(c.clone()).unwrap();
        // Child folders are flattened away; parent albums stay even when empty.
        assert_eq!(folders(&s), ["Empty album", "Root empty"]);
        c.convert = true;
        fs::write(c.input.join("Album/d.png"), b"x").unwrap();
        assert!(plan(c).unwrap().folders.is_empty());
    }
    #[test]
    fn a_file_named_like_a_needed_folder_is_a_collision() {
        let root = tempfile::tempdir().unwrap();
        let c = Config {
            convert: false,
            rename: true,
            ..config(root.path())
        };
        // `notes` becomes `Album/Album 1`, the folder that keeps `x.txt`.
        tree(&c, &["Album/notes", "Album/Album 1/x.txt"], &[]);
        let error = plan(c).unwrap_err().to_string();
        assert!(error.contains("both a file and a folder"), "{error}");

        let root = tempfile::tempdir().unwrap();
        let c = Config {
            convert: false,
            ..config(root.path())
        };
        tree(&c, &["a.txt"], &["Empty"]);
        fs::create_dir_all(&c.output).unwrap();
        fs::write(c.output.join("Empty"), b"existing").unwrap();
        let error = plan(c.clone()).unwrap_err().to_string();
        assert!(error.contains("blocked by an existing file"), "{error}");
        fs::remove_file(c.output.join("Empty")).unwrap();
        fs::create_dir(c.output.join("Empty")).unwrap();
        assert_eq!(plan(c).unwrap().folders.len(), 1); // An existing folder is reused.
    }
    #[test]
    fn copies_leave_system_files_out_without_using_their_numbers() {
        let root = tempfile::tempdir().unwrap();
        let mut c = Config {
            convert: false,
            rename: true,
            ..config(root.path())
        };
        tree(
            &c,
            &[
                "ehthumbs.db",
                "Album/DESKTOP.INI",
                "Album/a.txt",
                "Album/Thumbs.db",
                "Album/b.png",
                "Album/Only cache/.DS_Store",
            ],
            &[],
        );
        let s = plan(c.clone()).unwrap();
        // Renamed as if the system files were not there: 1 and 2, not 2 and 4.
        assert_eq!(outputs(&s), ["Album/Album 1.txt", "Album/Album 2.png"]);
        let skipped: Vec<_> = s
            .skipped
            .iter()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .collect();
        assert_eq!(
            skipped,
            [
                "Album/DESKTOP.INI",
                "Album/Only cache/.DS_Store",
                "Album/Thumbs.db",
                "ehthumbs.db"
            ]
        );
        // A folder that held only system files is kept as an empty folder.
        assert_eq!(folders(&s), ["Album/Only cache"]);
        c.reorganize = true;
        let s = plan(c.clone()).unwrap();
        assert_eq!(outputs(&s), ["Album/Album 1.txt", "Album/Album 2.png"]);
        assert!(s.folders.is_empty());
        // Converting plans media only; the other files are reported as left out, system
        // files aside, since nobody expects those in the output.
        c.convert = true;
        let s = plan(c).unwrap();
        assert_eq!(outputs(&s), ["Album/Album 1.jpg"]);
        assert_eq!(s.skipped, [PathBuf::from("Album").join("a.txt")]);
    }
    #[test]
    fn reorganize_keeps_original_extensions_and_extensionless_names() {
        let root = tempfile::tempdir().unwrap();
        let c = Config {
            convert: false,
            reorganize: true,
            ..config(root.path())
        };
        tree(
            &c,
            &["Album/Sub/README", "Album/Sub/.gitignore", "Album/a.tar.gz"],
            &[],
        );
        let s = plan(c).unwrap();
        let mut planned = outputs(&s);
        planned.sort();
        assert_eq!(planned, ["Album/._1.gz", "Album/Sub_1", "Album/Sub_2"]);
    }
    #[test]
    fn animated_webps_are_copied_with_their_extension_while_still_ones_convert() {
        let root = tempfile::tempdir().unwrap();
        let c = config(root.path());
        let album = c.input.join("Album");
        fs::create_dir_all(&album).unwrap();
        // RIFF, WEBP, then a VP8X chunk whose flags byte says Animation (0x02) or not.
        let header = |flags: u8| {
            let mut bytes = b"RIFF".to_vec();
            bytes.extend_from_slice(&22u32.to_le_bytes());
            bytes.extend_from_slice(b"WEBPVP8X");
            bytes.extend_from_slice(&10u32.to_le_bytes());
            bytes.extend_from_slice(&[flags, 0, 0, 0, 1, 0, 0, 1, 0, 0]);
            bytes
        };
        fs::write(album.join("moving.WEBP"), header(0x12)).unwrap();
        fs::write(album.join("still.webp"), header(0x10)).unwrap();
        let s = plan(c).unwrap();
        let planned: Vec<_> = s.jobs.iter().map(|j| j.kind).zip(outputs(&s)).collect();
        assert_eq!(
            planned,
            [
                (Kind::Copy, "Album/moving.WEBP".into()),
                (Kind::Image, "Album/still.jpg".into())
            ]
        );
    }
    #[test]
    fn typescript_ts_files_are_left_out_while_transport_streams_convert() {
        let root = tempfile::tempdir().unwrap();
        let preset = root.path().join("preset.json");
        fs::write(&preset, "{}").unwrap();
        let c = Config {
            preset,
            ..config(root.path())
        };
        let album = c.input.join("Album");
        fs::create_dir_all(&album).unwrap();
        let mut stream = vec![0u8; 188 * 2];
        (stream[0], stream[188]) = (0x47, 0x47);
        fs::write(album.join("clip.ts"), &stream).unwrap();
        fs::write(album.join("app.TS"), b"export {};\n").unwrap();
        let s = plan(c.clone()).unwrap();
        let planned: Vec<_> = s.jobs.iter().map(|j| j.kind).zip(outputs(&s)).collect();
        assert_eq!(planned, [(Kind::Video, "Album/clip.mp4".into())]);
        assert_eq!(s.skipped, [PathBuf::from("Album").join("app.TS")]);
        // Convert Off copies both, whatever they hold.
        let s = plan(Config {
            convert: false,
            ..c
        })
        .unwrap();
        assert_eq!(s.jobs.len(), 2);
        assert!(s.jobs.iter().all(|j| j.kind == Kind::Copy));
    }
    #[test]
    fn animated_gifs_are_copied_with_their_extension_while_still_ones_convert() {
        let root = tempfile::tempdir().unwrap();
        let c = Config {
            rename: true,
            ..config(root.path())
        };
        let album = c.input.join("Album");
        fs::create_dir_all(&album).unwrap();
        let animated = crate::image_convert::test_gif(3);
        for (name, bytes) in [
            ("1 moving.gif", animated.clone()),
            ("1 moving.jpg", b"a photo".to_vec()),
            ("2 still.gif", crate::image_convert::test_gif(1)),
            ("3 LOUD.GIF", animated.clone()),
            // Only `.gif` names are read; the converter refuses this one with a clear error.
            ("4 renamed.png", animated.clone()),
            ("5 text.gif", b"not an image".to_vec()),
        ] {
            fs::write(album.join(name), bytes).unwrap();
        }
        let s = plan(c.clone()).unwrap();
        let planned: Vec<_> = s
            .jobs
            .iter()
            .map(|j| (filename(&j.input), j.kind))
            .zip(outputs(&s))
            .map(|((input, kind), output)| (input, kind, output))
            .collect();
        // The copy next to `1 moving.jpg` keeps `.gif`, so the two no longer collide, and
        // copies take Rename numbers like converted files.
        assert_eq!(
            planned,
            [
                (
                    "1 moving.gif".into(),
                    Kind::Copy,
                    "Album/Album 1.gif".into()
                ),
                (
                    "1 moving.jpg".into(),
                    Kind::Image,
                    "Album/Album 2.jpg".into()
                ),
                (
                    "2 still.gif".into(),
                    Kind::Image,
                    "Album/Album 3.jpg".into()
                ),
                ("3 LOUD.GIF".into(), Kind::Copy, "Album/Album 4.GIF".into()),
                (
                    "4 renamed.png".into(),
                    Kind::Image,
                    "Album/Album 5.jpg".into()
                ),
                ("5 text.gif".into(), Kind::Image, "Album/Album 6.jpg".into()),
            ]
        );
        // Convert Off copies everything anyway, without reading any file.
        let s = plan(Config {
            convert: false,
            ..c
        })
        .unwrap();
        assert!(s.jobs.iter().all(|j| j.kind == Kind::Copy));
    }
    /// Stand in for 7-Zip: write `files` into each archive's folder and mark it extracted.
    fn extract(s: &mut Session, contents: &[&[&str]]) {
        for (job, files) in s
            .jobs
            .iter_mut()
            .filter(|j| j.kind == Kind::Archive)
            .zip(contents)
        {
            for relative in *files {
                let path = job.staging.join(relative);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, relative).unwrap();
            }
            job.state = JobState::Completed;
        }
    }
    #[test]
    fn extracted_archives_become_first_level_folders() {
        let root = tempfile::tempdir().unwrap();
        let mut c = Config {
            convert: false,
            auto_extract: true,
            rename: true,
            ..config(root.path())
        };
        tree(
            &c,
            &[
                "album.zip",
                "root.png",
                "sub/inner.zip",
                "v.part1.rar",
                "v.part2.rar",
            ],
            &[],
        );
        let mut s = plan(c.clone()).unwrap();
        // Only the archives are planned until they are extracted.
        assert!(s.extracting);
        let archives: Vec<_> = s
            .jobs
            .iter()
            .map(|j| (j.kind, filename(&j.output)))
            .collect();
        assert_eq!(
            archives,
            [(Kind::Archive, "album".into()), (Kind::Archive, "v".into())]
        );
        assert!(s.jobs.iter().all(|j| j.state == JobState::Pending));
        assert_eq!(
            s.jobs[1].volumes,
            [c.input.canonicalize().unwrap().join("v.part2.rar")]
        );
        let workspace = workspace::root(&s.config.output, s.id, s.version);
        assert!(
            s.jobs
                .iter()
                .all(|j| j.staging.starts_with(workspace.join("extracted")))
        );
        extract(
            &mut s,
            &[
                &[
                    "photo 10.png",
                    "photo 2.png",
                    "Chapter/x.png",
                    "Thumbs.db",
                    "inner.7z",
                ],
                &["clip.mp4"],
            ],
        );
        plan_files(&s).unwrap().apply(&mut s);
        assert!(!s.extracting);
        let mut planned = outputs(&s)[2..].to_vec(); // After the two archive jobs.
        planned.sort();
        // The archive folders number like any parent; a nested archive is an ordinary file,
        // and the archives in the root are not planned, unlike the one in `sub`.
        assert_eq!(
            planned,
            [
                "album/Chapter/x.png",
                "album/album 1.7z",
                "album/album 2.png",
                "album/album 3.png",
                "root.png",
                "sub/sub 1.zip",
                "v/v 1.mp4"
            ]
        );
        let skipped: Vec<_> = s
            .skipped
            .iter()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .collect();
        assert_eq!(skipped, ["album/Thumbs.db"]);
        let from_album = s
            .jobs
            .iter()
            .filter(|j| j.archive == Some(s.jobs[0].id))
            .count();
        assert_eq!(from_album, 4);
        assert!(
            s.jobs
                .iter()
                .filter(|j| j.archive.is_some())
                .all(|j| j.input.starts_with(workspace.join("extracted")))
        );
        // A failed archive keeps its files out; the batch still gets a queue.
        s.jobs[1].state = JobState::Failed("fixture".into());
        plan_files(&s).unwrap().apply(&mut s);
        assert!(!outputs(&s).iter().any(|o| o.starts_with("v/")));
        // Auto-extract off: every archive is an ordinary file.
        c.auto_extract = false;
        let s = plan(c).unwrap();
        assert!(!s.extracting);
        let mut planned = outputs(&s);
        planned.sort();
        assert_eq!(
            planned,
            [
                "album.zip",
                "root.png",
                "sub/sub 1.zip",
                "v.part1.rar",
                "v.part2.rar"
            ]
        );
    }
    #[test]
    fn a_batch_of_failed_archives_still_plans_but_an_empty_one_does_not() {
        let root = tempfile::tempdir().unwrap();
        let c = Config {
            auto_extract: true,
            ..config(root.path())
        };
        tree(&c, &["only.zip", "notes.txt"], &[]);
        let mut s = plan(c).unwrap();
        s.jobs[0].state = JobState::Failed("encrypted".into());
        let planned = plan_files(&s).unwrap();
        assert!(planned.jobs.is_empty());
        // Extracted, but nothing to convert: refused like any empty source.
        extract(&mut s, &[&["readme.txt"]]);
        let error = plan_files(&s).unwrap_err().to_string();
        assert!(error.contains("or its archives"), "{error}");
    }
    #[test]
    fn archive_folder_collisions_refuse_the_scan_before_anything_is_created() {
        let root = tempfile::tempdir().unwrap();
        let c = Config {
            auto_extract: true,
            ..config(root.path())
        };
        tree(&c, &["a.zip", "A/photo.png"], &[]);
        let error = plan(c.clone()).unwrap_err();
        assert!(
            error.downcast_ref::<archive::Collision>().is_some(),
            "{error}"
        );
        assert!(!c.output.exists());
        assert!(!root.path().join(".batch-mover-temp").exists());
        // The same files are fine with Auto-extract off: `a.zip` is just a file then.
        let s = plan(Config {
            auto_extract: false,
            ..c
        })
        .unwrap();
        assert_eq!(s.jobs.len(), 1);
    }
    #[test]
    fn a_set_without_its_first_volume_fails_at_the_scan() {
        let root = tempfile::tempdir().unwrap();
        let c = Config {
            convert: false,
            auto_extract: true,
            ..config(root.path())
        };
        tree(&c, &["set.part2.rar", "set.part3.rar", "a.txt"], &[]);
        let mut s = plan(c).unwrap();
        assert_eq!(s.jobs.len(), 1);
        assert_eq!(s.jobs[0].failure, Some(ArchiveFailure::Corrupt));
        let JobState::Failed(error) = &s.jobs[0].state else {
            panic!("expected a failed archive")
        };
        assert!(error.contains("set.part1.rar"), "{error}");
        plan_files(&s).unwrap().apply(&mut s);
        // Neither volume is copied.
        assert_eq!(outputs(&s), ["set", "a.txt"]);
    }
    fn filename(path: &Path) -> String {
        path.file_name().unwrap().to_string_lossy().into_owned()
    }
    #[test]
    fn an_archive_planned_alone_gets_the_outputs_of_a_whole_plan() {
        for (reorganize, rename) in [(false, false), (true, false), (false, true), (true, true)] {
            let root = tempfile::tempdir().unwrap();
            let c = Config {
                convert: false,
                auto_extract: true,
                reorganize,
                rename,
                ..config(root.path())
            };
            tree(
                &c,
                &[
                    "late.zip",
                    "early.zip",
                    "Album/a 10.txt",
                    "Album/a 2.txt",
                    "root.txt",
                ],
                &["Empty"],
            );
            let mut whole = plan(c.clone()).unwrap();
            let contents: &[&[&str]] = &[
                &["e 2.png", "e 10.png", "Deep/e.png"],
                &[
                    "b 10.png",
                    "b 2.png",
                    "Sub/c.png",
                    "Sub/Deeper/d.png",
                    "Thumbs.db",
                ],
            ];
            extract(&mut whole, contents);
            plan_files(&whole).unwrap().apply(&mut whole);
            // The same batch with late.zip failed at first, then extracted after the start.
            let mut late = whole.clone();
            late.jobs.retain(|j| j.kind == Kind::Archive);
            late.jobs[1].state = JobState::Failed("Password required".into());
            plan_files(&late).unwrap().apply(&mut late);
            let before: Vec<_> = late.jobs.iter().map(|j| (j.id, j.output.clone())).collect();
            late.jobs[1].state = JobState::Completed;
            let id = late.jobs[1].id;
            plan_archive(&late, id).unwrap().append(&mut late);
            let label = format!("reorganize={reorganize} rename={rename}");
            let mut expected = outputs(&whole);
            let mut actual = outputs(&late);
            expected.sort();
            actual.sort();
            assert_eq!(actual, expected, "{label}");
            assert_eq!(folders(&late), folders(&whole), "{label}");
            assert_eq!(late.skipped, whole.skipped, "{label}");
            // The jobs planned before keep their place and outputs.
            for (job, (id, output)) in late.jobs.iter().zip(&before) {
                assert_eq!((job.id, &job.output), (*id, output), "{label}");
            }
            assert!(
                late.jobs[before.len()..]
                    .iter()
                    .all(|j| j.archive == Some(id))
            );
        }
    }
    #[test]
    fn an_appended_archive_is_checked_against_the_session_and_the_output() {
        let root = tempfile::tempdir().unwrap();
        let c = Config {
            convert: false,
            auto_extract: true,
            ..config(root.path())
        };
        tree(&c, &["late.zip", "root.txt"], &[]);
        let mut s = plan(c.clone()).unwrap();
        s.jobs[0].state = JobState::Failed("Password required".into());
        plan_files(&s).unwrap().apply(&mut s);
        fs::create_dir_all(&s.jobs[0].staging).unwrap();
        fs::write(s.jobs[0].staging.join("photo.png"), b"x").unwrap();
        s.jobs[0].state = JobState::Completed;
        let id = s.jobs[0].id;
        let mut grown = s.clone();
        plan_archive(&s, id).unwrap().append(&mut grown);
        assert_eq!(outputs(&grown), ["late", "root.txt", "late/photo.png"]);
        // Another job of the session already has that output.
        let mut taken = s.clone();
        taken.jobs[1].output = taken.config.output.join("LATE/Photo.png");
        let error = plan_archive(&taken, id).unwrap_err().to_string();
        assert!(error.contains("collision"), "{error}");
        // A file published into the folder since the scan.
        fs::create_dir_all(s.config.output.join("late")).unwrap();
        fs::write(s.config.output.join("late/photo.png"), b"meanwhile").unwrap();
        let error = plan_archive(&s, id).unwrap_err().to_string();
        assert!(error.contains("already exists"), "{error}");
        // Only extracted archives can be planned, and an empty one gives an empty group.
        fs::remove_file(s.config.output.join("late/photo.png")).unwrap();
        fs::remove_file(s.jobs[0].staging.join("photo.png")).unwrap();
        assert!(plan_archive(&s, id).unwrap().jobs.is_empty());
        s.jobs[0].state = JobState::Pending;
        assert!(plan_archive(&s, id).is_err());
    }
}
