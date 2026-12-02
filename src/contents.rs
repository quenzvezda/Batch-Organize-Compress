//! Lists what an archive of the Input inventory holds without extracting it: `7z l -slt`
//! with the password attempts that extraction uses (`archive::Attempts`), one archive at a
//! time on a thread of the engine's, so 7-Zip never blocks the engine's commands and
//! snapshots, not even while a large RAR with encrypted headers tries each vault password.
//! The engine owns the `Running` listing, polls its attempt every tick and collects its
//! result once the thread has ended; the thread wakes the engine then (`worker::Wake`), as
//! the mover does. A password is a `Secret`: it reaches 7-Zip through stdin and never a log
//! record, an event or the cache.
use crate::{
    archive::{self, Attempts, Entry, Failure, Lister},
    model::{ArchiveFailure, Kind, media_kind},
    worker::Wake,
};
use anyhow::{Context, Result};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
};

/// What an archive holds, as the inventory shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArchiveContents {
    /// Every entry, folders included, in the order 7-Zip lists them.
    pub entries: Vec<Entry>,
    /// Files, not counting folders.
    pub files: u64,
    /// Unpacked bytes of its images and videos, as the inventory's size counts Input's media.
    pub bytes: u64,
    /// Images and videos by their names (`model::media_kind`; nothing is read, so a `.ts`
    /// file counts as a video here).
    pub images: usize,
    pub videos: usize,
    /// Unpacked bytes of all its files.
    pub unpacked: u64,
}

impl ArchiveContents {
    pub fn new(entries: Vec<Entry>) -> Self {
        let mut contents = Self::default();
        for entry in entries.iter().filter(|e| !e.is_dir) {
            contents.files += 1;
            contents.unpacked += entry.size;
            match media_kind(Path::new(&entry.path)) {
                Some(Kind::Image) => contents.images += 1,
                Some(Kind::Video) => contents.videos += 1,
                _ => continue,
            }
            contents.bytes += entry.size;
        }
        contents.entries = entries;
        contents
    }
}

/// Why a compressed tar is not listed: 7-Zip would only show the tar inside it.
pub const INNER_TAR: &str =
    "This compressed tar holds one inner tar, whose files appear after extraction.";

/// Why a listing ended early: a stop, a new scan, a queue opened or the window closed.
pub const STOPPED: &str = "The listing was stopped.";

/// One archive to list.
pub struct Request {
    /// The file 7-Zip opens: the first volume of a set.
    pub archive: PathBuf,
    pub tool: PathBuf,
    /// None first, then the vault's passwords, a remembered one first.
    pub attempts: Attempts,
    /// Passwords read from the vault, and why it could not be read.
    pub vault: usize,
    pub vault_error: Option<String>,
}

/// How one archive's listing ended.
#[derive(Debug)]
pub struct Listed {
    pub result: std::result::Result<ArchiveContents, Failure>,
    /// Attempts made, and planned.
    pub attempts: usize,
    pub total: usize,
    /// The listing without a password failed because the headers are encrypted.
    pub headers_encrypted: bool,
    /// The password that listed encrypted headers. Only the right one opens them, so the
    /// engine remembers it for the archive's extraction. Never logged.
    pub password: Option<archive::Secret>,
}

/// List `request.archive`, trying each password of `request.attempts` while the listing
/// fails as Password required, as extraction does. `attempt` follows the attempt being made.
pub fn list(
    lister: &mut dyn Lister,
    mut request: Request,
    stop: &AtomicBool,
    attempt: &AtomicUsize,
) -> Listed {
    let total = request.attempts.total();
    let mut headers_encrypted = false;
    let result = loop {
        if stop.load(Ordering::Relaxed) {
            break Err(Failure::new(ArchiveFailure::Stopped, STOPPED));
        }
        let Some(password) = request.attempts.next_password() else {
            break Err(archive::passwords_failed(
                total - 1,
                request.vault_error.as_deref(),
            ));
        };
        attempt.store(request.attempts.made(), Ordering::Relaxed);
        let output = match lister.list(&request.tool, &request.archive, password.as_ref(), stop) {
            Ok(output) => output,
            Err(_) if stop.load(Ordering::Relaxed) => {
                break Err(Failure::new(ArchiveFailure::Stopped, STOPPED));
            }
            Err(error) if archive::tool_missing(&error) => {
                break Err(Failure::new(
                    ArchiveFailure::ToolMissing,
                    format!(
                        "7-Zip was not found at {}. Set it up with Set up tools under Advanced.",
                        request.tool.display()
                    ),
                ));
            }
            Err(error) => {
                break Err(Failure::new(
                    ArchiveFailure::Other,
                    format!("7-Zip could not list the archive: {error:#}"),
                ));
            }
        };
        match archive::read_listing(&output) {
            Ok(listing) => break Ok(ArchiveContents::new(listing.entries)),
            // Encrypted headers: only the right password lists the archive.
            Err(failure) if archive::retries(failure.class) => {
                headers_encrypted |= password.is_none();
            }
            Err(failure) => break Err(failure),
        }
    };
    let password = (result.is_ok() && headers_encrypted)
        .then(|| request.attempts.current().cloned())
        .flatten();
    Listed {
        result,
        attempts: request.attempts.made(),
        total,
        headers_encrypted,
        password,
    }
}

/// The listing of one archive running on its own thread. Dropping it stops the listing,
/// killing 7-Zip, and waits for the thread.
pub struct Running {
    worker: Option<thread::JoinHandle<Listed>>,
    /// Set by the thread when it has ended.
    finished: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    attempt: Arc<AtomicUsize>,
    total: usize,
    archive: PathBuf,
}

