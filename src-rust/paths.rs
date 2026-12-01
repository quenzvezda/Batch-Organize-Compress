//! Read-only preflight; directory creation is a separate, explicitly approved step.
use crate::model::Config;
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs,
    path::{Component, Path, PathBuf},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Review {
    pub input: PathBuf,
    pub output: PathBuf,
    pub missing_output: bool,
    pub nonempty_output: bool,
}

fn syntax(path: &Path, label: &str) -> Result<()> {
    ensure!(
        !path.as_os_str().is_empty(),
        "{label} path is empty. Choose an absolute folder path."
    );
    ensure!(
        path.is_absolute(),
        "{label} path must be absolute, including a drive or network share: {}",
        display(path)
    );
    ensure!(
        !path.components().any(|p| matches!(p, Component::ParentDir)),
        "{label} path must not contain '..'. Choose the full folder path."
    );
    #[cfg(windows)]
    for component in path.components() {
        if let Component::Normal(name) = component {
            check_name(&name.to_string_lossy(), &format!("{label} path"))?;
        }
        if let Component::Prefix(prefix) = component {
            use std::path::Prefix;
            ensure!(
                matches!(
                    prefix.kind(),
                    Prefix::Disk(_)
                        | Prefix::VerbatimDisk(_)
                        | Prefix::UNC(_, _)
                        | Prefix::VerbatimUNC(_, _)
                ),
                "{label} must be a filesystem folder, not a device path"
            );
        }
    }
    Ok(())
}

/// A folder name Windows can create as written: no reserved characters, no trailing space
/// or dot (Windows would silently drop them) and no device name such as `CON` or `LPT1`.
pub fn check_name(name: &str, label: &str) -> Result<()> {
    ensure!(
        !name.chars().any(|c| c < ' ' || "<>:\"|?*".contains(c)) && !name.ends_with([' ', '.']),
        "{label} contains an invalid Windows folder name: {name}"
    );
    let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    let numbered = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"));
    ensure!(
        !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            && !numbered.is_some_and(|n| n.len() == 1 && matches!(n.as_bytes()[0], b'1'..=b'9')),
        "{label} uses a reserved Windows device name: {name}"
    );
    Ok(())
}

fn resolve_folder(path: &Path, label: &str) -> Result<(PathBuf, bool)> {
    let mut tail = Vec::new();
    let mut ancestor = path;
    loop {
        match fs::metadata(ancestor) {
            Ok(meta) => {
                ensure!(
                    meta.is_dir(),
                    "{label} path or one of its parent components is a file: {}",
                    display(ancestor)
                );
                let mut resolved = ancestor
                    .canonicalize()
                    .with_context(|| format!("Cannot resolve {label} folder"))?;
                for name in tail.iter().rev() {
                    resolved.push(name);
                }
                return Ok((resolved, !tail.is_empty()));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                ensure!(
                    fs::symlink_metadata(ancestor).is_err(),
                    "{label} path contains a broken link: {}",
                    display(ancestor)
                );
                let name = ancestor.file_name().with_context(|| {
                    format!(
                        "{label} drive or network share does not exist or is unavailable: {}",
                        display(path)
                    )
                })?;
                tail.push(name.to_os_string());
                ancestor = ancestor
                    .parent()
                    .with_context(|| format!("{label} drive or network share is unavailable"))?;
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("Cannot access {label} folder: {}", display(ancestor))
                });
            }
        }
    }
}

pub fn input_folder(path: &Path) -> Result<PathBuf> {
    syntax(path, "Input")?;
    let input = path.canonicalize().with_context(|| {
        format!(
            "Input folder does not exist or cannot be accessed: {}. Select an existing folder.",
            display(path)
        )
    })?;
    ensure!(
        input.is_dir(),
        "Input path is a file. Select a folder instead."
    );
    Ok(input)
}

pub fn inspect_archived_originals(path: &Path, input: &Path, output: &Path) -> Result<PathBuf> {
    syntax(path, "Archived originals")?;
    let (archived, _) = resolve_folder(path, "Archived originals")?;
    ensure!(
        [input, output]
            .iter()
            .filter(|root| !root.as_os_str().is_empty())
            .all(|root| !archived.starts_with(root) && !root.starts_with(&archived)),
        "Archived originals must be separate from Input and Output. None of the folders may contain another."
    );
    Ok(archived)
}

