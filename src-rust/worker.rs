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
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000); // No extra console window.
        }
        let child = command
            .spawn()
            .context("Cannot launch conversion executable")?;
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

    pub fn poll(&mut self) -> Result<Option<ExitStatus>> {
        Ok(self.child.try_wait()?)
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

#[cfg(test)]
impl Conversion {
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
