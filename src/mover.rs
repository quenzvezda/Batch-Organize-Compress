//! Moves files out of Input on a thread of its own, so a large move (a copy across drives)
//! neither blocks the engine's commands and snapshots nor leaves the GUI without feedback.
//! The engine owns the `Mover`, polls its progress every tick and collects its result once the
//! thread has ended; the thread wakes the engine then (`worker::Wake`), as a copy job does.
use crate::{
    input::{self, Moves},
    worker::Wake,
};
use anyhow::{Context, Result};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
};

/// Why a file not moved yet stays in Input after `Mover::stop`.
pub const STOPPED: &str = "Stopped";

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
    /// The file being moved (or the last one), relative to Input. Empty before the first.
    pub current: PathBuf,
}

/// What a move did: the files moved and the ones left in Input with why, relative to Input.
#[derive(Debug, Default)]
pub struct Moved {
    pub moved: Vec<PathBuf>,
    pub kept: Vec<(PathBuf, String)>,
    /// Stopped before the last file: the files not attempted are kept with `STOPPED`.
    pub stopped: bool,
}

/// Counters the thread updates and the engine reads.
#[derive(Default)]
struct Shared {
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
    total: usize,
    input: PathBuf,
    archived: PathBuf,
}

impl Mover {
    /// Start moving every file of `moves`, in order. `wake` is called once the thread ends.
    pub fn start(moves: Moves, wake: Option<Wake>) -> Result<Self> {
        let finished = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Shared::default());
        let (total, input, archived) = (
            moves.files.len(),
            moves.input.clone(),
            moves.archived.clone(),
        );
        let (stopped, counters) = (stop.clone(), shared.clone());
        let worker = crate::worker::worker("mover", finished.clone(), wake, move || {
            run(&moves, &counters, &stopped)
        })
        .context("Cannot start moving the files")?;
        Ok(Self {
            worker: Some(worker),
            finished,
            stop,
            shared,
            total,
            input,
            archived,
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
            total: self.total,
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
    /// being one rename, or a copy that is verified before the source is removed.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
    /// The canonical Input the files are moved out of.
    pub fn input(&self) -> &Path {
        &self.input
    }
    /// The checked Archived originals folder they are moved to.
    pub fn archived(&self) -> &Path {
        &self.archived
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
        if let Ok(mut current) = shared.current.lock() {
            current.clone_from(relative);
        }
        shared.copied.store(0, Ordering::Relaxed);
        shared.current_size.store(*size, Ordering::Relaxed);
        let (source, target) = (moves.input.join(relative), moves.archived.join(relative));
        match input::move_other(&source, &target, &shared.copied) {
            Ok(()) => result.moved.push(relative.clone()),
            Err(error) => result.kept.push((relative.clone(), format!("{error:#}"))),
        }
        // The file's bytes count as handled before its copy counter is cleared, so the
        // reported bytes never go back.
        shared.bytes_done.fetch_add(*size, Ordering::Relaxed);
        shared.current_size.store(0, Ordering::Relaxed);
        shared.copied.store(0, Ordering::Relaxed);
        shared.done.fetch_add(1, Ordering::Relaxed);
    }
    result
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
}
