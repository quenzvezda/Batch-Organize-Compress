use crate::{model::*, paths, workspace};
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
    let mut files = Vec::new();
    // Every input folder below the root, relative to it. Only copy-only batches use them.
    let mut directories = Vec::new();
    // System files a copy leaves out, relative to the input.
    let mut skipped = Vec::new();
    for entry in WalkDir::new(&config.input).follow_links(false) {
        let entry = entry.context("Cannot scan an input folder")?;
        if entry.depth() > 0 && entry.file_type().is_dir() {
            directories.push(entry.path().strip_prefix(&config.input)?.to_path_buf());
            continue;
        }
        if !entry.file_type().is_file() {
            continue;
        }
        // Convert Off copies every file, like the legacy `copytree`, except system files;
        // converting keeps media only, so system files are dropped there anyway.
        let kind = match media_kind(entry.path()) {
            _ if !config.convert && is_system_file(entry.path()) => {
                skipped.push(entry.path().strip_prefix(&config.input)?.to_path_buf());
                continue;
            }
            _ if !config.convert => Kind::Copy,
            Some(kind) => kind,
            None => continue,
        };
        files.push((entry.into_path(), kind));
    }
    files.sort_by(|a, b| natural(&a.0.to_string_lossy(), &b.0.to_string_lossy()));
    skipped.sort_by(|a, b| natural(&a.to_string_lossy(), &b.to_string_lossy()));
    ensure!(
        !files.is_empty(),
        if config.convert {
            "No supported images or videos found"
        } else {
            "No files found in the source folder"
        }
    );
    if files.iter().any(|(_, k)| *k == Kind::Video) {
        ensure!(
            config.preset.is_file(),
            "Choose a HandBrake preset JSON for video jobs"
        );
    }
    // Compute the old conversion -> reorganize -> rename sequence without
    // moving input files or creating temporary intermediate rename collisions.
    let mut relative_paths = Vec::new();
    let mut converted_names = HashSet::new();
    for (input, kind) in &files {
        let mut relative = input.strip_prefix(&config.input)?.to_path_buf();
        match kind {
            Kind::Image => relative.set_extension("jpg"),
            Kind::Video => relative.set_extension("mp4"),
            Kind::Copy => true, // Published unchanged, with its own extension.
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
    check_plan(&config.output, &destinations, &folders)?;
    let mut jobs = Vec::new();
    for ((input, kind), destination) in files.into_iter().zip(destinations) {
        paths::check_destination(&config.output, &destination)?;
        let job_id = Uuid::new_v4();
        let staging = workspace::job_path(&config.output, id, job_id, kind, 2);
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
        });
    }
    for folder in &folders {
        paths::check_folder(&config.output, folder)?;
    }
    Ok(Session {
        version: 2,
        id,
        config,
        state: BatchState::Ready,
        jobs,
        completion_notified: false,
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

/// Reject a plan whose outputs collide with each other: two files with one name, or a
/// file named like a folder that another output or an empty folder needs. Names compare
/// case-insensitively, as Windows does.
fn check_plan(output: &Path, destinations: &[PathBuf], folders: &[PathBuf]) -> Result<()> {
    let mut files = HashSet::new();
    for destination in destinations {
        if !files.insert(destination.to_string_lossy().to_lowercase()) {
            bail!("Output name collision: {}.", destination.display());
        }
    }
    let parents = destinations.iter().filter_map(|d| d.parent());
    for folder in parents.chain(folders.iter().map(PathBuf::as_path)) {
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
            python: "python".into(),
            handbrake: "HandBrakeCLI".into(),
            ffprobe: "ffprobe".into(),
            ffmpeg: "ffmpeg".into(),
            preset: "missing".into(),
            convert: true,
            quality: 85,
            resolution: [2000, 2000],
            reorganize: false,
            rename: false,
            keep_modified_time: false,
            sound: SoundSettings::silent(),
            shutdown: ShutdownSettings::default(),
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
            python: "".into(),
            handbrake: "".into(),
            ffprobe: "".into(),
            ffmpeg: "".into(),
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
        // Converting is unchanged: system files are not media and never planned.
        c.convert = true;
        let s = plan(c).unwrap();
        assert_eq!(outputs(&s), ["Album/Album 1.jpg"]);
        assert!(s.skipped.is_empty());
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
}
