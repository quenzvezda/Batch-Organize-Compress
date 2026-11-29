//! Downloads and installs the pinned HandBrakeCLI (`tools::HANDBRAKE`) for first-run setup:
//!
//! 1. HTTPS GET of the release asset (ureq with rustls; the proxy from `HTTPS_PROXY`/
//!    `ALL_PROXY` applies), streamed into `<data>\tools\downloads\<asset>.part` with progress.
//!    A dropped connection resumes with a `Range` request; a server that ignores it restarts
//!    the file. A partial file left by a cancelled or failed attempt is resumed the next time.
//! 2. SHA-256 of the whole file against the pinned value, before anything is read from the
//!    zip. A mismatch deletes the file and installs nothing.
//! 3. The zip is read with a pure-Rust reader. Every entry name is checked first (no absolute
//!    paths, no `..`, no links); one bad name refuses the whole archive. Only
//!    `HandBrakeCLI.exe` and `doc\` (its GPL `COPYING`, `LICENSE`, `AUTHORS`, …) are written,
//!    into a staging folder beside the target.
//! 4. The staged `HandBrakeCLI.exe --version` must report the pinned version (the first time
//!    anything downloaded runs, after the hash matched). Then the staging folder is renamed to
//!    `<data>\tools\HandBrakeCLI\<version>\` (a replaced folder is renamed aside first and put
//!    back when that fails), and the zip is deleted.
//!
//! Plain `http://` is refused except to a loopback address, which the tests' local server
//! uses; redirects may not leave HTTPS. Runs on its own thread (`spawn`); `cancel` is checked
//! between reads, so a stalled connection ends at the read timeout at the latest.
use crate::tools::{self, Release, Tool};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

/// Network limits and retries. `Default` is what the app uses.
#[derive(Debug, Clone)]
pub struct Options {
    pub connect_timeout: Duration,
    /// The longest a single read (or the response head) may wait for data.
    pub read_timeout: Duration,
    /// Attempts after the first when the connection fails or ends early.
    pub retries: u32,
    pub retry_delay: Duration,
    /// How often progress is reported.
    pub progress_interval: Duration,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(20),
            read_timeout: Duration::from_secs(30),
            retries: 3,
            retry_delay: Duration::from_secs(2),
            progress_interval: Duration::from_millis(100),
        }
    }
}

/// What the install is doing, for the progress row and the log.
#[derive(Debug, Clone, PartialEq)]
pub enum Update {
    /// The download starts; `from` > 0 when a partial file is resumed.
    Started {
        url: String,
        from: u64,
        total: u64,
    },
    Progress {
        received: u64,
        total: u64,
        bytes_per_second: f64,
    },
    /// A connection failed or ended early; the next attempt resumes at `from`.
    Retrying {
        attempt: u32,
        from: u64,
        error: String,
    },
    /// Every byte is there.
    Downloaded {
        bytes: u64,
        seconds: f64,
    },
    Verifying,
    Extracting,
}

/// Why nothing was installed.
#[derive(Debug, Clone, PartialEq)]
pub enum Failure {
    /// The download did not complete (network, server error, too much data).
    Download(String),
    /// The file is not the pinned release. It was deleted.
    HashMismatch { expected: String, actual: String },
    /// The zip holds a path outside its folder or a link, or not the expected files.
    Unsafe(String),
    /// Extracting, checking or moving into place failed.
    Install(String),
}
impl Failure {
    pub fn message(&self) -> String {
        match self {
            Self::Download(error) => format!("The download failed: {error}"),
            Self::HashMismatch { .. } => "The downloaded file is not the expected HandBrakeCLI release (its SHA-256 does not match), so it was deleted and nothing was installed. Try again; if it keeps happening, something between you and GitHub changes the file.".into(),
            Self::Unsafe(error) => format!("The download was refused: {error}. Nothing was installed."),
            Self::Install(error) => format!("HandBrakeCLI could not be installed: {error}"),
        }
    }
    /// The log event.
    pub fn event(&self) -> &'static str {
        match self {
            Self::HashMismatch { .. } => "tool_hash_mismatch",
            _ => "tool_download_failed",
        }
    }
}

/// How an install ended.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Installed {
        /// `<data>\tools\HandBrakeCLI\<version>\HandBrakeCLI.exe`.
        path: PathBuf,
        version: String,
    },
    Cancelled,
    Failed(Failure),
}

/// The partial download of `release`.
pub fn part_path(data: &Path, release: &Release) -> PathBuf {
    data.join("tools")
        .join("downloads")
        .join(format!("{}.part", release.file))
}

/// The folder a release is installed into.
pub fn target(data: &Path, release: &Release) -> PathBuf {
    tools::handbrake_versions(data).join(release.version)
}

