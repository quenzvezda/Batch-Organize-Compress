use crate::{image_convert, model::*};
use anyhow::{Context, Result, ensure};
use std::{
    collections::VecDeque,
    fs::File,
    io::{Read, Write},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::Instant,
};

/// The engine owns this handle: a converter or helper process, or a copy or image
/// conversion running on a worker thread. Drop also stops it (and reaps a process) on
/// error paths.
pub struct Conversion(Task);

/// Called by a copy or image worker thread when it has ended, so the engine collects the
/// result at once instead of at its next poll. Processes are still polled.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// Runs on a worker thread around its work: below-normal CPU priority first, then the work,
/// then `finished` and `wake`, so `done` is true by the time the engine is woken.
pub(crate) fn worker<T: Send + 'static>(
    name: &str,
    finished: Arc<AtomicBool>,
    wake: Option<Wake>,
    work: impl FnOnce() -> T + Send + 'static,
) -> std::io::Result<thread::JoinHandle<T>> {
    thread::Builder::new().name(name.into()).spawn(move || {
        crate::parallel::below_normal();
        // Also on a panic, so the engine collects the failure without waiting for a poll.
        struct Done(Arc<AtomicBool>, Option<Wake>);
        impl Drop for Done {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
                if let Some(wake) = &self.1 {
                    wake();
                }
            }
        }
        let _done = Done(finished, wake);
        work()
    })
}

enum Task {
    Process(Process),
    Copy(Copy),
    Image(ImageJob),
}

struct Process {
    child: Child,
    /// The first process of a pipeline, whose stdout feeds `child`'s stdin (a compressed tar:
    /// one 7-Zip decompresses, the other unpacks the tar). Same job object and output tail.
    upstream: Option<Child>,
    #[cfg(windows)]
    job: Option<std::os::windows::io::OwnedHandle>,
    tail: Arc<Mutex<VecDeque<u8>>>,
    /// Bytes of output received so far, to notice a tool that stopped making progress.
    received: Arc<AtomicU64>,
    readers: Vec<thread::JoinHandle<()>>,
}

fn drain(
    mut stream: impl Read + Send + 'static,
    tail: Arc<Mutex<VecDeque<u8>>>,
    received: Arc<AtomicU64>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut bytes = [0; 2048];
        while let Ok(n) = stream.read(&mut bytes) {
            if n == 0 {
                break;
            }
            received.fetch_add(n as u64, Ordering::Relaxed);
            if let Ok(mut buffer) = tail.lock() {
                buffer.extend(&bytes[..n]);
                while buffer.len() > 16384 {
                    buffer.pop_front();
                }
            }
        }
    })
}

