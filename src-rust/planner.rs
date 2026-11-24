use crate::{model::*, paths, workspace};
use anyhow::{Context, Result, bail, ensure};
use std::{collections::HashSet, fs, path::Path, time::UNIX_EPOCH};
use uuid::Uuid;
use walkdir::WalkDir;

pub fn fingerprint(path: &Path) -> Result<(u64, u128)> {
    let m = fs::metadata(path)?;
    Ok((
        m.len(),
        m.modified()?.duration_since(UNIX_EPOCH)?.as_nanos(),
    ))
}

pub fn plan(mut config: Config) -> Result<Session> {
    config.sound.validate()?;
    config.shutdown.validate()?;
    ensure!((1..=100).contains(&config.quality), "Quality must be 1–100");
    ensure!(
        config.resolution.iter().all(|v| *v > 0),
        "Resolution must be positive"
    );
    let review = paths::inspect(&config)?;
    config.input = review.input;
    config.output = review.output;
    if config.preset.is_file() {
        config.preset = config.preset.canonicalize()?;
    }
    let id = Uuid::new_v4();
    let temp = workspace::root(&config.output, id, 2);
    ensure!(
        !temp.starts_with(&config.input) && !config.input.starts_with(&temp),
        "Input cannot overlap the temporary workspace"
    );
    let mut files = Vec::new();
    for entry in WalkDir::new(&config.input).follow_links(false) {
        let entry = entry.context("Cannot scan an input folder")?;
        if !entry.file_type().is_file() {
            continue;
        }
        let ext = entry
            .path()
            .extension()
            .and_then(|v| v.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let kind = match ext.as_str() {
            "png" | "jpg" | "jpeg" | "bmp" | "gif" => Kind::Image,
            "mp4" | "avi" | "mov" | "mkv" => Kind::Video,
            _ => continue,
        };
        files.push((entry.into_path(), kind));
    }
    files.sort_by(|a, b| natord::compare(&a.0.to_string_lossy(), &b.0.to_string_lossy()));
    ensure!(!files.is_empty(), "No supported images or videos found");
    if files.iter().any(|(_, k)| *k == Kind::Video) {
        ensure!(
            config.preset.is_file(),
            "Choose a HandBrake preset JSON for video jobs"
        );
    }
    // Compute the old conversion -> reorganize -> rename sequence without
    // moving input files or creating temporary intermediate rename collisions.
    let mut relative_paths = Vec::new();
    let mut converted_names = HashSet::new();
    for (input, kind) in &files {
        let mut relative = input.strip_prefix(&config.input)?.to_path_buf();
        relative.set_extension(if *kind == Kind::Image { "jpg" } else { "mp4" });
        ensure!(
            converted_names.insert(relative.to_string_lossy().to_lowercase()),
            "Conversion filename collision: {}",
            relative.display()
        );
        relative_paths.push(relative);
    }
    let mut order: Vec<usize> = (0..files.len()).collect();
    order.sort_by(|a, b| {
        natord::compare(
            &relative_paths[*a].to_string_lossy(),
            &relative_paths[*b].to_string_lossy(),
        )
    });
    if config.reorganize {
        let mut counters = std::collections::HashMap::new();
        for &index in &order {
            let relative = &relative_paths[index];
            let parts: Vec<_> = relative.components().collect();
            if parts.len() < 2 {
                continue;
            }
            let directory = relative
                .parent()
                .context("Missing media directory")?
                .to_path_buf();
            let counter = counters.entry(directory).or_insert(0usize);
            *counter += 1;
            let child = if parts.len() == 2 {
                ".".to_owned()
            } else {
                parts[1..parts.len() - 1]
                    .iter()
                    .map(|p| p.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("_")
            };
            let ext = relative
                .extension()
                .context("Missing converted extension")?
                .to_string_lossy();
            relative_paths[index] = std::path::PathBuf::from(parts[0].as_os_str())
                .join(format!("{child}_{counter}.{ext}"));
        }
    }
    if config.rename {
        order.sort_by(|a, b| {
            natord::compare(
                &relative_paths[*a].to_string_lossy(),
                &relative_paths[*b].to_string_lossy(),
            )
        });
        let mut counters = std::collections::HashMap::new();
        for &index in &order {
            let relative = &relative_paths[index];
            if relative.components().count() != 2 {
                continue;
            }
            let parent = relative.parent().context("Missing album")?.to_path_buf();
            let counter = counters.entry(parent.clone()).or_insert(0usize);
            *counter += 1;
            let name = parent
                .file_name()
                .context("Missing album name")?
                .to_string_lossy();
            let ext = relative
                .extension()
                .context("Missing extension")?
                .to_string_lossy();
            relative_paths[index] = parent.join(format!("{name} {counter}.{ext}"));
        }
    }
    let mut outputs = HashSet::new();
    let mut jobs = Vec::new();
    for ((input, kind), relative) in files.into_iter().zip(relative_paths) {
        let destination = config.output.join(relative);
        if !outputs.insert(destination.to_string_lossy().to_lowercase()) {
            bail!("Output name collision: {}.", destination.display());
        }
        paths::check_destination(&config.output, &destination)?;
        let job_id = Uuid::new_v4();
        let staging = workspace::job_path(&config.output, id, job_id, kind, 2);
        let (source_size, source_modified) = fingerprint(&input)?;
        jobs.push(Job {
            id: job_id,
            input,
            output: destination,
            staging,
            kind,
            state: JobState::Pending,
            source_size,
            source_modified,
            step: Step::Convert,
            creation_time: None,
        });
    }
    Ok(Session {
        version: 2,
        id,
        config,
        state: BatchState::Ready,
        jobs,
        completion_notified: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn config(root: &Path) -> Config {
        Config {
            input: root.join("in"),
            output: root.join("out"),
            python: "python".into(),
            handbrake: "HandBrakeCLI".into(),
            ffprobe: "ffprobe".into(),
            ffmpeg: "ffmpeg".into(),
            preset: "missing".into(),
            quality: 85,
            resolution: [2000, 2000],
            reorganize: false,
            rename: false,
            keep_modified_time: false,
            sound: SoundSettings::silent(),
            shutdown: ShutdownSettings::default(),
        }
    }
    #[test]
    fn rejects_conversion_collisions_and_nested_output() {
        let root = tempfile::tempdir().unwrap();
        let mut c = config(root.path());
        fs::create_dir_all(&c.input).unwrap();
        fs::write(c.input.join("same.png"), b"x").unwrap();
        fs::write(c.input.join("same.jpg"), b"x").unwrap();
        assert!(
            plan(c.clone())
                .unwrap_err()
                .to_string()
                .contains("collision")
        );
        c.rename = true;
        assert!(plan(c.clone()).is_err()); // Rename cannot hide a conversion collision.
        c.output = c.input.join("out");
        assert!(plan(c).is_err());
    }
    #[test]
    fn natural_order_and_existing_outputs_are_checked() {
        let root = tempfile::tempdir().unwrap();
        let c = config(root.path());
        fs::create_dir_all(&c.input).unwrap();
        fs::write(c.input.join("10.png"), b"x").unwrap();
        fs::write(c.input.join("2.png"), b"x").unwrap();
        let s = plan(c.clone()).unwrap();
        assert!(s.jobs[0].input.ends_with("2.png"));
        fs::create_dir_all(&c.output).unwrap();
        fs::write(c.output.join("2.jpg"), b"existing").unwrap();
        assert!(plan(c).is_err());
    }
}