pub fn inspect(config: &Config) -> Result<Review> {
    let input = input_folder(&config.input)?;
    syntax(&config.output, "Output")?;
    let (output, missing_output) = resolve_folder(&config.output, "Output")?;
    ensure!(
        !output.starts_with(&input) && !input.starts_with(&output),
        "Input and output must be separate folders. Neither folder may contain the other (including linked folders)."
    );
    let nonempty_output = if missing_output {
        false
    } else {
        fs::read_dir(&output)?.next().transpose()?.is_some()
    };
    Ok(Review {
        input,
        output,
        missing_output,
        nonempty_output,
    })
}

/// Extraction can be done before the user has chosen an Output folder.
pub fn inspect_extraction(config: &Config) -> Result<Review> {
    if config.output.as_os_str().is_empty() {
        return Ok(Review {
            input: input_folder(&config.input)?,
            output: Default::default(),
            missing_output: false,
            nonempty_output: false,
        });
    }
    inspect(config)
}

impl Review {
    pub fn warning(&self) -> Option<(&'static str, String)> {
        self.warning_for("continue scanning")
    }

    pub fn warning_for(&self, action: &str) -> Option<(&'static str, String)> {
        if self.missing_output {
            Some((
                "Create output folder?",
                format!(
                    "The output folder does not exist:\n\n{}\n\nCreate this folder and {action}?\n\nChoose No to cancel.",
                    display(&self.output)
                ),
            ))
        } else if self.nonempty_output {
            Some((
                "Output folder is not empty",
                format!(
                    "The output folder already contains files or folders:\n\n{}\n\nContinue using this folder? Existing files will not be overwritten or deleted. Any conflicting destination will stop the batch from starting.\n\nChoose No to cancel.",
                    display(&self.output)
                ),
            ))
        } else {
            None
        }
    }
    pub fn prepare_output(&self) -> Result<()> {
        fs::create_dir_all(&self.output)
            .context("Cannot create output folder. Check the drive and folder permissions.")?;
        ensure!(
            self.output.canonicalize()? == self.output,
            "Output folder changed while preparing it. Scan again."
        );
        tempfile::NamedTempFile::new_in(&self.output).context("Output folder is not writable")?;
        let parent = self
            .output
            .parent()
            .context("Output needs a parent folder for its temporary workspace")?;
        tempfile::NamedTempFile::new_in(parent)
            .context("The output parent folder is not writable for temporary data")?;
        Ok(())
    }
}

/// Display an ordinary DOS or UNC path while keeping the canonical PathBuf for I/O.
pub fn display(path: &Path) -> String {
    let text = path.to_string_lossy();
    if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{share}");
    }
    if let Some(drive) = text.strip_prefix(r"\\?\")
        && drive.as_bytes().get(1) == Some(&b':')
    {
        return drive.to_owned();
    }
    text.into_owned()
}

pub fn check_destination(output: &Path, destination: &Path) -> Result<()> {
    ensure!(
        !destination.try_exists()? && fs::symlink_metadata(destination).is_err(),
        "Output destination already exists (file or folder): {}. Nothing will be overwritten.",
        display(destination)
    );
    check_parents(output, destination)
}

/// An empty folder a copy-only batch creates. An existing folder inside the output is
/// reused as it is; a file in its place, or a link out of the output, is rejected.
pub fn check_folder(output: &Path, folder: &Path) -> Result<()> {
    if fs::symlink_metadata(folder).is_err() {
        return check_parents(output, folder);
    }
    ensure!(
        folder.is_dir(),
        "An output folder is blocked by an existing file: {}",
        display(folder)
    );
    ensure!(
        folder.canonicalize()?.starts_with(output),
        "An output subfolder link points outside the output folder: {}",
        display(folder)
    );
    Ok(())
}