impl Conversion {
    /// The process ID; `None` for a copy or an image, which run inside the app.
    pub fn id(&self) -> Option<u32> {
        match &self.0 {
            Task::Process(p) => Some(p.child.id()),
            Task::Copy(_) | Task::Image(_) => None,
        }
    }
    pub fn spawn(job: &Job, config: &Config) -> Result<Self> {
        Self::spawn_with(job, config, None)
    }
    /// Like `spawn`; a copy or an image calls `wake` once its thread has ended.
    pub fn spawn_with(job: &Job, config: &Config, wake: Option<Wake>) -> Result<Self> {
        let mut command = match job.kind {
            Kind::Copy => return Copy::start(job, wake).map(|copy| Self(Task::Copy(copy))),
            Kind::Archive => anyhow::bail!("Archives are extracted through archive::Archiver"),
            Kind::Image => {
                return ImageJob::start(job, config, wake, None).map(|i| Self(Task::Image(i)));
            }
            Kind::Video => {
                let preset: serde_json::Value =
                    serde_json::from_reader(std::fs::File::open(&config.preset)?)?;
                let name = preset["PresetList"][0]["PresetName"]
                    .as_str()
                    .context("Preset JSON must contain PresetList[0].PresetName")?;
                let mut c = Command::new(&config.handbrake);
                c.arg("-i")
                    .arg(&job.input)
                    .arg("-o")
                    .arg(&job.staging)
                    .arg("--preset-import-file")
                    .arg(&config.preset)
                    .arg("--preset")
                    .arg(name)
                    .stdin(Stdio::null());
                c
            }
        };
        let active = Process::start(&mut command).context("Cannot launch conversion executable")?;
        Ok(Self(Task::Process(active)))
    }
    /// Run any helper tool (e.g. 7-Zip) with the same handling as a
    /// converter: Windows job object, drained output, stop and reap. Stdin must be set.
    pub fn start(command: &mut Command) -> Result<Self> {
        Process::start(command).map(|p| Self(Task::Process(p)))
    }
    /// An image conversion whose worker thread first runs `prepare` (the engine's checks of
    /// the source, the output and the staging file), so none of that file system work runs on
    /// the engine's thread. `prepare` returning true means the output is already published
    /// from this staging file (a crash before its checkpoint): the conversion is skipped and
    /// the staging file left as it is.
    pub fn spawn_image(
        job: &Job,
        config: &Config,
        wake: Option<Wake>,
        prepare: impl FnOnce() -> Result<bool> + Send + 'static,
    ) -> Result<Self> {
        ImageJob::start(job, config, wake, Some(Box::new(prepare))).map(|i| Self(Task::Image(i)))
    }
    /// Like `start`, with `input` written to the process's stdin, which is then closed. For a
    /// secret that must not appear on the command line; a second read gets end of input.
    pub fn start_with_input(command: &mut Command, input: &[u8]) -> Result<Self> {
        let mut process = Process::start(command.stdin(Stdio::piped()))?;
        let written = match process.child.stdin.take() {
            Some(mut stdin) => stdin.write_all(input).and_then(|_| stdin.flush()),
            None => Err(std::io::ErrorKind::BrokenPipe.into()),
        };
        if let Err(error) = written {
            let _ = process.stop();
            return Err(error).context("Cannot pass input to the process");
        }
        Ok(Self(Task::Process(process)))
    }
    /// Run `upstream | downstream` as one task: `upstream`'s stdout becomes `downstream`'s
    /// stdin. Both share the job object, so stopping ends both; both outputs go to the tail.
    /// `upstream` must have its stdin set; `downstream`'s stdin is replaced.
    pub fn pipe(upstream: &mut Command, downstream: &mut Command) -> Result<Self> {
        Process::pipe(upstream, downstream).map(|p| Self(Task::Process(p)))
    }
    /// True once the process (every process of a pipeline) exited or the copy ended;
    /// `finish` then collects the result.
    pub fn done(&mut self) -> Result<bool> {
        match &mut self.0 {
            Task::Process(p) => Ok(p.child.try_wait()?.is_some()
                && match &mut p.upstream {
                    Some(upstream) => upstream.try_wait()?.is_some(),
                    None => true,
                }),
            Task::Copy(c) => Ok(c.worker.is_none() || c.finished.load(Ordering::Acquire)),
            Task::Image(i) => Ok(i.worker.is_none() || i.finished.load(Ordering::Acquire)),
        }
    }
    /// Ask a copy or image conversion to stop without waiting for it (it ends after its
    /// current buffer or step); `stop` then waits. Several jobs stop at the same time this
    /// way. A process is only ended by `stop`.
    pub fn cancel(&self) {
        match &self.0 {
            Task::Process(_) => {}
            Task::Copy(c) => c.stop.store(true, Ordering::Relaxed),
            Task::Image(i) => i.cancel.store(true, Ordering::Relaxed),
        }
    }
    /// Latest HandBrake progress line in the captured output, or the copied share.
    pub fn progress(&self) -> Option<VideoProgress> {
        match &self.0 {
            Task::Process(_) => parse_progress(&self.output()),
            Task::Copy(c) => c.progress(),
            Task::Image(_) => None,
        }
    }
    /// What a finished image conversion produced, once `finish` collected it. `None` also
    /// when it found its output already published (`spawn_image`).
    pub fn image_outcome(&self) -> Option<&image_convert::Outcome> {
        match &self.0 {
            Task::Image(i) => i.outcome.as_ref(),
            _ => None,
        }
    }
    pub fn output(&self) -> String {
        let Task::Process(p) = &self.0 else {
            return String::new();
        };
        p.tail
            .lock()
            .map(|v| String::from_utf8_lossy(&v.iter().copied().collect::<Vec<_>>()).into_owned())
            .unwrap_or_default()
    }
    /// Bytes of output the process has written so far; 0 for a copy or an image.
    pub fn output_len(&self) -> u64 {
        match &self.0 {
            Task::Process(p) => p.received.load(Ordering::Relaxed),
            Task::Copy(_) | Task::Image(_) => 0,
        }
    }
    /// Wait for the process (every process of a pipeline) and collect its output. The exit
    /// code of a pipeline is the first one that is not 0, upstream first: a failed
    /// decompression hands the unpacking side a short stream that it may accept. `None`
    /// when a process ended without a code.
    pub fn exit_code(&mut self) -> Result<Option<i32>> {
        let Task::Process(process) = &mut self.0 else {
            anyhow::bail!("Only a process has an exit code");
        };
        let upstream = match &mut process.upstream {
            Some(upstream) => Some(upstream.wait()?.code()),
            None => None,
        };
        let status = process.child.wait()?;
        for reader in process.readers.drain(..) {
            let _ = reader.join();
        }
        Ok(match upstream {
            Some(code) if code != Some(0) => code,
            _ => status.code(),
        })
    }
    pub fn finish(&mut self) -> Result<()> {
        let process = match &mut self.0 {
            Task::Process(p) => p,
            Task::Copy(c) => return c.finish(),
            Task::Image(i) => return i.finish(),
        };
        if let Some(upstream) = &mut process.upstream {
            let status = upstream.wait()?;
            ensure!(status.success(), "The first process exited with {status}");
        }
        let status = process.child.wait()?;
        for reader in process.readers.drain(..) {
            let _ = reader.join();
        }
        ensure!(
            status.success(),
            "Conversion exited with {status}: {}",
            self.output()
        );
        Ok(())
    }
    /// Stop now: reap the process, or end the copy or image conversion and close its file,
    /// so the caller can remove the partial staging file. An image conversion ends after
    /// its current step (read, decode, resize, encode or write).
    pub fn stop(&mut self) -> Result<()> {
        match &mut self.0 {
            Task::Process(p) => p.stop(),
            Task::Copy(c) => {
                c.stop();
                Ok(())
            }
            Task::Image(i) => {
                i.stop();
                Ok(())
            }
        }
    }
}