/// Download, verify, extract and install `release` below `data`. `check` runs the staged
/// executable (normally `tools::check`) and returns the version it reports.
pub fn install(
    release: &Release,
    data: &Path,
    options: &Options,
    cancel: &AtomicBool,
    report: &mut dyn FnMut(Update),
    check: &dyn Fn(&Path) -> Result<String>,
) -> Outcome {
    let part = part_path(data, release);
    let versions = tools::handbrake_versions(data);
    remove_leftovers(&versions);
    let started = Instant::now();
    match fetch(release, &part, options, cancel, report) {
        Ok(()) => {}
        Err(Stop::Cancelled) => return Outcome::Cancelled,
        Err(Stop::Failed(error)) => return Outcome::Failed(Failure::Download(error)),
    }
    report(Update::Downloaded {
        bytes: release.size,
        seconds: started.elapsed().as_secs_f64(),
    });
    report(Update::Verifying);
    match sha256(&part) {
        Ok(actual) if actual == release.sha256 => {}
        Ok(actual) => {
            let _ = fs::remove_file(&part);
            return Outcome::Failed(Failure::HashMismatch {
                expected: release.sha256.into(),
                actual,
            });
        }
        Err(error) => return Outcome::Failed(Failure::Install(format!("{error:#}"))),
    }
    if cancel.load(Ordering::Relaxed) {
        return Outcome::Cancelled;
    }
    report(Update::Extracting);
    let staging = versions.join(format!(".staging-{}", uuid::Uuid::new_v4()));
    let installed = (|| -> std::result::Result<(PathBuf, String), Failure> {
        let install = |e: anyhow::Error| Failure::Install(format!("{e:#}"));
        fs::create_dir_all(&staging)
            .context("Cannot create the tools folder")
            .map_err(install)?;
        extract(&part, &staging)?;
        let executable = Tool::HandBrake.executable();
        let version = check(&staging.join(&executable)).map_err(install)?;
        if version != release.version {
            return Err(Failure::Install(format!(
                "the downloaded HandBrakeCLI reports version {version}, expected {}",
                release.version
            )));
        }
        let folder = target(data, release);
        place(&staging, &folder)
            .with_context(|| format!("Cannot move it into {}", folder.display()))
            .map_err(install)?;
        Ok((folder.join(executable), version))
    })();
    let _ = fs::remove_dir_all(&staging);
    match installed {
        Ok((path, version)) => {
            let _ = fs::remove_file(&part);
            Outcome::Installed { path, version }
        }
        Err(failure) => Outcome::Failed(failure),
    }
}

