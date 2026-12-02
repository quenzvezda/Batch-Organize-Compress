//! Moves files on a thread of its own, so a large move (a copy across drives) neither blocks
//! the engine's commands and snapshots nor leaves the GUI without feedback: files out of
//! Input to Archived originals (`Mover::start`), or files and folders dropped on the window
//! into Input (`Mover::start_into_input`). The engine owns the `Mover`, polls its progress
//! every tick and collects its result once the thread has ended; the thread wakes the engine
//! then (`worker::Wake`), as a copy job does.
use crate::{
    input::{self, Dropped, Moves, Walked},
    paths,
    worker::Wake,
};
use anyhow::{Context, Result};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
};

/// Why a file not moved yet stays where it is after `Mover::stop`.
pub const STOPPED: &str = "Stopped";

/// What a `Mover` moves, for the engine's log, notice and new scan once it ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Purpose {
    /// Files of Input to the same relative path below Archived originals (`Moves`).
    Archive { input: PathBuf, archived: PathBuf },
    /// Dropped files and folders into the canonical Input (`IntoInput`).
    IntoInput { input: PathBuf },
}

/// Files and folders dropped on the window, to move into Input under their own names
/// (`Command::MoveIntoInput`).
#[derive(Debug, Clone)]
pub struct IntoInput {
    /// The canonical Input folder.
    pub input: PathBuf,
    /// As dropped. Each is checked again when the move reaches it (`input::check_drop`).
    pub items: Vec<PathBuf>,
    /// Move every file the way a move to another volume does (copy, verify, delete), so the
    /// tests cover that path on one drive. Always false outside the tests.
    across: bool,
}
impl IntoInput {
    pub fn new(input: PathBuf, items: Vec<PathBuf>) -> Self {
        Self {
            input,
            items,
            across: false,
        }
    }
}

/// How far a move has come. Equal values mean nothing changed, so the engine sends an update
/// only when this differs from the last one sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
    /// Files handled (moved or kept) and all files.
    pub done: usize,
    pub total: usize,
    /// Bytes of the files handled plus what is copied of the current one, and of all files.
    /// The total is 0 until the thread has read the sizes.
    pub bytes_done: u64,
    pub bytes_total: u64,
    /// The file being moved (or the last one), relative to Input; for a drop its own full
    /// path, or a dropped folder's while it is renamed whole. Empty before the first.
    pub current: PathBuf,
}

/// What a move did: the files moved, relative to Input (for a drop: their place there), and
/// the ones left where they were with why, relative to Input (for a drop: the dropped item's
/// or the file's own path).
#[derive(Debug, Default)]
pub struct Moved {
    pub moved: Vec<PathBuf>,
    pub kept: Vec<(PathBuf, String)>,
    /// Stopped before the last file: the files not attempted are kept with `STOPPED`.
    pub stopped: bool,
    /// Dropped folders still in their place after a move file by file, because something in
    /// them stayed (a file kept, a link, a stop). Their moved files are in Input already.
    pub left: Vec<PathBuf>,
}

/// Counters the thread updates and the engine reads.
#[derive(Default)]
struct Shared {
    /// All files; a drop knows them once the thread has walked the dropped folders.
    total: AtomicU64,
    done: AtomicU64,
    bytes_done: AtomicU64,
    bytes_total: AtomicU64,
    /// Bytes copied of the current file (a move across volumes), 0 for a rename.
    copied: AtomicU64,
    /// The size of the current file, so `copied` never counts past it.
    current_size: AtomicU64,
    current: Mutex<PathBuf>,
}

/// A move of `Moves` running on its own thread. Dropping it stops the move and waits for
/// the file in progress.
pub struct Mover {
    worker: Option<thread::JoinHandle<Moved>>,
    /// Set by the thread when it has ended.
    finished: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    shared: Arc<Shared>,
    purpose: Purpose,
}