/// The nearest existing parent below `output` must be a real folder inside it.
fn check_parents(output: &Path, destination: &Path) -> Result<()> {
    let mut parent = destination.parent();
    while let Some(path) = parent {
        if path == output {
            break;
        }
        if path.try_exists()? {
            ensure!(
                path.is_dir(),
                "An output subfolder is blocked by an existing file: {}",
                display(path)
            );
            ensure!(
                path.canonicalize()?.starts_with(output),
                "An output subfolder link points outside the output folder: {}",
                display(path)
            );
            break;
        }
        if fs::symlink_metadata(path).is_ok() {
            bail!("An output subfolder is a broken link: {}", display(path));
        }
        parent = path.parent();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn display_removes_only_windows_drive_and_unc_prefixes() {
        let cases = [
            (r"\\?\E:\Batch Mover\input", r"E:\Batch Mover\input"),
            (r"\\?\UNC\server\share\input", r"\\server\share\input"),
            (r"\\?\Volume{abc}\input", r"\\?\Volume{abc}\input"),
            (r"E:\input", r"E:\input"),
        ];
        for (path, expected) in cases {
            assert_eq!(display(Path::new(path)), expected);
        }
    }
    fn config(root: &Path) -> Config {
        Config {
            input: root.join("input"),
            output: root.join("new/deep/output"),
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
            sound: crate::model::SoundSettings::silent(),
            shutdown: crate::model::ShutdownSettings::default(),
            parallel: crate::model::Parallel::default(),
        }
    }
    #[test]
    fn inspection_does_not_create_and_approval_prepares_only_output() {
        let root = tempfile::tempdir().unwrap();
        let c = config(root.path());
        fs::create_dir(&c.input).unwrap();
        let review = inspect(&c).unwrap();
        assert!(review.missing_output);
        assert!(!c.output.exists());
        assert!(review.warning().unwrap().1.contains("Choose No to cancel"));
        review.prepare_output().unwrap();
        assert!(c.output.is_dir());
        assert!(!inspect(&c).unwrap().missing_output);
    }
    #[test]
    fn rejects_missing_input_files_overlap_and_relative_paths_without_creating() {
        let root = tempfile::tempdir().unwrap();
        let mut c = config(root.path());
        assert!(inspect(&c).is_err());
        assert!(!c.output.exists());
        fs::write(&c.input, b"file").unwrap();
        assert!(inspect(&c).is_err());
        fs::remove_file(&c.input).unwrap();
        fs::create_dir(&c.input).unwrap();
        c.output = c.input.join("child");
        assert!(inspect(&c).is_err());
        assert!(!c.output.exists());
        c.output = "relative".into();
        assert!(inspect(&c).is_err());
    }
    #[test]
    fn detects_nonempty_output_and_file_ancestors_without_overwrite() {
        let root = tempfile::tempdir().unwrap();
        let mut c = config(root.path());
        fs::create_dir(&c.input).unwrap();
        c.output = root.path().join("out");
        fs::create_dir(&c.output).unwrap();
        fs::write(c.output.join("album"), b"keep").unwrap();
        let review = inspect(&c).unwrap();
        assert!(review.nonempty_output);
        assert!(
            review
                .warning()
                .unwrap()
                .1
                .contains("will not be overwritten")
        );
        assert!(check_destination(&review.output, &review.output.join("album/photo.jpg")).is_err());
        assert!(check_destination(&review.output, &review.output.join("album")).is_err());
        c.output = c.output.join("album/child");
        assert!(inspect(&c).is_err());
        assert_eq!(fs::read(root.path().join("out/album")).unwrap(), b"keep");
    }
    #[test]
    #[cfg(windows)]
    fn rejects_unavailable_drive_and_reserved_names() {
        let root = tempfile::tempdir().unwrap();
        let mut c = config(root.path());
        fs::create_dir(&c.input).unwrap();
        if let Some(letter) =
            ('D'..='Z').find(|letter| !PathBuf::from(format!("{letter}:\\")).exists())
        {
            c.output = format!("{letter}:\\unavailable\\output").into();
            assert!(inspect(&c).is_err());
        }
        for name in ["CON", "bad?name", "trailing.", "LPT1.txt"] {
            c.output = root.path().join(name);
            assert!(inspect(&c).is_err());
        }
    }
}