/// Staging and replaced folders of an install that crashed.
fn remove_leftovers(versions: &Path) {
    for entry in fs::read_dir(versions).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(".staging-") || name.starts_with(".old-") {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

enum Stop {
    Cancelled,
    Failed(String),
}

/// Only HTTPS, or plain HTTP to this computer (the tests' server).
fn loopback(url: &str) -> Option<bool> {
    if url.starts_with("https://") {
        return Some(false);
    }
    let rest = url.strip_prefix("http://")?;
    let host = rest.split(['/', '?']).next()?;
    let host = host.rsplit_once(':').map_or(host, |(h, _)| h);
    matches!(host, "127.0.0.1" | "localhost" | "[::1]").then_some(true)
}

fn fetch(
    release: &Release,
    part: &Path,
    options: &Options,
    cancel: &AtomicBool,
    report: &mut dyn FnMut(Update),
) -> std::result::Result<(), Stop> {
    let Some(local) = loopback(release.url) else {
        return Err(Stop::Failed(format!(
            "only HTTPS downloads are allowed: {}",
            release.url
        )));
    };
    let mut config = ureq::Agent::config_builder()
        .https_only(!local)
        .http_status_as_error(false)
        .timeout_connect(Some(options.connect_timeout))
        .timeout_recv_response(Some(options.read_timeout))
        .timeout_per_read(Some(options.read_timeout))
        .user_agent(concat!("BatchMover/", env!("CARGO_PKG_VERSION")));
    if local {
        config = config.proxy(None);
    }
    let agent = config.build().new_agent();
    if let Some(folder) = part.parent() {
        fs::create_dir_all(folder)
            .map_err(|e| Stop::Failed(format!("cannot create {}: {e}", folder.display())))?;
    }
    let total = release.size;
    let have = |part: &Path| fs::metadata(part).map_or(0, |m| m.len());
    report(Update::Started {
        url: release.url.into(),
        from: have(part).min(total),
        total,
    });
    let mut last_error = String::new();
    for attempt in 0..=options.retries {
        if cancel.load(Ordering::Relaxed) {
            return Err(Stop::Cancelled);
        }
        if attempt > 0 {
            report(Update::Retrying {
                attempt,
                from: have(part).min(total),
                error: last_error.clone(),
            });
            let until = Instant::now() + options.retry_delay;
            while Instant::now() < until {
                if cancel.load(Ordering::Relaxed) {
                    return Err(Stop::Cancelled);
                }
                thread::sleep(Duration::from_millis(20));
            }
        }
        match attempt_once(&agent, release, part, options, cancel, report) {
            Ok(()) => return Ok(()),
            Err(Attempt::Cancelled) => return Err(Stop::Cancelled),
            Err(Attempt::Fatal(error)) => return Err(Stop::Failed(error)),
            Err(Attempt::Retry(error)) => last_error = error,
        }
    }
    Err(Stop::Failed(last_error))
}

enum Attempt {
    Cancelled,
    /// Retrying would not help (a 404, more data than the release has).
    Fatal(String),
    Retry(String),
}

fn attempt_once(
    agent: &ureq::Agent,
    release: &Release,
    part: &Path,
    options: &Options,
    cancel: &AtomicBool,
    report: &mut dyn FnMut(Update),
) -> std::result::Result<(), Attempt> {
    let total = release.size;
    let mut have = fs::metadata(part).map_or(0, |m| m.len());
    if have > total {
        let _ = fs::remove_file(part);
        have = 0;
    }
    if have == total {
        return Ok(());
    }
    let mut request = agent.get(release.url);
    if have > 0 {
        request = request.header("Range", format!("bytes={have}-"));
    }
    let response = request.call().map_err(|e| Attempt::Retry(e.to_string()))?;
    let status = response.status().as_u16();
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };
    let start = match status {
        200 => 0,
        206 => {
            // `bytes <start>-<end>/<total>`: only a range that starts where the file ends.
            let range = header("content-range").unwrap_or_default();
            let parsed = range
                .strip_prefix("bytes ")
                .and_then(|r| r.split_once('-'))
                .and_then(|(start, rest)| {
                    Some((start.parse::<u64>().ok()?, rest.split_once('/')?.1))
                })
                .and_then(|(start, size)| Some((start, size.parse::<u64>().ok()?)));
            match parsed {
                Some((start, size)) if start == have && size == total => start,
                _ => {
                    let _ = fs::remove_file(part);
                    return Err(Attempt::Retry(format!(
                        "the server sent an unexpected range ({range}); starting over"
                    )));
                }
            }
        }
        416 => {
            let _ = fs::remove_file(part);
            return Err(Attempt::Retry(
                "the partial download was not accepted; starting over".into(),
            ));
        }
        408 | 429 | 500..=599 => {
            return Err(Attempt::Retry(format!("the server answered HTTP {status}")));
        }
        _ => return Err(Attempt::Fatal(format!("the server answered HTTP {status}"))),
    };
    if let Some(length) = header("content-length").and_then(|v| v.parse::<u64>().ok())
        && start + length != total
    {
        return Err(Attempt::Fatal(format!(
            "the server offers {} bytes, but the release has {total}",
            start + length
        )));
    }
    let mut file = if start == 0 {
        File::create(part)
    } else {
        File::options().append(true).open(part)
    }
    .map_err(|e| Attempt::Fatal(format!("cannot write {}: {e}", part.display())))?;
    let mut reader = response.into_body().into_reader();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut received = start;
    let began = Instant::now();
    let mut last_report = Instant::now();
    let mut report_progress = |received: u64, force: bool| {
        if force || last_report.elapsed() >= options.progress_interval {
            last_report = Instant::now();
            let seconds = began.elapsed().as_secs_f64().max(0.001);
            report(Update::Progress {
                received,
                total,
                bytes_per_second: (received - start) as f64 / seconds,
            });
        }
    };
    report_progress(received, true);
    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = file.flush();
            return Err(Attempt::Cancelled);
        }
        let n = match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => n,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => {
                let _ = file.flush();
                return Err(Attempt::Retry(format!(
                    "the download ended early, after {received} of {total} bytes ({error})"
                )));
            }
        };
        if received + n as u64 > total {
            drop(file);
            let _ = fs::remove_file(part);
            return Err(Attempt::Fatal(format!(
                "the server sent more than the {total} bytes of the release"
            )));
        }
        file.write_all(&buffer[..n])
            .map_err(|e| Attempt::Fatal(format!("cannot write {}: {e}", part.display())))?;
        received += n as u64;
        report_progress(received, false);
    }
    file.flush()
        .and_then(|_| file.sync_all())
        .map_err(|e| Attempt::Fatal(format!("cannot write {}: {e}", part.display())))?;
    report_progress(received, true);
    if received < total {
        return Err(Attempt::Retry(format!(
            "the download ended early, after {received} of {total} bytes"
        )));
    }
    Ok(())
}