impl Mover {
    /// Start moving every file of `moves`, in order. `wake` is called once the thread ends.
    pub fn start(moves: Moves, wake: Option<Wake>) -> Result<Self> {
        let purpose = Purpose::Archive {
            input: moves.input.clone(),
            archived: moves.archived.clone(),
        };
        let total = moves.files.len();
        Self::spawn(purpose, total, wake, move |shared, stop| {
            run(&moves, shared, stop)
        })
    }
    /// Start moving the dropped items into Input, in order (`run_into_input`).
    pub fn start_into_input(drop: IntoInput, wake: Option<Wake>) -> Result<Self> {
        let purpose = Purpose::IntoInput {
            input: drop.input.clone(),
        };
        Self::spawn(purpose, 0, wake, move |shared, stop| {
            run_into_input(&drop, shared, stop)
        })
    }
    fn spawn(
        purpose: Purpose,
        total: usize,
        wake: Option<Wake>,
        work: impl FnOnce(&Shared, &AtomicBool) -> Moved + Send + 'static,
    ) -> Result<Self> {
        let finished = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Shared::default());
        shared.total.store(total as u64, Ordering::Relaxed);
        let (stopped, counters) = (stop.clone(), shared.clone());
        let worker = crate::worker::worker("mover", finished.clone(), wake, move || {
            work(&counters, &stopped)
        })
        .context("Cannot start moving the files")?;
        Ok(Self {
            worker: Some(worker),
            finished,
            stop,
            shared,
            purpose,
        })
    }
    pub fn progress(&self) -> Progress {
        let shared = &self.shared;
        let copied = shared
            .copied
            .load(Ordering::Relaxed)
            .min(shared.current_size.load(Ordering::Relaxed));
        Progress {
            done: shared.done.load(Ordering::Relaxed) as usize,
            total: shared.total.load(Ordering::Relaxed) as usize,
            bytes_done: shared.bytes_done.load(Ordering::Relaxed) + copied,
            bytes_total: shared.bytes_total.load(Ordering::Relaxed),
            current: shared
                .current
                .lock()
                .map(|current| current.clone())
                .unwrap_or_default(),
        }
    }
    /// The thread has ended, so `join` returns at once.
    pub fn finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }
    /// Move no further file. The file in progress is still moved or left whole, each file
    /// being one rename, or a copy that is verified before the source is removed (a dropped
    /// folder renamed whole is one rename too).
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
    /// What is moved where.
    pub fn purpose(&self) -> &Purpose {
        &self.purpose
    }
    /// Wait for the thread and take its result.
    pub fn join(mut self) -> Result<Moved> {
        self.worker
            .take()
            .context("The move was already collected")?
            .join()
            .map_err(|_| anyhow::anyhow!("The thread moving the files panicked"))
    }
}

impl Drop for Mover {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            self.stop();
            let _ = worker.join();
        }
    }
}

/// Move each file in order with `input::move_other`, counting as it goes. A file that cannot
/// be moved (its target exists, it changed meanwhile) stays in Input and the rest go on.
fn run(moves: &Moves, shared: &Shared, stop: &AtomicBool) -> Moved {
    let sizes: Vec<u64> = moves
        .files
        .iter()
        .map(|relative| fs::symlink_metadata(moves.input.join(relative)).map_or(0, |m| m.len()))
        .collect();
    shared
        .bytes_total
        .store(sizes.iter().sum(), Ordering::Relaxed);
    let mut result = Moved::default();
    for (index, (relative, size)) in moves.files.iter().zip(&sizes).enumerate() {
        if stop.load(Ordering::Relaxed) {
            result.stopped = true;
            result.kept.extend(
                moves.files[index..]
                    .iter()
                    .map(|relative| (relative.clone(), STOPPED.to_owned())),
            );
            break;
        }
        let (source, target) = (moves.input.join(relative), moves.archived.join(relative));
        match counted(shared, relative, *size, |copied| {
            input::move_other(&source, &target, copied)
        }) {
            Ok(()) => result.moved.push(relative.clone()),
            Err(error) => result.kept.push((relative.clone(), format!("{error:#}"))),
        }
    }
    result
}

