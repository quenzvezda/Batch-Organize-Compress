use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub input: PathBuf,
    pub output: PathBuf,
    pub python: PathBuf,
    pub handbrake: PathBuf,
    /// Reads the source `creation_time`. Sessions written before metadata restoration load
    /// with the tool found on PATH.
    #[serde(default = "crate::runtime::ffprobe")]
    pub ffprobe: PathBuf,
    /// Writes `creation_time` into the encoded video.
    #[serde(default = "crate::runtime::ffmpeg")]
    pub ffmpeg: PathBuf,
    pub preset: PathBuf,
    pub quality: u8,
    pub resolution: [u32; 2],
    #[serde(alias = "flatten")]
    pub reorganize: bool,
    pub rename: bool,
    /// Give each published output its source's modified time. Off unless the user opts in.
    #[serde(default)]
    pub keep_modified_time: bool,
    #[serde(default)]
    pub sound: SoundSettings,
    /// Absent from sessions written before shutdown support; those load with it off.
    #[serde(default)]
    pub shutdown: ShutdownSettings,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct SoundSettings {
    pub enabled: bool,
    pub repeats: u8,
}
impl Default for SoundSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            repeats: 1,
        }
    }
}
impl SoundSettings {
    pub fn silent() -> Self {
        Self {
            enabled: false,
            ..Self::default()
        }
    }
    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            (1..=10).contains(&self.repeats),
            "Sound repeat count must be between 1 and 10"
        );
        Ok(())
    }
}

/// Shut Windows down once the batch finishes. Off unless the user opts in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShutdownSettings {
    pub enabled: bool,
    pub delay_minutes: u32,
}
impl Default for ShutdownSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            delay_minutes: 1,
        }
    }
}
impl ShutdownSettings {
    /// At least a minute, so there is always time to cancel.
    pub const MIN_DELAY_MINUTES: u32 = 1;
    pub const MAX_DELAY_MINUTES: u32 = 24 * 60;
    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            (Self::MIN_DELAY_MINUTES..=Self::MAX_DELAY_MINUTES).contains(&self.delay_minutes),
            "Shutdown delay must be between {} and {} minutes",
            Self::MIN_DELAY_MINUTES,
            Self::MAX_DELAY_MINUTES
        );
        Ok(())
    }
    /// The delay moved into the allowed range, for sessions written with other limits.
    pub fn clamped(self) -> Self {
        Self {
            delay_minutes: self
                .delay_minutes
                .clamp(Self::MIN_DELAY_MINUTES, Self::MAX_DELAY_MINUTES),
            ..self
        }
    }
    pub fn delay_seconds(&self) -> u32 {
        self.clamped().delay_minutes * 60
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Image,
    Video,
}

/// Which step a job runs when it is dispatched next. Persisted so an interrupted or failed
/// metadata remux runs again on its own instead of repeating an encode that can take hours.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Step {
    /// Convert the source into the staging file.
    #[default]
    Convert,
    /// The staging file holds the finished encode; only `creation_time` is still missing.
    Metadata,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum JobState {
    Pending,
    Running,
    Staged,
    Completed,
    Failed(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Job {
    pub id: Uuid,
    pub input: PathBuf,
    pub output: PathBuf,
    pub staging: PathBuf,
    pub kind: Kind,
    pub state: JobState,
    pub source_size: u64,
    pub source_modified: u128,
    /// Absent from sessions written before metadata restoration; those load as `Convert`.
    #[serde(default)]
    pub step: Step,
    /// The source `creation_time` exactly as ffprobe returned it, read before encoding.
    /// `None` when the source has no tag or has not been read yet.
    #[serde(default)]
    pub creation_time: Option<String>,
}

/// Live HandBrake encode progress for the running video. Transient: never checkpointed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VideoProgress {
    /// 1-based encode pass (multi-pass presets run several tasks).
    pub task: u8,
    pub tasks: u8,
    /// Percent of the current task, 0..=100.
    pub percent: f32,
    pub fps: Option<f32>,
    pub avg_fps: Option<f32>,
    /// HandBrake's estimate for the current task.
    pub eta_seconds: Option<u64>,
}
impl VideoProgress {
    /// Fraction of the whole job, counting earlier passes as complete.
    pub fn fraction(&self) -> f32 {
        let tasks = f32::from(self.tasks.max(1));
        let done = f32::from(self.task.clamp(1, self.tasks.max(1)) - 1);
        ((done + self.percent.clamp(0.0, 100.0) / 100.0) / tasks).clamp(0.0, 1.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BatchState {
    Ready,
    Running,
    Finalizing,
    Pausing,
    Paused,
    Finished,
    Stopped,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub version: u32,
    pub id: Uuid,
    pub config: Config,
    pub state: BatchState,
    pub jobs: Vec<Job>,
    #[serde(default)]
    pub completion_notified: bool,
}

impl Session {
    pub fn completed(&self) -> usize {
        self.jobs
            .iter()
            .filter(|j| j.state == JobState::Completed)
            .count()
    }
    pub fn failed(&self) -> usize {
        self.jobs
            .iter()
            .filter(|j| matches!(j.state, JobState::Failed(_)))
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn configs_without_shutdown_load_with_it_off() {
        let config: Config = serde_json::from_value(serde_json::json!({
            "input":"C:/in","output":"C:/out","python":"python","handbrake":"HandBrakeCLI",
            "preset":"","quality":85,"resolution":[2000,2000],"flatten":false,"rename":false}))
        .unwrap();
        assert_eq!(config.shutdown, ShutdownSettings::default());
        assert!(!config.shutdown.enabled);
        assert!(!config.keep_modified_time);
        assert!(config.ffprobe.to_string_lossy().contains("ffprobe"));
        assert!(config.ffmpeg.to_string_lossy().contains("ffmpeg"));
    }
    #[test]
    fn jobs_without_a_step_load_as_convert() {
        let job: Job = serde_json::from_value(serde_json::json!({
            "id":uuid::Uuid::nil(),"input":"C:/in/a.mp4","output":"C:/out/a.mp4",
            "staging":"C:/temp/a.mp4","kind":"Video","state":"Pending",
            "source_size":1,"source_modified":2}))
        .unwrap();
        assert_eq!((job.step, job.creation_time), (Step::Convert, None));
    }
    #[test]
    fn shutdown_delay_is_one_minute_to_one_day() {
        let at = |delay_minutes| ShutdownSettings {
            enabled: true,
            delay_minutes,
        };
        assert!(at(0).validate().is_err());
        assert!(at(1).validate().is_ok());
        assert_eq!(at(1).delay_seconds(), 60);
        assert!(at(1440).validate().is_ok());
        assert_eq!(at(1440).delay_seconds(), 86_400);
        assert!(at(1441).validate().is_err());
        assert_eq!(at(0).clamped(), at(1));
        assert_eq!(at(100_000).clamped(), at(1440));
        assert_eq!(at(30).clamped(), at(30));
    }
}
