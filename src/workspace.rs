use crate::model::*;
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub fn root(output: &Path, id: Uuid, version: u32) -> PathBuf {
    if version == 1 {
        output.join(".batch-mover").join(id.to_string())
    } else {
        output
            .parent()
            .unwrap_or(output)
            .join(".batch-mover-temp")
            .join(id.to_string())
    }
}
pub fn anchor(s: &Session) -> &Path {
    if s.archive_setup.is_some() {
        &s.config.input
    } else {
        &s.config.output
    }
}
pub fn session_root(s: &Session) -> PathBuf {
    root(anchor(s), s.id, s.version)
}
pub fn job_path(output: &Path, session: Uuid, job: Uuid, kind: Kind, version: u32) -> PathBuf {
    let root = root(output, session, version);
    if kind == Kind::Archive {
        // The archive's own folder: 7-Zip writes only below it, and its files are planned
        // from there. Named by job, so no archive name can clash with another.
        return root.join("extracted").join(job.to_string());
    }
    let folder = if version == 1 {
        root
    } else {
        root.join("converted")
    };
    // A copy keeps its bytes and gets its real name only when published.
    folder.join(format!(
        "{job}.{}",
        match kind {
            Kind::Image => "jpg",
            Kind::Video => "mp4",
            Kind::Copy => "copy",
            Kind::Archive => unreachable!("handled above"),
        }
    ))
}
pub fn create(s: &Session) -> Result<()> {
    let root = session_root(s);
    if s.version == 1 {
        fs::create_dir_all(root)?;
        return Ok(());
    }
    if s.archive_setup.is_some() {
        let parent = root
            .parent()
            .context("Missing extraction workspace parent")?;
        fs::create_dir_all(parent)?;
        ensure!(
            parent.canonicalize()? == parent,
            "Extraction workspace parent is linked"
        );
        fs::create_dir_all(&root)?;
        ensure!(
            root.canonicalize()? == root,
            "Extraction workspace is linked"
        );
    }
    fs::create_dir_all(root.join("converted"))?;
    fs::create_dir_all(root.join("extracted"))?;
    let marker = root.join("owner.json");
    let expected = serde_json::json!({"session":s.id,"output":anchor(s)});
    if marker.exists() {
        ensure!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(&marker)?)? == expected,
            "Workspace owner mismatch"
        );
    } else {
        fs::write(marker, serde_json::to_vec(&expected)?)?;
    }
    Ok(())
}
pub fn cleanup(s: &Session) -> Result<()> {
    let root = session_root(s);
    if !root.exists() {
        return Ok(());
    }
    if s.archive_setup.is_some() {
        ensure!(
            root.canonicalize()? == root,
            "Extraction workspace is linked"
        );
    }
    if s.version == 1 {
        // Old layouts have no ownership marker. Remove only known files, then
        // the empty session directory; never recursively delete an unmarked tree.
        for job in &s.jobs {
            // Also the second staging file that the former ffmpeg date remux wrote.
            for file in [&job.staging, &job.staging.with_extension("remux.mp4")] {
                if file.is_file() {
                    fs::remove_file(file)?;
                }
            }
        }
        fs::remove_dir(&root).context("Legacy workspace contains unexpected files")?;
    } else {
        let expected = serde_json::json!({"session":s.id,"output":anchor(s)});
        let marker: serde_json::Value =
            serde_json::from_slice(&fs::read(root.join("owner.json"))?)?;
        ensure!(
            marker == expected,
            "Refusing to clean a workspace with another owner"
        );
        // The target is derived from the session UUID, never an input folder.
        fs::remove_dir_all(&root)
            .context("Cannot clean the batch workspace; it is retained for retry")?;
    }
    // Shared workspace parent may contain other batches; remove only if empty.
    if let Some(parent) = root.parent() {
        let _ = fs::remove_dir(parent);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cleanup_checks_owner_and_leaves_other_batches_alone() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input");
        fs::create_dir(&input).unwrap();
        fs::write(input.join("a.png"), b"source").unwrap();
        let s = crate::planner::plan(Config {
            input,
            output: dir.path().join("out"),
            handbrake: "HandBrakeCLI".into(),
            sevenzip: "7z".into(),
            vault: "unused-vault.json".into(),
            preset: "".into(),
            convert: true,
            quality: 85,
            resolution: [10, 10],
            auto_extract: false,
            reorganize: false,
            rename: false,
            keep_modified_time: false,
            sound: SoundSettings::silent(),
            shutdown: ShutdownSettings::default(),
            parallel: Parallel::default(),
        })
        .unwrap();
        create(&s).unwrap();
        let temp = root(&s.config.output, s.id, s.version);
        let other = temp.parent().unwrap().join(Uuid::new_v4().to_string());
        fs::create_dir(&other).unwrap();
        fs::write(other.join("keep"), b"other").unwrap();
        let marker = fs::read(temp.join("owner.json")).unwrap();
        fs::write(temp.join("owner.json"), b"{}").unwrap();
        assert!(cleanup(&s).is_err());
        assert!(temp.exists());
        fs::write(temp.join("owner.json"), marker).unwrap();
        cleanup(&s).unwrap();
        assert!(other.join("keep").exists());
        assert!(s.jobs[0].input.exists());
    }
}