/// Move one file with `step` while the progress shows it as `current`; its bytes count as
/// handled once the step ends, moved or not.
fn counted(
    shared: &Shared,
    current: &Path,
    size: u64,
    step: impl FnOnce(&AtomicU64) -> Result<()>,
) -> Result<()> {
    if let Ok(mut shown) = shared.current.lock() {
        current.clone_into(&mut shown);
    }
    shared.copied.store(0, Ordering::Relaxed);
    shared.current_size.store(size, Ordering::Relaxed);
    let result = step(&shared.copied);
    // The file's bytes count as handled before its copy counter is cleared, so the
    // reported bytes never go back.
    shared.bytes_done.fetch_add(size, Ordering::Relaxed);
    shared.current_size.store(0, Ordering::Relaxed);
    shared.copied.store(0, Ordering::Relaxed);
    shared.done.fetch_add(1, Ordering::Relaxed);
    result
}

/// Move each dropped item into Input under its own name. A folder on Input's volume moves
/// whole by one rename (instant whatever it holds); on another volume, or when the rename
/// finds it is one, its files move one by one (`move_files`). Nothing is replaced: an item
/// whose name Input holds stays whole, a file whose target exists stays where it is. Every
/// item is checked again first (`input::check_drop`), since the drop was inspected a while ago.
fn run_into_input(drop: &IntoInput, shared: &Shared, stop: &AtomicBool) -> Moved {
    let mut result = Moved::default();
    let mut names = HashSet::new();
    // Walked before the first move, so the progress has its totals from the start.
    let mut items = Vec::new();
    for item in &drop.items {
        match input::check_drop(item, &drop.input, &mut names) {
            Dropped::Move {
                source,
                target,
                cross_volume,
            } => match input::walk_drop(&source) {
                Ok(walked) => items.push((source, target, cross_volume, walked)),
                Err(error) => result.kept.push((item.clone(), format!("{error:#}"))),
            },
            Dropped::Collision(target) => result.kept.push((
                item.clone(),
                format!("Input already has {}", paths::display(&target)),
            )),
            Dropped::Rejected(why) => result.kept.push((item.clone(), why)),
        }
    }
    let files = items.iter().flat_map(|(.., walked)| &walked.files);
    shared
        .total
        .store(files.clone().count() as u64, Ordering::Relaxed);
    shared
        .bytes_total
        .store(files.map(|(_, size)| size).sum::<u64>(), Ordering::Relaxed);
    for (source, target, cross_volume, walked) in &items {
        // `walk_drop` found the parent.
        let parent = source.parent().unwrap_or(source);
        if result.stopped || stop.load(Ordering::Relaxed) {
            result.stopped = true;
            result.kept.extend(
                walked
                    .files
                    .iter()
                    .map(|(relative, _)| (parent.join(relative), STOPPED.to_owned())),
            );
            continue;
        }
        let mut across = drop.across || *cross_volume;
        if !walked.folders.is_empty() && !across {
            match rename_folder(source, target, walked, shared) {
                Ok(()) => {
                    let moved = walked.files.iter().map(|(relative, _)| relative.clone());
                    result.moved.extend(moved);
                    continue;
                }
                // Another volume mounted in a folder: the rename cannot reach it.
                Err(error) if input::not_same_device(&error) => across = true,
                Err(error) => {
                    let why = format!("Cannot move the folder: {error}");
                    result.kept.push((source.clone(), why));
                    continue;
                }
            }
        }
        move_files(
            parent,
            &drop.input,
            walked,
            across,
            shared,
            stop,
            &mut result,
        );
        if !walked.folders.is_empty() && source.exists() {
            result.left.push(source.clone());
        }
    }
    result
}