/// Hide the console window a console tool would otherwise open.
fn no_window(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    #[cfg(not(windows))]
    let _ = command;
}

impl Process {
    fn new(child: Child) -> Self {
        Self {
            child,
            upstream: None,
            #[cfg(windows)]
            job: None,
            tail: Arc::new(Mutex::new(VecDeque::new())),
            received: Arc::new(AtomicU64::new(0)),
            readers: Vec::new(),
        }
    }
    fn start(command: &mut Command) -> Result<Self> {
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        no_window(command);
        let mut active = Self::new(command.spawn()?);
        #[cfg(windows)]
        {
            active.job = Some(windows_job(&active.child)?);
        }
        active.drain_child();
        Ok(active)
    }
    fn pipe(upstream: &mut Command, downstream: &mut Command) -> Result<Self> {
        upstream.stdout(Stdio::piped()).stderr(Stdio::piped());
        no_window(upstream);
        let mut first = upstream.spawn()?;
        // Reap `first` on every error below; closing the job alone would leave it unwaited.
        let abandon = |first: &mut Child| {
            let _ = first.kill();
            let _ = first.wait();
        };
        #[cfg(windows)]
        let job = match windows_job(&first) {
            Ok(job) => job,
            Err(error) => {
                abandon(&mut first);
                return Err(error);
            }
        };
        let Some(stream) = first.stdout.take() else {
            abandon(&mut first);
            anyhow::bail!("Missing pipeline output");
        };
        downstream
            .stdin(Stdio::from(stream))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        no_window(downstream);
        let child = match downstream.spawn() {
            Ok(child) => child,
            Err(error) => {
                abandon(&mut first);
                return Err(error.into());
            }
        };
        let mut active = Self::new(child);
        if let Some(stderr) = first.stderr.take() {
            let reader = drain(stderr, active.tail.clone(), active.received.clone());
            active.readers.push(reader);
        }
        active.upstream = Some(first);
        #[cfg(windows)]
        {
            let assigned = assign(&job, &active.child);
            active.job = Some(job);
            if let Err(error) = assigned {
                let _ = active.stop();
                return Err(error);
            }
        }
        active.drain_child();
        Ok(active)
    }
    fn drain_child(&mut self) {
        let streams: [Option<Box<dyn Read + Send>>; 2] = [
            self.child.stdout.take().map(|s| Box::new(s) as _),
            self.child.stderr.take().map(|s| Box::new(s) as _),
        ];
        for stream in streams.into_iter().flatten() {
            let reader = drain(stream, self.tail.clone(), self.received.clone());
            self.readers.push(reader);
        }
    }
    fn stop(&mut self) -> Result<()> {
        // Close the process group first, including any descendants holding pipes.
        #[cfg(windows)]
        {
            self.job.take();
        }
        for child in self.upstream.iter_mut().chain([&mut self.child]) {
            if child.try_wait()?.is_none() {
                child.kill()?;
            }
            child.wait()?;
        }
        for reader in self.readers.drain(..) {
            let _ = reader.join();
        }
        Ok(())
    }
}