impl Running {
    /// Start listing on a new thread with `lister`. `wake` is called once the thread ends.
    pub fn start(
        mut lister: Box<dyn Lister>,
        request: Request,
        wake: Option<Wake>,
    ) -> Result<Self> {
        let finished = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let attempt = Arc::new(AtomicUsize::new(0));
        let (total, archive) = (request.attempts.total(), request.archive.clone());
        let (stopped, current) = (stop.clone(), attempt.clone());
        let worker = crate::worker::worker("archive-list", finished.clone(), wake, move || {
            list(&mut *lister, request, &stopped, &current)
        })
        .context("Cannot start listing the archive")?;
        Ok(Self {
            worker: Some(worker),
            finished,
            stop,
            attempt,
            total,
            archive,
        })
    }
    pub fn archive(&self) -> &Path {
        &self.archive
    }
    /// The attempt being made (1 for the first) and all attempts planned.
    pub fn attempt(&self) -> (usize, usize) {
        (self.attempt.load(Ordering::Relaxed).max(1), self.total)
    }
    /// The thread has ended, so `join` returns at once.
    pub fn finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }
    /// End the listing: 7-Zip is killed and no further password is tried.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
    /// Wait for the thread and take its result.
    pub fn join(mut self) -> Result<Listed> {
        self.worker
            .take()
            .context("The listing was already collected")?
            .join()
            .map_err(|_| anyhow::anyhow!("The thread listing the archive panicked"))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            self.stop();
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        archive::{Format, Secret},
        worker::Captured,
    };
    use std::sync::Mutex;

    /// Lists `ok` with the password `right` (none for an open archive), else fails like
    /// 7-Zip on encrypted headers; records each password tried.
    struct Fake {
        right: Option<&'static str>,
        tried: Arc<Mutex<Vec<Option<String>>>>,
    }
    impl Lister for Fake {
        fn list(
            &mut self,
            _: &Path,
            _: &Path,
            password: Option<&Secret>,
            _: &AtomicBool,
        ) -> Result<Captured> {
            let password = password.map(|p| p.expose().to_owned());
            self.tried.lock().unwrap().push(password.clone());
            Ok(if password.as_deref() == self.right {
                Captured {
                    code: Some(0),
                    stdout: "----------\nPath = a\nFolder = +\n\nPath = a\\1.jpg\nSize = 5\n\nPath = a\\2.MP4\nSize = 7\n\nPath = notes.txt\nSize = 1\n\n".into(),
                    stderr: String::new(),
                }
            } else {
                Captured {
                    code: Some(2),
                    stdout: String::new(),
                    stderr: "Cannot open encrypted archive. Wrong password?".into(),
                }
            })
        }
    }
    fn request(vault: &[&str], remembered: Option<&str>) -> Request {
        let vault: Vec<_> = vault.iter().map(|p| Secret::new(*p)).collect();
        let remembered = remembered.map(Secret::new);
        Request {
            archive: "x.7z".into(),
            tool: "7z.exe".into(),
            attempts: Attempts::new(Format::SevenZip, &vault, remembered.as_ref()),
            vault: vault.len(),
            vault_error: None,
        }
    }

    #[test]
    fn contents_count_media_by_name_and_sum_the_unpacked_bytes() {
        let tried = Arc::default();
        let mut fake = Fake { right: None, tried };
        let listed = list(
            &mut fake,
            request(&[], None),
            &AtomicBool::new(false),
            &AtomicUsize::new(0),
        );
        let contents = listed.result.unwrap();
        assert_eq!(
            (
                contents.files,
                contents.images,
                contents.videos,
                contents.bytes,
                contents.unpacked
            ),
            (3, 1, 1, 12, 13)
        );
        assert_eq!(contents.entries.len(), 4);
        assert_eq!((listed.attempts, listed.total), (1, 1));
        assert!(!listed.headers_encrypted && listed.password.is_none());
    }

    #[test]
    fn encrypted_headers_try_each_password_and_keep_the_one_that_lists() {
        let tried: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
        let mut fake = Fake {
            right: Some("pw-2"),
            tried: tried.clone(),
        };
        let attempt = AtomicUsize::new(0);
        let listed = list(
            &mut fake,
            request(&["pw-1", "pw-2", "pw-3"], None),
            &AtomicBool::new(false),
            &attempt,
        );
        assert!(listed.result.is_ok());
        assert_eq!((listed.attempts, listed.total), (3, 4));
        assert_eq!(attempt.load(Ordering::Relaxed), 3);
        assert!(listed.headers_encrypted);
        assert_eq!(listed.password, Some(Secret::new("pw-2")));
        // A remembered password goes first: one attempt.
        let mut again = Fake {
            right: Some("pw-2"),
            tried: Arc::default(),
        };
        let listed = list(
            &mut again,
            request(&["pw-1", "pw-2"], Some("pw-2")),
            &AtomicBool::new(false),
            &AtomicUsize::new(0),
        );
        assert_eq!((listed.attempts, listed.result.is_ok()), (1, true));
        // None works: Password required with the count, never a password.
        let mut wrong = Fake {
            right: Some("other"),
            tried: Arc::default(),
        };
        let listed = list(
            &mut wrong,
            request(&["pw-1"], None),
            &AtomicBool::new(false),
            &AtomicUsize::new(0),
        );
        let failure = listed.result.unwrap_err();
        assert_eq!(failure.class, ArchiveFailure::PasswordRequired);
        assert!(!failure.message.contains("pw-1"), "{}", failure.message);
        assert!(listed.password.is_none());
        // A stop before the first attempt runs nothing.
        let stopped = list(
            &mut wrong,
            request(&["pw-1"], None),
            &AtomicBool::new(true),
            &AtomicUsize::new(0),
        );
        assert_eq!(stopped.result.unwrap_err().class, ArchiveFailure::Stopped);
        assert_eq!(stopped.attempts, 0);
    }
}