/// Rename a dropped folder into Input whole. Its files count as handled at once, moved or not,
/// except when the rename cannot reach Input's volume and they move one by one instead.
fn rename_folder(
    source: &Path,
    target: &Path,
    walked: &Walked,
    shared: &Shared,
) -> std::io::Result<()> {
    if let Ok(mut shown) = shared.current.lock() {
        source.clone_into(&mut shown);
    }
    let renamed = input::rename_new(source, target);
    if !matches!(&renamed, Err(error) if input::not_same_device(error)) {
        let bytes: u64 = walked.files.iter().map(|(_, size)| size).sum();
        shared.bytes_done.fetch_add(bytes, Ordering::Relaxed);
        shared
            .done
            .fetch_add(walked.files.len() as u64, Ordering::Relaxed);
    }
    renamed
}

/// Move the files of a dropped item one by one (`input::move_file`, which copies, verifies and
/// deletes across volumes), each to the same place below Input; `across` skips the rename
/// that would fail anyway. Then each folder that is empty now moves too, deepest first: it is
/// made in Input (an empty folder keeps its place there) and removed here. A folder that still
/// holds something (a file kept, a link, the files not attempted after a stop) stays.
fn move_files(
    parent: &Path,
    input: &Path,
    walked: &Walked,
    across: bool,
    shared: &Shared,
    stop: &AtomicBool,
    result: &mut Moved,
) {
    for (index, (relative, size)) in walked.files.iter().enumerate() {
        if stop.load(Ordering::Relaxed) {
            result.stopped = true;
            result.kept.extend(
                walked.files[index..]
                    .iter()
                    .map(|(relative, _)| (parent.join(relative), STOPPED.to_owned())),
            );
            break;
        }
        let source = parent.join(relative);
        match counted(shared, &source, *size, |copied| {
            input::move_file(&source, &input.join(relative), copied, across)
        }) {
            Ok(()) => result.moved.push(relative.clone()),
            Err(error) => result.kept.push((source, format!("{error:#}"))),
        }
    }
    result.kept.extend(
        walked
            .links
            .iter()
            .map(|link| (parent.join(link), input::DROP_LINK.to_owned())),
    );
    for folder in walked.folders.iter().rev() {
        let source = parent.join(folder);
        let empty = fs::read_dir(&source).is_ok_and(|mut entries| entries.next().is_none());
        if empty && fs::create_dir_all(input.join(folder)).is_ok() {
            let _ = fs::remove_dir(&source);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, bytes: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn join(mover: Mover) -> Moved {
        mover.join().unwrap()
    }

    #[test]
    fn moves_by_relative_path_counts_bytes_and_never_replaces() {
        let root = tempfile::tempdir().unwrap();
        let (input, archived) = (root.path().join("in"), root.path().join("archived"));
        write(&input.join("A/notes.txt"), b"notes");
        write(&input.join("A/photo.jpg"), b"jpg");
        write(&input.join("B/sub/scan.pdf"), b"pdf");
        write(&archived.join("B/sub/scan.pdf"), b"older");
        let moves = input::others_to_archive(&input, &archived).unwrap();
        let woken = Arc::new(AtomicBool::new(false));
        let wake: Wake = {
            let woken = woken.clone();
            Arc::new(move || woken.store(true, Ordering::Release))
        };
        let mover = Mover::start(moves, Some(wake)).unwrap();
        while !mover.finished() {
            thread::yield_now();
        }
        let progress = mover.progress();
        assert_eq!(
            (progress.done, progress.total),
            (2, 2),
            "media stays out of the move"
        );
        assert_eq!((progress.bytes_done, progress.bytes_total), (8, 8));
        assert_eq!(
            progress.current,
            PathBuf::from("B").join("sub").join("scan.pdf")
        );
        let moved = join(mover);
        // Woken after `finished` is set, by the time the thread has ended.
        assert!(woken.load(Ordering::Acquire), "the engine is woken");
        assert_eq!(moved.moved, [PathBuf::from("A").join("notes.txt")]);
        assert!(!moved.stopped);
        assert_eq!(moved.kept.len(), 1);
        assert!(
            moved.kept[0].1.contains("already exists"),
            "{:?}",
            moved.kept
        );
        assert_eq!(fs::read(archived.join("A/notes.txt")).unwrap(), b"notes");
        assert!(!input.join("A/notes.txt").exists());
        assert!(input.join("A/photo.jpg").exists(), "media stays in Input");
        assert_eq!(fs::read(input.join("B/sub/scan.pdf")).unwrap(), b"pdf");
        assert_eq!(fs::read(archived.join("B/sub/scan.pdf")).unwrap(), b"older");
    }

    #[test]
    fn a_stopped_move_keeps_the_files_not_attempted_in_input() {
        let root = tempfile::tempdir().unwrap();
        let (input, archived) = (root.path().join("in"), root.path().join("archived"));
        for name in ["a.txt", "b.txt", "c.txt"] {
            write(&input.join(name), name.as_bytes());
        }
        let moves = input::others_to_archive(&input, &archived).unwrap();
        let shared = Shared::default();
        // Stopped before the first file: nothing moves, every file is kept as Stopped.
        let moved = run(&moves, &shared, &AtomicBool::new(true));
        assert!(moved.stopped && moved.moved.is_empty());
        let kept: Vec<_> = moved
            .kept
            .iter()
            .map(|(p, why)| (p.clone(), why.as_str()))
            .collect();
        assert_eq!(
            kept,
            [
                (PathBuf::from("a.txt"), STOPPED),
                (PathBuf::from("b.txt"), STOPPED),
                (PathBuf::from("c.txt"), STOPPED)
            ]
        );
        assert!(input.join("a.txt").exists() && !archived.join("a.txt").exists());
        assert_eq!(shared.bytes_total.load(Ordering::Relaxed), 15);
    }

    /// Input with `taken.txt`, and beside it a drop folder holding `a.txt`, `taken.txt` and
    /// `Album` (`x.jpg`, `sub/y.jpg`, an empty folder): the canonical Input and the drop folder.
    fn dropped(root: &Path) -> (PathBuf, PathBuf) {
        let (input, drop) = (root.join("in"), root.join("drop"));
        write(&input.join("taken.txt"), b"old");
        write(&drop.join("taken.txt"), b"new");
        write(&drop.join("a.txt"), b"aaa");
        write(&drop.join("Album/x.jpg"), b"xx");
        write(&drop.join("Album/sub/y.jpg"), b"yyy");
        fs::create_dir_all(drop.join("Album/empty")).unwrap();
        (input.canonicalize().unwrap(), drop)
    }

    fn relative(paths: &[PathBuf]) -> Vec<String> {
        paths
            .iter()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .collect()
    }

    #[test]
    fn a_drop_moves_into_input_under_its_names_and_never_replaces() {
        let root = tempfile::tempdir().unwrap();
        let (input, drop) = dropped(root.path());
        let items = vec![
            drop.join("a.txt"),
            drop.join("Album"),
            drop.join("taken.txt"),
            input.join("taken.txt"),
        ];
        let mover = Mover::start_into_input(IntoInput::new(input.clone(), items), None).unwrap();
        while !mover.finished() {
            thread::yield_now();
        }
        let progress = mover.progress();
        assert_eq!(
            (
                progress.done,
                progress.total,
                progress.bytes_done,
                progress.bytes_total
            ),
            (3, 3, 8, 8)
        );
        assert_eq!(
            mover.purpose(),
            &Purpose::IntoInput {
                input: input.clone()
            }
        );
        let moved = join(mover);
        assert_eq!(
            relative(&moved.moved),
            ["a.txt", "Album/sub/y.jpg", "Album/x.jpg"]
        );
        let kept: Vec<_> = moved.kept.iter().map(|(_, why)| why.as_str()).collect();
        assert_eq!(kept.len(), 2);
        assert!(kept[0].starts_with("Input already has "), "{kept:?}");
        assert_eq!(kept[1], "It is already inside Input");
        assert!(!moved.stopped && moved.left.is_empty());
        // The folder moved whole, its empty folder too.
        assert_eq!(fs::read(input.join("Album/sub/y.jpg")).unwrap(), b"yyy");
        assert!(input.join("Album/empty").is_dir());
        assert!(!drop.join("Album").exists() && !drop.join("a.txt").exists());
        assert_eq!(fs::read(input.join("taken.txt")).unwrap(), b"old");
        assert_eq!(fs::read(drop.join("taken.txt")).unwrap(), b"new");
    }

    #[test]
    fn across_volumes_a_dropped_folder_moves_file_by_file_and_goes_once_empty() {
        let root = tempfile::tempdir().unwrap();
        let (input, drop) = dropped(root.path());
        let job = IntoInput {
            across: true,
            ..IntoInput::new(input.clone(), vec![drop.join("Album"), drop.join("a.txt")])
        };
        let shared = Shared::default();
        let moved = run_into_input(&job, &shared, &AtomicBool::new(false));
        assert_eq!(
            relative(&moved.moved),
            ["Album/sub/y.jpg", "Album/x.jpg", "a.txt"]
        );
        assert!(moved.kept.is_empty() && moved.left.is_empty() && !moved.stopped);
        assert_eq!(
            (
                shared.done.load(Ordering::Relaxed),
                shared.bytes_done.load(Ordering::Relaxed)
            ),
            (3, 8)
        );
        assert_eq!(fs::read(input.join("Album/sub/y.jpg")).unwrap(), b"yyy");
        assert_eq!(fs::read(input.join("Album/x.jpg")).unwrap(), b"xx");
        assert!(input.join("Album/empty").is_dir(), "the structure is kept");
        assert!(
            !drop.join("Album").exists(),
            "the emptied folders are removed"
        );
        assert!(!drop.join("a.txt").exists());
    }

    #[test]
    fn a_file_kept_below_a_dropped_folder_keeps_its_folders_in_place() {
        let root = tempfile::tempdir().unwrap();
        let (input, drop) = dropped(root.path());
        // A target below the folder that appeared since the check of the dropped folder.
        write(&input.join("Album/x.jpg"), b"older");
        let source = drop.join("Album").canonicalize().unwrap();
        let walked = input::walk_drop(&source).unwrap();
        let mut moved = Moved::default();
        let parent = source.parent().unwrap();
        let (shared, stop) = (Shared::default(), AtomicBool::new(false));
        move_files(parent, &input, &walked, true, &shared, &stop, &mut moved);
        assert_eq!(relative(&moved.moved), ["Album/sub/y.jpg"]);
        assert_eq!(moved.kept.len(), 1);
        assert!(
            moved.kept[0].1.contains("already exists"),
            "{:?}",
            moved.kept
        );
        assert_eq!(fs::read(input.join("Album/x.jpg")).unwrap(), b"older");
        assert_eq!(fs::read(drop.join("Album/x.jpg")).unwrap(), b"xx");
        assert!(!drop.join("Album/sub").exists() && !drop.join("Album/empty").exists());
        assert!(input.join("Album/empty").is_dir());
    }

    #[test]
    fn a_drop_stopped_before_it_starts_moves_nothing() {
        let root = tempfile::tempdir().unwrap();
        let (input, drop) = dropped(root.path());
        let job = IntoInput::new(input.clone(), vec![drop.join("Album"), drop.join("a.txt")]);
        let moved = run_into_input(&job, &Shared::default(), &AtomicBool::new(true));
        assert!(moved.stopped && moved.moved.is_empty() && moved.left.is_empty());
        assert_eq!(moved.kept.len(), 3);
        assert!(moved.kept.iter().all(|(_, why)| why == STOPPED));
        assert!(drop.join("Album/sub/y.jpg").exists() && !input.join("Album").exists());
    }
}