/// Exit code and output of a short tool run, captured whole.
#[derive(Debug, Clone)]
pub struct Captured {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// Run a short tool invocation without a console window and capture its output. Stdin
/// receives `input` and is then closed, or is closed from the start. A spawn failure keeps
/// its `std::io::Error` (e.g. `NotFound`) as the error source. A run longer than `timeout`
/// is killed and reported as an error.
pub fn capture(
    command: &mut Command,
    input: Option<&[u8]>,
    timeout: std::time::Duration,
) -> Result<Captured> {
    capture_until(command, input, timeout, &AtomicBool::new(false))
}

/// `capture` that also ends when `stop` is set: the process is killed and reaped, and the
/// run is reported as an error, as for a timeout.
pub fn capture_until(
    command: &mut Command,
    input: Option<&[u8]>,
    timeout: std::time::Duration,
    stop: &AtomicBool,
) -> Result<Captured> {
    command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    no_window(command);
    let program = command.get_program().to_string_lossy().into_owned();
    let mut child = command
        .spawn()
        .with_context(|| format!("Cannot run {program}"))?;
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        // A tool that exits without reading leaves a broken pipe; its exit code tells why.
        let _ = stdin.write_all(input);
    }
    let read = |stream: Option<Box<dyn Read + Send>>| {
        thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut stream) = stream {
                let _ = stream.read_to_end(&mut bytes);
            }
            String::from_utf8_lossy(&bytes).into_owned()
        })
    };
    let stdout = read(child.stdout.take().map(|s| Box::new(s) as _));
    let stderr = read(child.stderr.take().map(|s| Box::new(s) as _));
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if stop.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("{program} was stopped");
        }
        if started.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("{program} did not finish within {}s", timeout.as_secs());
        }
        thread::sleep(std::time::Duration::from_millis(10));
    };
    Ok(Captured {
        code: status.code(),
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
    })
}

/// Bytes per read. Force stop waits for at most one buffer to be written.
const COPY_BUFFER: usize = 1 << 20;

/// Copies a source into its staging file on a worker thread, so a large file neither
/// blocks the engine's command handling nor delays Force stop beyond one buffer.
struct Copy {
    worker: Option<thread::JoinHandle<Result<()>>>,
    /// Set by the thread when it has ended.
    finished: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    copied: Arc<AtomicU64>,
    total: u64,
    started: Instant,
}

impl Copy {
    /// Copy `job.input` byte for byte. The staging file gets the source's modified time,
    /// as legacy `copy2` gave it, and is flushed to disk before the copy counts as done.
    fn start(job: &Job, wake: Option<Wake>) -> Result<Self> {
        let source = File::open(&job.input).context("Cannot open the source file")?;
        let target = File::options()
            .write(true)
            .create_new(true)
            .open(&job.staging)
            .context("Cannot create the staging file")?;
        let (input, size, modified) = (job.input.clone(), job.source_size, job.source_modified);
        let time = job.source_time()?;
        Self::spawn(source, target, size, wake, move |target| {
            ensure!(
                target.metadata()?.len() == size
                    && crate::planner::fingerprint(&input)? == (size, modified),
                "The source changed while it was copied: {}",
                input.display()
            );
            target
                .set_modified(time)
                .context("Cannot keep the source's modified time")
        })
    }
    fn spawn(
        mut source: impl Read + Send + 'static,
        mut target: File,
        total: u64,
        wake: Option<Wake>,
        check: impl FnOnce(&File) -> Result<()> + Send + 'static,
    ) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let copied = Arc::new(AtomicU64::new(0));
        let finished = Arc::new(AtomicBool::new(false));
        let (stopped, count) = (stop.clone(), copied.clone());
        let worker = worker("copy", finished.clone(), wake, move || {
            let mut buffer = vec![0; COPY_BUFFER];
            loop {
                ensure!(!stopped.load(Ordering::Relaxed), "The copy was stopped");
                let n = match source.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e).context("Cannot read the source file"),
                };
                target
                    .write_all(&buffer[..n])
                    .context("Cannot write the staging file")?;
                count.fetch_add(n as u64, Ordering::Relaxed);
            }
            check(&target)?;
            target.sync_all().context("Cannot flush the staging file")
        })
        .context("Cannot start the copy")?;
        Ok(Self {
            worker: Some(worker),
            finished,
            stop,
            copied,
            total,
            started: Instant::now(),
        })
    }
    /// Share copied so far, with an estimate once a second of copying has passed.
    fn progress(&self) -> Option<VideoProgress> {
        let copied = self.copied.load(Ordering::Relaxed).min(self.total);
        if copied == 0 {
            return None;
        }
        let elapsed = self.started.elapsed().as_secs_f64();
        let left = (self.total - copied) as f64;
        Some(VideoProgress {
            task: 1,
            tasks: 1,
            // Tenths of a percent, so the engine does not send an update for every buffer.
            percent: (copied as f64 * 1000.0 / self.total as f64).floor() as f32 / 10.0,
            fps: None,
            avg_fps: None,
            eta_seconds: (elapsed >= 1.0).then(|| (elapsed * left / copied as f64).ceil() as u64),
        })
    }
    fn finish(&mut self) -> Result<()> {
        self.worker
            .take()
            .context("The copy was already collected")?
            .join()
            .map_err(|_| anyhow::anyhow!("The copy thread panicked"))?
    }
    /// Returns once the worker has closed the staging file.
    fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Converts an image into its staging JPEG on a worker thread (`image_convert::convert`),
