use crate::model::*;
use anyhow::{Context, Result, ensure};
use std::{
    collections::VecDeque,
    io::{Read, Write},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{Arc, Mutex},
    thread,
};

const PILLOW: &str = include_str!("../workers/pillow_worker.py");

/// The engine owns this handle. Drop also stops/reaps the process on error paths.
pub struct Conversion {
    child: Child,
    #[cfg(windows)]
    job: Option<std::os::windows::io::OwnedHandle>,
    tail: Arc<Mutex<VecDeque<u8>>>,
    readers: Vec<thread::JoinHandle<()>>,
}

fn drain(
    mut stream: impl Read + Send + 'static,
    tail: Arc<Mutex<VecDeque<u8>>>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut bytes = [0; 2048];
        while let Ok(n) = stream.read(&mut bytes) {
            if n == 0 {
                break;
            }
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
    pub fn id(&self) -> u32 {
        self.child.id()
    }
    pub fn spawn(job: &Job, config: &Config) -> Result<Self> {
        let mut command = match job.kind {
            Kind::Image => {
                let mut c = Command::new(&config.python);
                c.args(["-u", "-c", PILLOW]).stdin(Stdio::piped());
                c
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
        let mut active =
            Self::start(&mut command).context("Cannot launch conversion executable")?;
        if job.kind == Kind::Image {
            let mut input = active
                .child
                .stdin
                .take()
                .context("Missing Pillow input pipe")?;
            serde_json::to_writer(
                &mut input,
                &serde_json::json!({
                    "version": 1, "job_id": job.id, "input": job.input, "output": job.staging,
                    "quality": config.quality, "resolution": config.resolution
                }),
            )?;
            input.flush()?;
        }
        Ok(active)
    }
    /// Run any helper tool (e.g. the ffmpeg metadata remux) with the same handling as a
    /// converter: Windows job object, drained output, stop and reap. Stdin must be set.
    pub fn start(command: &mut Command) -> Result<Self> {
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000); // No extra console window.
        }
        let child = command.spawn()?;
        let tail = Arc::new(Mutex::new(VecDeque::new()));
        let mut active = Self {
            child,
            #[cfg(windows)]
            job: None,
            tail,
            readers: Vec::new(),
        };
        #[cfg(windows)]
        {
            active.job = Some(windows_job(&active.child)?);
        }
        if let Some(stdout) = active.child.stdout.take() {
            active.readers.push(drain(stdout, active.tail.clone()));
        }
        if let Some(stderr) = active.child.stderr.take() {
            active.readers.push(drain(stderr, active.tail.clone()));
        }
        Ok(active)
    }

    pub fn poll(&mut self) -> Result<Option<ExitStatus>> {
        Ok(self.child.try_wait()?)
    }
    /// Latest HandBrake progress line in the captured output, if any.
    pub fn progress(&self) -> Option<VideoProgress> {
        parse_progress(&self.output())
    }
    pub fn output(&self) -> String {
        self.tail
            .lock()
            .map(|v| String::from_utf8_lossy(&v.iter().copied().collect::<Vec<_>>()).into_owned())
            .unwrap_or_default()
    }
    pub fn finish(&mut self, kind: Kind, id: uuid::Uuid) -> Result<()> {
        let status = self.child.wait()?;
        for reader in self.readers.drain(..) {
            let _ = reader.join();
        }
        ensure!(
            status.success(),
            "Conversion exited with {status}: {}",
            self.output()
        );
        if kind == Kind::Image {
            let response: serde_json::Value =
                serde_json::from_str(self.output().trim()).context("Invalid Pillow response")?;
            ensure!(
                response["ok"] == true
                    && response["version"] == 1
                    && response["job_id"] == id.to_string(),
                "Pillow response did not match job"
            );
        }
        Ok(())
    }
    pub fn stop(&mut self) -> Result<()> {
        // Close the process group first, including any descendants holding pipes.
        #[cfg(windows)]
        {
            self.job.take();
        }
        if self.child.try_wait()?.is_none() {
            self.child.kill()?;
        }
        self.child.wait()?;
        for reader in self.readers.drain(..) {
            let _ = reader.join();
        }
        Ok(())
    }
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
        Self {
            child,
            tail: Arc::new(Mutex::new(VecDeque::new())),
            readers: Vec::new(),
            #[cfg(windows)]
            job,
        }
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
        assert!(conversion.poll().unwrap().is_none());
        conversion.stop().unwrap();
        assert!(conversion.poll().unwrap().is_some());
        conversion.stop().unwrap(); // Cleanup is idempotent.
    }
    #[test]
    #[cfg(windows)]
    fn closing_the_job_handle_terminates_the_converter() {
        let mut conversion = Conversion::sleeping_fixture();
        let started = std::time::Instant::now();
        drop(conversion.job.take());
        conversion.child.wait().unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }
}
