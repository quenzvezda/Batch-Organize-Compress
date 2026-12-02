use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::Path,
    time::{Duration, SystemTime},
};
use uuid::Uuid;

/// Result of a confirmed `shutdown /a`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Abort {
    Cancelled,
    /// Windows reported that no shutdown was in progress (exit code 1116).
    NothingPending,
}

/// The system side of shutdown: the command, the wall clock and the boot time. One seam
/// so engine tests never run the real command and control time deterministically.
pub trait Power: Send {
    /// Start a shutdown that Windows performs after `seconds`.
    fn schedule(&mut self, seconds: u32) -> Result<()>;
    /// Abort a scheduled shutdown. Fails unless Windows confirms the outcome.
    fn abort(&mut self) -> Result<Abort>;
    fn now(&self) -> SystemTime;
    /// When the computer last booted.
    fn boot_time(&self) -> Result<SystemTime>;
}

/// `ERROR_NO_SHUTDOWN_IN_PROGRESS`, which `shutdown /a` returns when nothing is pending.
pub const NO_SHUTDOWN_IN_PROGRESS: i32 = 1116;

/// The real Windows `shutdown.exe` and system clock.
pub struct System;

impl Power for System {
    fn schedule(&mut self, seconds: u32) -> Result<()> {
        // `/t` above 0 implies `/f`: Windows force-closes other applications.
        let args = ["/s", "/t", &seconds.to_string()];
        let (code, message) = run(&args)?;
        check(&args, code, &message)
    }
    fn abort(&mut self) -> Result<Abort> {
        let (code, message) = run(&["/a"])?;
        if code == Some(NO_SHUTDOWN_IN_PROGRESS) {
            return Ok(Abort::NothingPending);
        }
        check(&["/a"], code, &message).map(|_| Abort::Cancelled)
    }
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }
    #[cfg(windows)]
    fn boot_time(&self) -> Result<SystemTime> {
        // Milliseconds since boot, including sleep and hibernation. A full `shutdown /s`
        // (no `/hybrid`) resets it.
        let uptime = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() };
        SystemTime::now()
            .checked_sub(Duration::from_millis(uptime))
            .context("Cannot derive the boot time")
    }
    #[cfg(not(windows))]
    fn boot_time(&self) -> Result<SystemTime> {
        anyhow::bail!("Boot time is only implemented on Windows")
    }
}

fn check(args: &[&str], code: Option<i32>, message: &str) -> Result<()> {
    anyhow::ensure!(
        code == Some(0),
        "shutdown {} exited with {}{}",
        args.join(" "),
        code.map_or("no exit code".to_owned(), |c| format!("code {c}")),
        if message.is_empty() {
            String::new()
        } else {
            format!(": {message}")
        }
    );
    Ok(())
}

/// Exit code and trimmed output of `shutdown.exe`.
#[cfg(windows)]
fn run(args: &[&str]) -> Result<(Option<i32>, String)> {
    use std::{os::windows::process::CommandExt, path::PathBuf, process::Stdio};
    // An absolute System32 path, so a shutdown.exe beside the application is never picked up.
    let program = std::env::var_os("SystemRoot")
        .map(|root| PathBuf::from(root).join("System32").join("shutdown.exe"))
        .unwrap_or_else(|| "shutdown.exe".into());
    let output = std::process::Command::new(&program)
        .args(args)
        .stdin(Stdio::null())
        .creation_flags(0x08000000) // No extra console window.
        .output()
        .with_context(|| format!("Cannot run {}", program.display()))?;
    let message = String::from_utf8_lossy(if output.stderr.is_empty() {
        &output.stdout
    } else {
        &output.stderr
    })
    .trim()
    .to_owned();
    Ok((output.status.code(), message))
}

#[cfg(not(windows))]
fn run(_: &[&str]) -> Result<(Option<i32>, String)> {
    anyhow::bail!("Shutdown is only implemented on Windows")
}

/// Ask Windows to stay awake (`true`) or let its sleep timer run again (`false`). The request
/// belongs to the calling thread and lasts until the next call or until that thread ends, so
/// call it from a thread that lives as long as the batch (the UI thread). The display may
/// still turn off: only system sleep is held off.
#[cfg(windows)]
pub fn keep_awake(on: bool) -> Result<()> {
    use windows_sys::Win32::System::Power::{
        ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
    };
    let flags = if on {
        ES_CONTINUOUS | ES_SYSTEM_REQUIRED
    } else {
        ES_CONTINUOUS
    };
    // Returns the previous state, or 0 when the call failed.
    anyhow::ensure!(
        unsafe { SetThreadExecutionState(flags) } != 0,
        "SetThreadExecutionState failed"
    );
    Ok(())
}

#[cfg(not(windows))]
pub fn keep_awake(_: bool) -> Result<()> {
    Ok(())
}

/// Whether a batch in `state` is doing work that system sleep would interrupt.
pub fn needs_awake(state: crate::model::BatchState) -> bool {
    use crate::model::BatchState::*;
    matches!(state, Running | Finalizing | Pausing)
}

/// A shutdown Batch Mover scheduled, kept beside the checkpoint so the countdown can be
/// shown again after a restart. Independent of the batch checkpoint and its workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingShutdown {
    pub batch_id: Uuid,
    pub scheduled_at: SystemTime,
    pub deadline: SystemTime,
}
impl PendingShutdown {
    pub fn new(batch_id: Uuid, scheduled_at: SystemTime, seconds: u32) -> Self {
        Self {
            batch_id,
            scheduled_at,
            deadline: scheduled_at + Duration::from_secs(seconds.into()),
        }
    }
}

pub fn save_pending(path: &Path, pending: &PendingShutdown) -> Result<()> {
    let parent = path
        .parent()
        .context("Shutdown record needs a parent folder")?;
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut temp, pending)?;
    temp.flush()?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

pub fn load_pending(path: &Path) -> Result<Option<PendingShutdown>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(
            serde_json::from_slice(&bytes).context("Unreadable shutdown record")?,
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).context("Cannot read shutdown record"),
    }
}

/// Remove the record; an already missing record counts as removed.
pub fn clear_pending(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(error).context("Cannot remove shutdown record")
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_working_states_keep_the_pc_awake() {
        use crate::model::BatchState::*;
        for state in [Running, Finalizing, Pausing] {
            assert!(needs_awake(state), "{state:?}");
        }
        for state in [Ready, Paused, Finished, Stopped] {
            assert!(!needs_awake(state), "{state:?}");
        }
    }

    #[test]
    fn record_round_trips_and_clearing_twice_is_fine() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("state").join("pending-shutdown.json");
        assert_eq!(load_pending(&path).unwrap(), None);
        let pending = PendingShutdown::new(
            Uuid::new_v4(),
            SystemTime::UNIX_EPOCH + Duration::from_secs(1_000),
            90,
        );
        save_pending(&path, &pending).unwrap();
        assert_eq!(load_pending(&path).unwrap(), Some(pending));
        assert_eq!(
            pending.deadline,
            SystemTime::UNIX_EPOCH + Duration::from_secs(1_090)
        );
        clear_pending(&path).unwrap();
        clear_pending(&path).unwrap();
        assert_eq!(load_pending(&path).unwrap(), None);
        fs::write(&path, b"{not json").unwrap();
        assert!(load_pending(&path).is_err());
    }
}