/// so a large picture neither blocks the engine's command handling nor needs a process.
struct ImageJob {
    /// `Ok(None)`: the output was already published, nothing was converted.
    worker: Option<thread::JoinHandle<Result<Option<image_convert::Outcome>>>>,
    /// Set by the thread when it has ended.
    finished: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
    outcome: Option<image_convert::Outcome>,
}

/// Checks a worker runs before its conversion (`Conversion::spawn_image`).
type Prepare = Box<dyn FnOnce() -> Result<bool> + Send>;

impl ImageJob {
    fn start(
        job: &Job,
        config: &Config,
        wake: Option<Wake>,
        prepare: Option<Prepare>,
    ) -> Result<Self> {
        let (input, output) = (job.input.clone(), job.staging.clone());
        let (quality, [width, height]) = (config.quality, config.resolution);
        let cancel = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let worker = worker("image-convert", finished.clone(), wake, move || {
            if let Some(prepare) = prepare
                && prepare()?
            {
                return Ok(None);
            }
            image_convert::convert(&input, &output, quality, (width, height), &stop).map(Some)
        })
        .context("Cannot start the image conversion")?;
        Ok(Self {
            worker: Some(worker),
            finished,
            cancel,
            outcome: None,
        })
    }
    fn finish(&mut self) -> Result<()> {
        let worker = self
            .worker
            .take()
            .context("The image conversion was already collected")?;
        // A panicking decoder fails this image only; the message says what went wrong.
        let outcome = worker.join().map_err(|panic| {
            let message = panic
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_default();
            anyhow::anyhow!("The image decoder failed unexpectedly: {message}")
        })??;
        self.outcome = outcome;
        Ok(())
    }
    /// Returns once the worker ended, so no file of the conversion is open any more.
    fn stop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Add another process to a kill-on-close job object.
#[cfg(windows)]
fn assign(job: &std::os::windows::io::OwnedHandle, child: &Child) -> Result<()> {
    use std::os::windows::io::AsRawHandle;
    // SAFETY: both handles are valid and owned for the duration of the call.
    let assigned = unsafe {
        windows_sys::Win32::System::JobObjects::AssignProcessToJobObject(
            job.as_raw_handle(),
            child.as_raw_handle(),
        )
    };
    ensure!(
        assigned != 0,
        "Cannot attach converter to job: {}",
        std::io::Error::last_os_error()
    );
    Ok(())
}

#[cfg(windows)]
fn windows_job(child: &Child) -> Result<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::JobObjects::*;
    // SAFETY: handles are valid for these calls, buffers have the required size,
    // and OwnedHandle closes the uniquely owned job handle on every return path.
    unsafe {
        let raw = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        ensure!(
            !raw.is_null(),
            "Cannot create Windows converter job: {}",
            std::io::Error::last_os_error()
        );
        let handle = OwnedHandle::from_raw_handle(raw);
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        ensure!(
            SetInformationJobObject(
                raw,
                JobObjectExtendedLimitInformation,
                &limits as *const _ as *const _,
                std::mem::size_of_val(&limits) as u32
            ) != 0,
            "Cannot set converter job limits: {}",
            std::io::Error::last_os_error()
        );
        ensure!(
            AssignProcessToJobObject(raw, child.as_raw_handle()) != 0,
            "Cannot attach converter to job: {}",
            std::io::Error::last_os_error()
        );
        Ok(handle)
    }
}