/// Lower-case hex SHA-256 of a file.
pub fn sha256(path: &Path) -> Result<String> {
    let mut file = File::open(path).with_context(|| format!("Cannot read {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 256 * 1024];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Why an entry name is refused, or `None` for a plain relative path.
fn unsafe_name(name: &str) -> Option<&'static str> {
    if name.contains('\0') {
        return Some("a name with a NUL character");
    }
    if name.starts_with(['/', '\\']) || name.contains(':') {
        return Some("an absolute path");
    }
    if name.split(['/', '\\']).any(|part| part == "..") {
        return Some("a path that leaves its folder");
    }
    None
}

/// The entries kept from the release zip: the executable at its root and `doc\`.
fn kept(name: &str, executable: &str) -> bool {
    let name = name.replace('\\', "/");
    name.eq_ignore_ascii_case(executable)
        || (name.to_ascii_lowercase().starts_with("doc/") && !name.ends_with('/'))
}

/// Write the kept entries of `zip` into the empty folder `staging`. Every name is checked
/// before the first byte is written.
pub fn extract(zip: &Path, staging: &Path) -> std::result::Result<(), Failure> {
    let install = |e: String| Failure::Install(e);
    let file = File::open(zip).map_err(|e| install(format!("cannot open the download: {e}")))?;
    let mut archive = zip::ZipArchive::new(std::io::BufReader::new(file))
        .map_err(|e| Failure::Unsafe(format!("it is not a readable zip ({e})")))?;
    let executable = Tool::HandBrake.executable();
    let mut names = Vec::new();
    for index in 0..archive.len() {
        let entry = archive
            .by_index(index)
            .map_err(|e| Failure::Unsafe(format!("its entry {index} cannot be read ({e})")))?;
        let name = entry
            .name()
            .map(|n| n.to_string())
            .map_err(|e| Failure::Unsafe(format!("its entry {index} has no usable name ({e})")))?;
        if let Some(reason) = unsafe_name(&name) {
            return Err(Failure::Unsafe(format!("it contains {reason}: {name}")));
        }
        if entry.enclosed_name().is_none() {
            return Err(Failure::Unsafe(format!(
                "it contains an unsafe path: {name}"
            )));
        }
        if entry.is_symlink() {
            return Err(Failure::Unsafe(format!("it contains a link: {name}")));
        }
        if entry.is_file() && kept(&name, &executable) {
            names.push((index, name));
        }
    }
    if !names
        .iter()
        .any(|(_, n)| n.eq_ignore_ascii_case(&executable))
    {
        return Err(Failure::Unsafe(format!("it has no {executable}")));
    }
    for (index, name) in names {
        let mut entry = archive
            .by_index(index)
            .map_err(|e| install(format!("cannot read {name}: {e}")))?;
        let relative: PathBuf = name.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
        let path = staging.join(relative);
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder)
                .map_err(|e| install(format!("cannot create {}: {e}", folder.display())))?;
        }
        let mut out = File::create_new(&path)
            .map_err(|e| install(format!("cannot write {}: {e}", path.display())))?;
        std::io::copy(&mut entry, &mut out)
            .and_then(|_| out.sync_all())
            .map_err(|e| install(format!("cannot extract {name}: {e}")))?;
    }
    Ok(())
}

/// Rename `staging` to `target`. An existing `target` (an earlier, broken install) is
/// renamed aside first and put back when the move fails, so `target` is always either the
/// old folder or the complete new one.
pub fn place(staging: &Path, target: &Path) -> Result<()> {
    ensure!(staging.is_dir(), "{} is missing", staging.display());
    if fs::symlink_metadata(target).is_err() {
        return fs::rename(staging, target).map_err(Into::into);
    }
    let aside = target.with_file_name(format!(".old-{}", uuid::Uuid::new_v4()));
    fs::rename(target, &aside)?;
    match fs::rename(staging, target) {
        Ok(()) => {
            let _ = fs::remove_dir_all(&aside);
            Ok(())
        }
        Err(error) => {
            let _ = fs::rename(&aside, target);
            Err(error.into())
        }
    }
}

/// A message from the install thread.
#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    Update(Update),
    Done(Outcome),
}

