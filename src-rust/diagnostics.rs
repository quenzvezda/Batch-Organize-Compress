use anyhow::{Context, Result};
use chrono::{SecondsFormat, Utc};
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Instant,
};
use uuid::Uuid;

pub struct Log {
    directory: PathBuf,
    instance: Uuid,
    started: Instant,
    limit: u64,
    state: Mutex<State>,
}
struct State {
    file: File,
    part: u32,
    bytes: u64,
    sequence: u64,
}

impl Log {
    pub fn open(directory: &Path) -> Result<Self> {
        Self::with_limit(directory, 8 * 1024 * 1024)
    }
    fn with_limit(directory: &Path, limit: u64) -> Result<Self> {
        fs::create_dir_all(directory).context("Cannot create diagnostic log folder")?;
        let instance = Uuid::new_v4();
        let file = Self::file(directory, instance, 0)?;
        Ok(Self {
            directory: directory.into(),
            instance,
            started: Instant::now(),
            limit,
            state: Mutex::new(State {
                file,
                part: 0,
                bytes: 0,
                sequence: 0,
            }),
        })
    }
    fn file(directory: &Path, instance: Uuid, part: u32) -> Result<File> {
        Ok(OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(directory.join(format!("{instance}.{part:04}.jsonl")))?)
    }
    pub fn event(
        &self,
        level: &str,
        event: &str,
        batch: Option<Uuid>,
        job: Option<Uuid>,
        data: Value,
    ) -> Result<()> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("Diagnostic log lock failed"))?;
        state.sequence += 1;
        let record = json!({"schema":1,"timestamp":Utc::now().to_rfc3339_opts(SecondsFormat::Millis,true),
            "elapsed_ms":self.started.elapsed().as_millis(),"sequence":state.sequence,
            "instance_id":self.instance,"app_version":env!("CARGO_PKG_VERSION"),"pid":std::process::id(),
            "level":level,"event":event,"batch_id":batch,"job_id":job,"data":data});
        let mut bytes = serde_json::to_vec(&record)?;
        bytes.push(b'\n');
        if state.bytes > 0 && state.bytes + bytes.len() as u64 > self.limit {
            state.part += 1;
            state.file = Self::file(&self.directory, self.instance, state.part)?;
            state.bytes = 0;
        }
        state
            .file
            .write_all(&bytes)
            .context("Cannot write diagnostic log")?;
        state.file.flush().context("Cannot flush diagnostic log")?;
        state.bytes += bytes.len() as u64;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn records_are_parseable_ordered_and_rotated_with_stable_identity() {
        let root = tempfile::tempdir().unwrap();
        let log = Log::with_limit(root.path(), 1).unwrap();
        let batch = Uuid::new_v4();
        let job = Uuid::new_v4();
        for _ in 0..3 {
            log.event(
                "INFO",
                "conversion_staged",
                Some(batch),
                Some(job),
                json!({"message":"line one\nline two","staging":"folder with spaces/子.jpg"}),
            )
            .unwrap();
        }
        let mut files: Vec<_> = fs::read_dir(root.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        files.sort();
        assert_eq!(files.len(), 3);
        for (i, path) in files.iter().enumerate() {
            let text = fs::read_to_string(path).unwrap();
            assert_eq!(text.lines().count(), 1);
            let value: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(value["sequence"], i + 1);
            assert_eq!(value["batch_id"], batch.to_string());
            assert_eq!(value["job_id"], job.to_string());
            assert_eq!(value["instance_id"], log.instance.to_string());
            assert!(
                chrono::DateTime::parse_from_rfc3339(value["timestamp"].as_str().unwrap()).is_ok()
            );
        }
    }
}
