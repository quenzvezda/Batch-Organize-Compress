use crate::model::*;
use anyhow::{Context, Result, ensure};
use std::{
    fs::{self, File},
    io::Write,
    path::Path,
};

pub fn save(session: &Session, path: &Path) -> Result<()> {
    let parent = path.parent().context("Session needs a parent folder")?;
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut temp, session)?;
    temp.flush()?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

pub fn load(path: &Path) -> Result<Session> {
    let mut session: Session = serde_json::from_reader(File::open(path)?)?;
    session.config.sound.validate()?;
    // Shutdown settings are not validated here: Command::Start clamps and reports them.
    if session.state == BatchState::Finished {
        session.completion_notified = true;
    }
    ensure!(
        matches!(session.version, 1 | 2),
        "Unsupported session version"
    );
    ensure!(
        session.config.input.is_absolute() && session.config.output.is_absolute(),
        "Session paths must be absolute"
    );
    for job in &session.jobs {
        let expected = crate::workspace::job_path(
            &session.config.output,
            session.id,
            job.id,
            job.kind,
            session.version,
        );
        ensure!(job.staging == expected, "Invalid staging path in session");
        ensure!(
            job.input.starts_with(&session.config.input)
                && job.output.starts_with(&session.config.output),
            "Job outside session folders"
        );
        ensure!(
            !job.output
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir)),
            "Invalid output path"
        );
        if job.state == JobState::Completed {
            ensure!(
                job.output.is_file(),
                "Completed output is missing: {}",
                job.output.display()
            );
        }
        if job.state == JobState::Staged {
            ensure!(
                job.staging.is_file(),
                "Converted temporary file is missing: {}",
                job.staging.display()
            );
        }
    }
    for folder in &session.folders {
        ensure!(
            folder.starts_with(&session.config.output)
                && !folder
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir)),
            "Empty folder outside the output folder in session"
        );
    }
    for job in &mut session.jobs {
        if job.state == JobState::Running {
            job.state = JobState::Pending;
        }
    }
    session.state = BatchState::Paused;
    Ok(session)
}

pub fn lock(path: &Path) -> Result<File> {
    fs::create_dir_all(path.parent().context("Missing lock parent")?)?;
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    fs2::FileExt::try_lock_exclusive(&file)
        .context("Another Rust application already owns this queue")?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_one_engine_can_own_the_checkpoint() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("session.json");
        let guard = lock(&path).unwrap();
        assert!(lock(&path).is_err());
        drop(guard);
        assert!(lock(&path).is_ok());
    }
}
