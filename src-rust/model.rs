use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub input: PathBuf,
    pub output: PathBuf,
    pub python: PathBuf,
    pub handbrake: PathBuf,
    pub preset: PathBuf,
    pub quality: u8,
    pub resolution: [u32; 2],
    #[serde(alias = "flatten")]
    pub reorganize: bool,
    pub rename: bool,
    #[serde(default)]
    pub sound: SoundSettings,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Image,
    Video,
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
