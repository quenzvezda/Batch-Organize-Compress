use crate::model::*;
use anyhow::{Context, Result, ensure};
use std::{
    fs::{self, File},
    io::Write,
    path::Path,
};

/// Write the checkpoint atomically: a flushed temporary file beside it replaces it. Compact
/// JSON through a 64 KiB buffer; serde_json writes every token separately, and unbuffered
/// that was one system call each (830 ms for 2000 jobs, 9 ms buffered; see
/// docs/rust-engine.md#checkpoints). Returns the bytes written.
pub fn save(session: &Session, path: &Path) -> Result<u64> {
    let parent = path.parent().context("Session needs a parent folder")?;
    fs::create_dir_all(parent)?;
    let temp = tempfile::NamedTempFile::new_in(parent)?;
    let mut writer = std::io::BufWriter::with_capacity(1 << 16, temp);
    serde_json::to_writer(&mut writer, session)?;
    writer.flush()?;
    let temp = writer.into_inner().map_err(|e| e.into_error())?;
    temp.as_file().sync_all()?;
    let bytes = temp.as_file().metadata()?.len();
    temp.persist(path).map_err(|e| e.error)?;
    Ok(bytes)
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
    let standalone_extraction = session.archive_setup.is_some();
    ensure!(
        session.config.input.is_absolute()
            && (session.config.output.is_absolute()
                || standalone_extraction && session.config.output.as_os_str().is_empty()),
        "Session paths must be absolute"
    );
    if let Some(setup) = &session.archive_setup {
        let archived = &setup.archived_originals;
        ensure!(
            session.version == 2
                && archived.is_absolute()
                && [archived, &session.config.input, &session.config.output]
                    .into_iter()
                    .all(|path| !path
                        .components()
                        .any(|c| c == std::path::Component::ParentDir))
                && [&session.config.input, &session.config.output]
                    .into_iter()
                    .filter(|path| !path.as_os_str().is_empty())
                    .all(|path| !archived.starts_with(path) && !path.starts_with(archived)),
            "Invalid Archived originals folder in session"
        );
    }
    for job in &session.jobs {
        let expected = crate::workspace::job_path(
            crate::workspace::anchor(&session),
            session.id,
            job.id,
            job.kind,
            session.version,
        );
        ensure!(job.staging == expected, "Invalid staging path in session");
        if standalone_extraction {
            let parent = job.input.parent().context("Missing archive parent")?;
            ensure!(
                job.kind == Kind::Archive
                    && job.archive.is_none()
                    && parent.starts_with(&session.config.input)
                    && !parent
                        .components()
                        .any(|c| c == std::path::Component::ParentDir)
                    && job.output.parent() == Some(parent)
                    && job.output.file_name().is_some()
                    && job
                        .volumes
                        .iter()
                        .all(|volume| volume.parent() == Some(parent)
                            && volume.file_name().is_some()),
                "Invalid archive job paths in session"
            );
            continue;
        }
        // A file from an archive lies in that archive's extraction folder.
        let source = match job.archive {
            Some(archive) => {
                ensure!(
                    session
                        .jobs
                        .iter()
                        .any(|a| a.id == archive && a.kind == Kind::Archive),
                    "Extracted file without its archive in session"
                );
                crate::workspace::job_path(
                    &session.config.output,
                    session.id,
                    archive,
                    Kind::Archive,
                    session.version,
                )
            }
            None => session.config.input.clone(),
        };
        ensure!(
            job.input.starts_with(&source)
                && job.output.starts_with(&session.config.output)
                && job
                    .volumes
                    .iter()
                    .all(|v| v.starts_with(&session.config.input)),
            "Job outside session folders"
        );
        ensure!(
            !job.output
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir)),
            "Invalid output path"
        );
        // An extracted archive is never published; its folder is checked below.
        if job.state == JobState::Completed && job.kind != Kind::Archive {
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
        // Still extracting and the folder is gone: extract that archive again.
        if session.extracting
            && !standalone_extraction
            && job.kind == Kind::Archive
            && job.state == JobState::Completed
            && !job.staging.is_dir()
        {
            job.state = JobState::Pending;
        }
    }
    if !standalone_extraction || session.state != BatchState::Stopped {
        session.state = BatchState::Paused;
    }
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
    fn archive_sessions_round_trip_and_extracted_files_need_their_archive() {
        let root = tempfile::tempdir().unwrap();
        let input = root.path().join("in");
        fs::create_dir(&input).unwrap();
        fs::write(input.join("a.zip"), b"archive").unwrap();
        let config: Config = serde_json::from_value(serde_json::json!({
            "input":input,"output":root.path().join("out"),"python":"","handbrake":"",
            "preset":"","quality":85,"resolution":[10,10],"reorganize":false,"rename":false,
            "convert":false,"auto_extract":true}))
        .unwrap();
        let mut s = crate::planner::plan(config).unwrap();
        let path = root.path().join("session.json");
        save(&s, &path).unwrap();
        let loaded = load(&path).unwrap();
        assert!(loaded.extracting);
        assert_eq!(loaded.jobs[0].kind, Kind::Archive);
        // Extracted, then its folder vanished before planning: it is extracted again.
        s.jobs[0].state = JobState::Completed;
        save(&s, &path).unwrap();
        assert_eq!(load(&path).unwrap().jobs[0].state, JobState::Pending);
        fs::create_dir_all(&s.jobs[0].staging).unwrap();
        fs::write(s.jobs[0].staging.join("photo.png"), b"x").unwrap();
        crate::planner::plan_files(&s).unwrap().apply(&mut s);
        save(&s, &path).unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!(loaded.jobs[0].state, JobState::Completed);
        assert_eq!(loaded.jobs[1].archive, Some(s.jobs[0].id));
        // A file that claims an archive the session does not have is refused.
        s.jobs[1].archive = Some(uuid::Uuid::new_v4());
        save(&s, &path).unwrap();
        assert!(load(&path).is_err());
    }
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