/// An install running on its own thread.
pub struct Running {
    pub messages: mpsc::Receiver<Message>,
    cancel: Arc<AtomicBool>,
}
impl Running {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}
impl Drop for Running {
    /// The app closes: the thread stops at its next read and keeps the partial file.
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Start `install` on a thread. `wake` is called after each message (the GUI repaints).
pub fn spawn(
    release: Release,
    data: PathBuf,
    options: Options,
    check: fn(&Path) -> Result<String>,
    wake: impl Fn() + Send + 'static,
) -> Running {
    let (send, messages) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    thread::Builder::new()
        .name("tool-download".into())
        .spawn(move || {
            let mut report = |update| {
                let _ = send.send(Message::Update(update));
                wake();
            };
            let outcome = install(&release, &data, &options, &flag, &mut report, &check);
            let _ = send.send(Message::Done(outcome));
            wake();
        })
        .expect("cannot start the download thread");
    Running { messages, cancel }
}

/// The real HandBrakeCLI check, for `spawn`.
pub fn check_handbrake(path: &Path) -> Result<String> {
    tools::check(Tool::HandBrake, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::BufRead,
        net::{TcpListener, TcpStream},
        sync::Mutex,
    };

    /// What the local server does with one request. `range` is the requested start.
    type Behaviour = Box<dyn Fn(&mut TcpStream, Option<u64>) + Send + Sync>;

    /// A plain HTTP/1.1 server on 127.0.0.1 for the download tests. It answers each request
    /// with the next behaviour (the last one repeats) and records the `Range` asked for.
    struct Server {
        url: String,
        ranges: Arc<Mutex<Vec<Option<u64>>>>,
    }
    impl Server {
        fn start(behaviours: Vec<Behaviour>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!(
                "http://127.0.0.1:{}/HandBrakeCLI.zip",
                listener.local_addr().unwrap().port()
            );
            let ranges = Arc::new(Mutex::new(Vec::new()));
            let seen = ranges.clone();
            thread::spawn(move || {
                for (served, stream) in listener.incoming().enumerate() {
                    let Ok(mut stream) = stream else { break };
                    let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
                    let mut range = None;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            break;
                        }
                        let line = line.trim_end();
                        if line.is_empty() {
                            break;
                        }
                        if let Some(value) = line
                            .to_ascii_lowercase()
                            .strip_prefix("range: bytes=")
                            .map(str::to_owned)
                        {
                            range = value.trim_end_matches('-').parse().ok();
                        }
                    }
                    seen.lock().unwrap().push(range);
                    let behaviour = &behaviours[served.min(behaviours.len() - 1)];
                    behaviour(&mut stream, range);
                    let _ = stream.flush();
                }
            });
            Self { url, ranges }
        }
        fn ranges(&self) -> Vec<Option<u64>> {
            self.ranges.lock().unwrap().clone()
        }
    }

    /// Send `body[from..]` (or all of it without range support), optionally only `limit`
    /// bytes of it before closing, with `delay` between 4 KiB chunks.
    fn serve(body: Vec<u8>, ranges: bool, limit: Option<usize>, delay: Duration) -> Behaviour {
        Box::new(move |stream, range| {
            let from = if ranges {
                range.unwrap_or(0) as usize
            } else {
                0
            };
            let head = if from > 0 {
                format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {from}-{}/{}\r\nConnection: close\r\n\r\n",
                    body.len() - from,
                    body.len() - 1,
                    body.len()
                )
            } else {
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
            };
            if stream.write_all(head.as_bytes()).is_err() {
                return;
            }
            let rest = &body[from..];
            let rest = &rest[..limit.unwrap_or(rest.len()).min(rest.len())];
            for chunk in rest.chunks(4096) {
                if stream.write_all(chunk).is_err() {
                    return;
                }
                if !delay.is_zero() {
                    thread::sleep(delay);
                }
            }
        })
    }
    fn status(code: u16) -> Behaviour {
        Box::new(move |stream, _| {
            let _ = write!(
                stream,
                "HTTP/1.1 {code} Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
        })
    }

    /// A release zip like HandBrake's: the executable, `doc\` (with 256 KiB that do not
    /// compress, so the download takes many reads) and an extra file that is not kept, plus
    /// any `extra` entries.
    fn release_zip(extra: &[&str]) -> Vec<u8> {
        let mut noise = Vec::with_capacity(256 * 1024);
        let mut x: u32 = 0x9e37_79b9;
        while noise.len() < 256 * 1024 {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            noise.extend_from_slice(&x.to_le_bytes());
        }
        let mut bytes = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut bytes);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            for (name, content) in [
                ("HandBrakeCLI.exe", b"fixture executable".as_slice()),
                ("doc/COPYING", b"GNU GENERAL PUBLIC LICENSE"),
                ("doc/LICENSE", b"license"),
                ("doc/NEWS.markdown", noise.as_slice()),
                ("unrelated.txt", b"not kept"),
            ] {
                zip.start_file(name, options).unwrap();
                zip.write_all(content).unwrap();
            }
            zip.add_directory("doc/empty/", options).unwrap();
            for name in extra {
                zip.start_file(*name, options).unwrap();
                zip.write_all(b"evil").unwrap();
            }
            zip.finish().unwrap();
        }
        bytes.into_inner()
    }
    fn hex(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
    fn release_for(url: &str, body: &[u8]) -> Release {
        Release {
            version: "1.11.2",
            file: "HandBrakeCLI-test.zip",
            // Leaked: `Release` holds 'static strings, like the pinned one.
            url: Box::leak(url.to_owned().into_boxed_str()),
            sha256: Box::leak(hex(body).into_boxed_str()),
            size: body.len() as u64,
        }
    }
    fn fast() -> Options {
        Options {
            connect_timeout: Duration::from_secs(5),
            read_timeout: Duration::from_secs(5),
            retries: 3,
            retry_delay: Duration::from_millis(10),
            progress_interval: Duration::ZERO,
        }
    }
    fn fake_check(path: &Path) -> Result<String> {
        ensure!(
            fs::read(path)? == b"fixture executable",
            "not the fixture executable"
        );
        Ok("1.11.2".into())
    }
    struct Run {
        outcome: Outcome,
        updates: Vec<Update>,
    }
    fn run(release: &Release, data: &Path, cancel: &AtomicBool) -> Run {
        let mut updates = Vec::new();
        let outcome = install(
            release,
            data,
            &fast(),
            cancel,
            &mut |u| updates.push(u),
            &fake_check,
        );
        Run { outcome, updates }
    }
    /// Every file below `root`, relative, with `/`.
    fn files(root: &Path) -> Vec<String> {
        let mut found: Vec<String> = walkdir::WalkDir::new(root)
            .into_iter()
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_file())
            .map(|e| {
                e.path()
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        found.sort();
        found
    }

    #[test]
    fn a_download_is_verified_extracted_checked_and_installed_with_progress() {
        let data = tempfile::tempdir().unwrap();
        let body = release_zip(&[]);
        let server = Server::start(vec![serve(
            body.clone(),
            true,
            None,
            Duration::from_millis(1),
        )]);
        let release = release_for(&server.url, &body);
        let result = run(&release, data.path(), &AtomicBool::new(false));
        let target = target(data.path(), &release);
        assert_eq!(
            result.outcome,
            Outcome::Installed {
                path: target.join(Tool::HandBrake.executable()),
                version: "1.11.2".into()
            }
        );
        // Only the executable and its documents; the zip is gone, no staging is left.
        assert_eq!(
            files(data.path()),
            [
                "tools/HandBrakeCLI/1.11.2/HandBrakeCLI.exe",
                "tools/HandBrakeCLI/1.11.2/doc/COPYING",
                "tools/HandBrakeCLI/1.11.2/doc/LICENSE",
                "tools/HandBrakeCLI/1.11.2/doc/NEWS.markdown",
            ]
        );
        let progress: Vec<u64> = result
            .updates
            .iter()
            .filter_map(|u| match u {
                Update::Progress {
                    received, total, ..
                } => {
                    assert_eq!(*total, body.len() as u64);
                    Some(*received)
                }
                _ => None,
            })
            .collect();
        assert!(progress.len() >= 3, "{progress:?}");
        assert!(progress.windows(2).all(|w| w[0] <= w[1]), "{progress:?}");
        assert_eq!(*progress.last().unwrap(), body.len() as u64);
        assert!(matches!(result.updates[0], Update::Started { from: 0, .. }));
        let order: Vec<&str> = result
            .updates
            .iter()
            .filter_map(|u| match u {
                Update::Downloaded { .. } => Some("downloaded"),
                Update::Verifying => Some("verifying"),
                Update::Extracting => Some("extracting"),
                _ => None,
            })
            .collect();
        assert_eq!(order, ["downloaded", "verifying", "extracting"]);
        assert_eq!(server.ranges(), [None]);
        // Discovery now finds it first.
        let search = tools::Search {
            data: data.path().to_path_buf(),
            ..tools::Search::default()
        };
        assert_eq!(
            tools::discover(Tool::HandBrake, &search).map(|c| c.source),
            Some(tools::Source::AppManaged)
        );
    }

    #[test]
    fn a_dropped_connection_resumes_with_a_range_and_a_server_without_ranges_restarts() {
        let body = release_zip(&[]);
        let half = body.len() / 2;
        // Resumes where the first connection ended.
        let data = tempfile::tempdir().unwrap();
        let server = Server::start(vec![
            serve(body.clone(), true, Some(half), Duration::ZERO),
            serve(body.clone(), true, None, Duration::ZERO),
        ]);
        let release = release_for(&server.url, &body);
        let result = run(&release, data.path(), &AtomicBool::new(false));
        assert!(
            matches!(result.outcome, Outcome::Installed { .. }),
            "{:?}",
            result.outcome
        );
        assert_eq!(server.ranges(), [None, Some(half as u64)]);
        assert!(result.updates.iter().any(|u| matches!(u,
            Update::Retrying { attempt: 1, from, error } if *from == half as u64 && error.contains("ended early"))));
        // A server that ignores Range sends everything again: the file starts over.
        let data = tempfile::tempdir().unwrap();
        let server = Server::start(vec![
            serve(body.clone(), false, Some(half), Duration::ZERO),
            serve(body.clone(), false, None, Duration::ZERO),
        ]);
        let release = release_for(&server.url, &body);
        let result = run(&release, data.path(), &AtomicBool::new(false));
        assert!(
            matches!(result.outcome, Outcome::Installed { .. }),
            "{:?}",
            result.outcome
        );
        assert_eq!(server.ranges(), [None, Some(half as u64)]);
        // A partial file of an earlier run (cancelled, app closed) is resumed.
        let data = tempfile::tempdir().unwrap();
        let server = Server::start(vec![serve(body.clone(), true, None, Duration::ZERO)]);
        let release = release_for(&server.url, &body);
        let part = part_path(data.path(), &release);
        fs::create_dir_all(part.parent().unwrap()).unwrap();
        fs::write(&part, &body[..1000]).unwrap();
        let result = run(&release, data.path(), &AtomicBool::new(false));
        assert!(matches!(result.outcome, Outcome::Installed { .. }));
        assert!(matches!(
            result.updates[0],
            Update::Started { from: 1000, .. }
        ));
        assert_eq!(server.ranges(), [Some(1000)]);
        assert!(!part.exists());
    }

    #[test]
    fn server_errors_and_truncated_bodies_fail_after_the_retries_and_keep_the_partial_file() {
        let body = release_zip(&[]);
        let data = tempfile::tempdir().unwrap();
        let server = Server::start(vec![status(503)]);
        let release = release_for(&server.url, &body);
        let result = run(&release, data.path(), &AtomicBool::new(false));
        let Outcome::Failed(Failure::Download(error)) = &result.outcome else {
            panic!("{:?}", result.outcome);
        };
        assert!(error.contains("503"), "{error}");
        assert_eq!(
            server.ranges().len(),
            4,
            "the first attempt and three retries"
        );
        assert!(!target(data.path(), &release).exists());
        // Not found is not retried.
        let server = Server::start(vec![status(404)]);
        let release = release_for(&server.url, &body);
        let result = run(&release, data.path(), &AtomicBool::new(false));
        assert!(
            matches!(&result.outcome, Outcome::Failed(Failure::Download(e)) if e.contains("404"))
        );
        assert_eq!(server.ranges().len(), 1);
        // Every connection ends early: the bytes received are kept for the next try.
        let data = tempfile::tempdir().unwrap();
        let server = Server::start(vec![serve(body.clone(), false, Some(100), Duration::ZERO)]);
        let release = release_for(&server.url, &body);
        let result = run(&release, data.path(), &AtomicBool::new(false));
        assert!(
            matches!(&result.outcome, Outcome::Failed(Failure::Download(e)) if e.contains("ended early")),
            "{:?}",
            result.outcome
        );
        assert_eq!(
            fs::metadata(part_path(data.path(), &release))
                .unwrap()
                .len(),
            100
        );
        assert!(
            !tools::handbrake_versions(data.path())
                .join("1.11.2")
                .exists()
        );
        // Plain HTTP to another computer is refused before connecting.
        let remote = Release {
            url: "http://example.com/HandBrakeCLI.zip",
            ..release
        };
        let result = run(&remote, data.path(), &AtomicBool::new(false));
        assert!(
            matches!(&result.outcome, Outcome::Failed(Failure::Download(e)) if e.contains("HTTPS"))
        );
    }

    #[test]
    fn cancel_stops_the_download_and_keeps_what_was_received() {
        let body = release_zip(&[]);
        let data = tempfile::tempdir().unwrap();
        let server = Server::start(vec![serve(
            body.clone(),
            true,
            None,
            Duration::from_millis(30),
        )]);
        let release = release_for(&server.url, &body);
        let cancel = AtomicBool::new(false);
        let mut updates = Vec::new();
        let outcome = install(
            &release,
            data.path(),
            &fast(),
            &cancel,
            &mut |u| {
                if matches!(u, Update::Progress { received, .. } if received > 0) {
                    cancel.store(true, Ordering::Relaxed);
                }
                updates.push(u);
            },
            &fake_check,
        );
        assert_eq!(outcome, Outcome::Cancelled);
        let kept = fs::metadata(part_path(data.path(), &release))
            .unwrap()
            .len();
        assert!(kept > 0 && kept < body.len() as u64, "{kept}");
        assert!(!target(data.path(), &release).exists());
        assert!(!updates.iter().any(|u| matches!(u, Update::Verifying)));
    }

    #[test]
    fn a_hash_mismatch_deletes_the_download_and_extracts_nothing() {
        let body = release_zip(&[]);
        let data = tempfile::tempdir().unwrap();
        let server = Server::start(vec![serve(body.clone(), true, None, Duration::ZERO)]);
        let release = Release {
            sha256: "0000000000000000000000000000000000000000000000000000000000000000",
            ..release_for(&server.url, &body)
        };
        let checked = AtomicBool::new(false);
        let mut updates = Vec::new();
        let outcome = install(
            &release,
            data.path(),
            &fast(),
            &AtomicBool::new(false),
            &mut |u| updates.push(u),
            &|_| {
                checked.store(true, Ordering::Relaxed);
                Ok("1.11.2".into())
            },
        );
        let Outcome::Failed(failure) = &outcome else {
            panic!("{outcome:?}");
        };
        assert_eq!(failure.event(), "tool_hash_mismatch");
        assert_eq!(
            failure,
            &Failure::HashMismatch {
                expected: release.sha256.into(),
                actual: hex(&body)
            }
        );
        assert!(failure.message().contains("SHA-256"));
        assert!(!checked.load(Ordering::Relaxed), "nothing ran");
        assert!(!updates.iter().any(|u| matches!(u, Update::Extracting)));
        assert_eq!(files(data.path()), Vec::<String>::new());
    }

    #[test]
    fn a_zip_with_a_path_outside_its_folder_or_without_the_executable_is_refused() {
        for (extra, reason) in [
            (&["../evil.txt"][..], "leaves its folder"),
            (&["doc/../../evil.txt"][..], "leaves its folder"),
            (&["/evil.txt"][..], "absolute"),
            (&["C:/evil.txt"][..], "absolute"),
        ] {
            let data = tempfile::tempdir().unwrap();
            let body = release_zip(extra);
            let server = Server::start(vec![serve(body.clone(), true, None, Duration::ZERO)]);
            let release = release_for(&server.url, &body);
            let result = run(&release, data.path(), &AtomicBool::new(false));
            let Outcome::Failed(Failure::Unsafe(error)) = &result.outcome else {
                panic!("{extra:?}: {:?}", result.outcome);
            };
            assert!(error.contains(reason), "{extra:?}: {error}");
            // Nothing was written: not the kept files, not beside the data folder.
            assert!(
                !tools::handbrake_versions(data.path())
                    .join("1.11.2")
                    .exists()
            );
            assert!(!data.path().join("evil.txt").exists());
            assert!(!data.path().parent().unwrap().join("evil.txt").exists());
            assert_eq!(
                fs::read_dir(tools::handbrake_versions(data.path()))
                    .unwrap()
                    .count(),
                0,
                "no staging folder is left"
            );
        }
        // Valid zip, wrong content.
        let data = tempfile::tempdir().unwrap();
        let mut bytes = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut bytes);
            zip.start_file("readme.txt", zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.finish().unwrap();
        }
        let body = bytes.into_inner();
        let server = Server::start(vec![serve(body.clone(), true, None, Duration::ZERO)]);
        let release = release_for(&server.url, &body);
        let result = run(&release, data.path(), &AtomicBool::new(false));
        assert!(
            matches!(&result.outcome, Outcome::Failed(Failure::Unsafe(e)) if e.contains("no HandBrakeCLI"))
        );
    }

    #[test]
    fn a_staged_executable_that_fails_its_check_is_not_installed() {
        let data = tempfile::tempdir().unwrap();
        let body = release_zip(&[]);
        let server = Server::start(vec![serve(body.clone(), true, None, Duration::ZERO)]);
        let release = release_for(&server.url, &body);
        for (check, expected) in [
            (
                (|_: &Path| -> Result<String> { anyhow::bail!("fixture: not a program") })
                    as fn(&Path) -> Result<String>,
                "not a program",
            ),
            (|_: &Path| Ok("1.9.0".to_owned()), "reports version 1.9.0"),
        ] {
            let outcome = install(
                &release,
                data.path(),
                &fast(),
                &AtomicBool::new(false),
                &mut |_| {},
                &check,
            );
            assert!(
                matches!(&outcome, Outcome::Failed(Failure::Install(e)) if e.contains(expected)),
                "{outcome:?}"
            );
            assert!(!target(data.path(), &release).exists());
        }
    }

    #[test]
    fn placing_replaces_an_earlier_folder_whole_or_keeps_it() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("1.11.2");
        let staging = root.path().join(".staging-a");
        fs::create_dir_all(&staging).unwrap();
        fs::write(staging.join("new.txt"), b"new").unwrap();
        place(&staging, &target).unwrap();
        assert_eq!(files(&target), ["new.txt"]);
        // A second install replaces the folder: nothing of the old one remains.
        fs::write(target.join("stale.txt"), b"old").unwrap();
        let staging = root.path().join(".staging-b");
        fs::create_dir_all(staging.join("doc")).unwrap();
        fs::write(staging.join("doc").join("COPYING"), b"gpl").unwrap();
        place(&staging, &target).unwrap();
        assert_eq!(files(&target), ["doc/COPYING"]);
        assert_eq!(
            fs::read_dir(root.path()).unwrap().count(),
            1,
            "no .old folder left"
        );
        // A failed move (the staging folder is gone) keeps the installed folder as it was.
        assert!(place(&root.path().join(".staging-gone"), &target).is_err());
        assert_eq!(files(&target), ["doc/COPYING"]);
        // Leftovers of a crashed install are removed at the next one.
        fs::create_dir_all(root.path().join(".staging-c")).unwrap();
        fs::create_dir_all(root.path().join(".old-d")).unwrap();
        remove_leftovers(root.path());
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    }

    #[test]
    fn spawn_reports_from_its_own_thread_and_cancel_stops_it() {
        let data = tempfile::tempdir().unwrap();
        let body = release_zip(&[]);
        let server = Server::start(vec![serve(
            body.clone(),
            true,
            None,
            Duration::from_millis(20),
        )]);
        let release = release_for(&server.url, &body);
        let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = wakes.clone();
        let running = spawn(
            release,
            data.path().to_path_buf(),
            fast(),
            fake_check,
            move || {
                counted.fetch_add(1, Ordering::Relaxed);
            },
        );
        // Wait for the first progress, then cancel: the thread stops.
        loop {
            match running
                .messages
                .recv_timeout(Duration::from_secs(10))
                .unwrap()
            {
                Message::Update(Update::Progress { received, .. }) if received > 0 => break,
                Message::Done(outcome) => panic!("{outcome:?}"),
                _ => {}
            }
        }
        running.cancel();
        assert!(running.cancelled());
        let last =
            std::iter::from_fn(|| running.messages.recv_timeout(Duration::from_secs(10)).ok())
                .last()
                .unwrap();
        assert_eq!(last, Message::Done(Outcome::Cancelled));
        assert!(wakes.load(Ordering::Relaxed) > 1);
    }

    #[test]
    fn only_https_or_loopback_http_is_accepted() {
        assert_eq!(loopback("https://github.com/x.zip"), Some(false));
        assert_eq!(loopback("http://127.0.0.1:8080/x.zip"), Some(true));
        assert_eq!(loopback("http://localhost/x.zip"), Some(true));
        assert_eq!(loopback("http://example.com/x.zip"), None);
        assert_eq!(loopback("http://127.0.0.1.example.com/x.zip"), None);
        assert_eq!(loopback("ftp://127.0.0.1/x.zip"), None);
    }

    /// Downloads the pinned asset from GitHub into a temporary folder, verifies it, extracts
    /// it and runs `--version`. `cargo test --lib -- --ignored real_handbrake_download`.
    #[test]
    #[ignore]
    #[cfg(windows)]
    fn real_handbrake_download_installs_the_pinned_release() {
        let data = tempfile::tempdir().unwrap();
        let mut last = None;
        let outcome = install(
            &tools::HANDBRAKE,
            data.path(),
            &Options::default(),
            &AtomicBool::new(false),
            &mut |u| last = Some(u),
            &check_handbrake,
        );
        let Outcome::Installed { path, version } = outcome else {
            panic!("{outcome:?}");
        };
        assert_eq!(version, tools::HANDBRAKE.version);
        assert_eq!(check_handbrake(&path).unwrap(), tools::HANDBRAKE.version);
        assert!(path.with_file_name("doc").join("COPYING").is_file());
        assert!(!part_path(data.path(), &tools::HANDBRAKE).exists());
        assert_eq!(last, Some(Update::Extracting));
    }
}