impl Drop for Conversion {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

const PROGRESS: &str = "Encoding: task ";

/// Parse the newest complete HandBrakeCLI progress line, e.g.
/// `Encoding: task 1 of 1, 45.30 % (120.05 fps, avg 110.33 fps, ETA 00h01m23s)`.
///
/// HandBrake rewrites the line with a carriage return, and pipe reads can split it, so
/// the newest line is only trusted once it is terminated or carries its closing parenthesis.
pub fn parse_progress(text: &str) -> Option<VideoProgress> {
    text.rmatch_indices(PROGRESS)
        .take(4)
        .find_map(|(start, _)| {
            let rest = &text[start + PROGRESS.len()..];
            let end = rest.find(['\r', '\n']);
            let line = &rest[..end.unwrap_or(rest.len())];
            if end.is_none() && !line.contains(')') {
                return None;
            }
            parse_line(line)
        })
}

fn parse_line(line: &str) -> Option<VideoProgress> {
    let (task, rest) = line.split_once(" of ")?;
    let (tasks, rest) = rest.split_once(',')?;
    let (percent, rest) = rest.split_once('%')?;
    let mut progress = VideoProgress {
        task: task.trim().parse().ok()?,
        tasks: tasks.trim().parse().ok()?,
        percent: percent.trim().parse().ok()?,
        fps: None,
        avg_fps: None,
        eta_seconds: None,
    };
    if let Some((_, stats)) = rest.split_once('(') {
        let stats = stats.split_once(')')?.0;
        for part in stats.split(',').map(str::trim) {
            if let Some(eta) = part.strip_prefix("ETA ") {
                progress.eta_seconds = parse_eta(eta);
            } else if let Some(avg) = part.strip_prefix("avg ") {
                progress.avg_fps = avg.strip_suffix(" fps")?.trim().parse().ok();
            } else if let Some(fps) = part.strip_suffix(" fps") {
                progress.fps = fps.trim().parse().ok();
            }
        }
    }
    Some(progress)
}

/// `00h01m23s` -> 83.
fn parse_eta(text: &str) -> Option<u64> {
    let (hours, rest) = text.split_once('h')?;
    let (minutes, rest) = rest.split_once('m')?;
    let seconds = rest.strip_suffix('s')?;
    Some(
        hours.parse::<u64>().ok()? * 3600
            + minutes.parse::<u64>().ok()? * 60
            + seconds.parse::<u64>().ok()?,
    )
}

#[cfg(test)]
impl Conversion {
    /// A process that prints `stderr` and exits with `code`, standing in for a helper tool.
    pub(crate) fn exit_fixture(code: i32, stderr: &str) -> Self {
        Self::start(
            Command::new("python")
                .args([
                    "-c",
                    "import sys; sys.stderr.write(sys.argv[1]); sys.exit(int(sys.argv[2]))",
                ])
                .arg(stderr)
                .arg(code.to_string())
                .stdin(Stdio::null()),
        )
        .unwrap()
    }
    /// A process that prints `stdout` and then runs until stopped, like a tool in progress.
    pub(crate) fn printing_fixture(stdout: &str) -> Self {
        Self::start(
            Command::new("python")
                .args([
                    "-c",
                    "import sys,time; sys.stdout.write(sys.argv[1]); sys.stdout.flush(); time.sleep(30)",
                ])
                .arg(stdout)
                .stdin(Stdio::null()),
        )
        .unwrap()
    }
    pub(crate) fn sleeping_fixture() -> Self {
        let mut command = Command::new("python");
        command
            .args(["-c", "import time; time.sleep(30)"])
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        let child = command.spawn().unwrap();
        #[cfg(windows)]
        let job = Some(windows_job(&child).unwrap());
        let mut process = Process::new(child);
        #[cfg(windows)]
        {
            process.job = job;
        }
        Self(Task::Process(process))
    }
    /// An image conversion that has written part of `staging` and runs until it is stopped,
    /// like a large picture in the middle of a step.
    pub(crate) fn unfinished_image_fixture(staging: &std::path::Path) -> Self {
        let staging = staging.to_path_buf();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let finished = Arc::new(AtomicBool::new(false));
        let worker = worker("image-fixture", finished.clone(), None, move || {
            let _partial = File::create_new(&staging).unwrap();
            while !stop.load(Ordering::Relaxed) {
                thread::sleep(std::time::Duration::from_millis(5));
            }
            anyhow::bail!(image_convert::STOPPED)
        })
        .unwrap();
        Self(Task::Image(ImageJob {
            worker: Some(worker),
            finished,
            cancel,
            outcome: None,
        }))
    }
    /// A copy into `staging` of `total` bytes that arrive slowly (about 6 MB/s), so a test
    /// can stop it halfway.
    pub(crate) fn slow_copy_fixture(staging: &std::path::Path, total: u64) -> Self {
        struct Slow(u64);
        impl Read for Slow {
            fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
                thread::sleep(std::time::Duration::from_millis(10));
                let n = buffer.len().min(65536).min(self.0 as usize);
                buffer[..n].fill(7);
                self.0 -= n as u64;
                Ok(n)
            }
        }
        let target = File::create_new(staging).unwrap();
        Self(Task::Copy(
            Copy::spawn(Slow(total), target, total, None, |_| Ok(())).unwrap(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_full_progress_line() {
        let text =
            "x264 log\rEncoding: task 1 of 1, 45.30 % (120.05 fps, avg 110.33 fps, ETA 00h01m23s)";
        let p = parse_progress(text).unwrap();
        assert_eq!((p.task, p.tasks), (1, 1));
        assert!((p.percent - 45.3).abs() < 0.001);
        assert_eq!(p.fps, Some(120.05));
        assert_eq!(p.avg_fps, Some(110.33));
        assert_eq!(p.eta_seconds, Some(83));
        assert!((p.fraction() - 0.453).abs() < 0.001);
    }
    #[test]
    fn early_line_without_stats_needs_a_terminator() {
        assert!(parse_progress("Encoding: task 1 of 1, 0.52 %").is_none());
        let p =
            parse_progress("Encoding: task 1 of 1, 0.52 %\rEncoding: task 1 of 1, 0.6").unwrap();
        assert!((p.percent - 0.52).abs() < 0.001);
        assert_eq!(p.fps, None);
    }
    #[test]
    fn partial_newest_line_falls_back_to_previous_update() {
        let text = "\rEncoding: task 1 of 1, 10.00 % (90.00 fps, avg 88.00 fps, ETA 00h02m00s)\rEncoding: task 1 of 1, 11.00 % (91.0";
        let p = parse_progress(text).unwrap();
        assert!((p.percent - 10.0).abs() < 0.001);
        assert_eq!(p.eta_seconds, Some(120));
    }
    #[test]
    fn multi_pass_fraction_counts_finished_passes() {
        let p = parse_progress(
            "\rEncoding: task 2 of 2, 50.00 % (60.00 fps, avg 60.00 fps, ETA 00h00m30s)\r",
        )
        .unwrap();
        assert!((p.fraction() - 0.75).abs() < 0.001);
    }
    #[test]
    fn parses_captured_handbrake_cli_output() {
        // Verbatim stdout from HandBrakeCLI 1.x with the bundled NVENC preset: stats only
        // appear after a few seconds, and Muxing follows the last progress line.
        let early = "\rEncoding: task 1 of 1, 0.31 %\rEncoding: task 1 of 1, 0.93 %\rEncoding: task 1 of 1, 1.35 %";
        assert!((parse_progress(early).unwrap().percent - 0.93).abs() < 0.001);
        let late = "\rEncoding: task 1 of 1, 51.35 % (136.86 fps, avg 138.22 fps, ETA 00h00m25s)\rEncoding: task 1 of 1, 99.99 % (137.11 fps, avg 137.43 fps, ETA 00h00m01s)\rMuxing: this may take awhile...\r\n";
        let p = parse_progress(late).unwrap();
        assert!((p.percent - 99.99).abs() < 0.001);
        assert_eq!(p.fps, Some(137.11));
        assert_eq!(p.eta_seconds, Some(1));
    }
    #[test]
    fn ignores_output_without_progress() {
        let text = "[12:00:00] hb_init: starting libhb thread\nMuxing: this may take awhile...";
        assert!(parse_progress(text).is_none());
    }
    #[test]
    fn stop_reaps_a_live_converter() {
        let mut conversion = Conversion::sleeping_fixture();
        assert!(!conversion.done().unwrap());
        conversion.stop().unwrap();
        assert!(conversion.done().unwrap());
        conversion.stop().unwrap(); // Cleanup is idempotent.
    }
    #[test]
    #[cfg(windows)]
    fn closing_the_job_handle_terminates_the_converter() {
        let mut conversion = Conversion::sleeping_fixture();
        let Task::Process(process) = &mut conversion.0 else {
            unreachable!()
        };
        let started = std::time::Instant::now();
        drop(process.job.take());
        process.child.wait().unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }
    /// A copy job in a fresh folder: `size` bytes of source, modified in 2001.
    fn copy_job(root: &std::path::Path, size: usize) -> Job {
        let input = root.join("source.bin");
        std::fs::write(&input, vec![42u8; size]).unwrap();
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        File::options()
            .write(true)
            .open(&input)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let (source_size, source_modified) = crate::planner::fingerprint(&input).unwrap();
        Job {
            id: uuid::Uuid::new_v4(),
            input,
            output: root.join("out.bin"),
            staging: root.join("staging.copy"),
            kind: Kind::Copy,
            state: JobState::Pending,
            source_size,
            source_modified,
            step: Step::Convert,
            creation_time: None,
            creation_tag: None,
            archive: None,
            failure: None,
            volumes: Vec::new(),
            attempts: 0,
            output_size: None,
        }
    }
    /// Tool paths that cannot run: a copy must not need any of them.
    fn no_tools(root: &std::path::Path) -> Config {
        serde_json::from_value(serde_json::json!({
            "input":root,"output":root,"handbrake":"","ffprobe":"","ffmpeg":"",
            "preset":"","quality":0,"resolution":[0,0],"reorganize":false,"rename":false,
            "convert":false}))
        .unwrap()
    }
    fn wait(conversion: &mut Conversion) {
        let deadline = Instant::now() + std::time::Duration::from_secs(20);
        while !conversion.done().unwrap() {
            assert!(Instant::now() < deadline, "copy did not end");
            thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    #[test]
    fn copy_keeps_bytes_and_modified_time_without_a_process() {
        let root = tempfile::tempdir().unwrap();
        // Bigger than one buffer, and not a multiple of it.
        let job = copy_job(root.path(), COPY_BUFFER * 2 + 123);
        let mut copy = Conversion::spawn(&job, &no_tools(root.path())).unwrap();
        assert_eq!(copy.id(), None);
        wait(&mut copy);
        copy.finish().unwrap();
        assert_eq!(
            std::fs::read(&job.staging).unwrap(),
            std::fs::read(&job.input).unwrap()
        );
        assert_eq!(
            std::fs::metadata(&job.staging).unwrap().modified().unwrap(),
            job.source_time().unwrap()
        );
        assert_eq!(copy.output(), "");
        // An empty source is a valid copy too, without progress.
        let empty = tempfile::tempdir().unwrap();
        let job = copy_job(empty.path(), 0);
        let mut copy = Conversion::spawn(&job, &no_tools(empty.path())).unwrap();
        wait(&mut copy);
        copy.finish().unwrap();
        assert_eq!(std::fs::metadata(&job.staging).unwrap().len(), 0);
        assert_eq!(copy.progress(), None);
    }
    #[test]
    fn copy_fails_when_the_source_changes_meanwhile() {
        let root = tempfile::tempdir().unwrap();
        let mut job = copy_job(root.path(), 10);
        job.source_size = 11; // As if the file had changed since planning.
        let mut copy = Conversion::spawn(&job, &no_tools(root.path())).unwrap();
        wait(&mut copy);
        let error = copy.finish().unwrap_err().to_string();
        assert!(error.contains("changed while it was copied"), "{error}");
    }
    #[test]
    fn stopping_a_copy_closes_the_partial_file_promptly_and_reports_progress() {
        let root = tempfile::tempdir().unwrap();
        let staging = root.path().join("partial.copy");
        let mut copy = Conversion::slow_copy_fixture(&staging, 1 << 30);
        thread::sleep(std::time::Duration::from_millis(1200));
        assert!(!copy.done().unwrap());
        let progress = copy.progress().unwrap();
        assert_eq!((progress.task, progress.tasks, progress.fps), (1, 1, None));
        assert!(progress.percent > 0.0 && progress.percent < 100.0);
        assert!(progress.eta_seconds.is_some());
        let started = Instant::now();
        copy.stop().unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        assert!(copy.done().unwrap());
        std::fs::remove_file(&staging).unwrap(); // Closed, so Windows allows removing it.
    }
}
