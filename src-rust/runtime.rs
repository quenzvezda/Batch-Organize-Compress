//! Runtime locations must work when launched from Explorer without Cargo.
use anyhow::{Context, Result};
use std::{
    env,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};

pub struct Locations {
    pub root: PathBuf,
    pub checkpoint: PathBuf,
    pub preset: PathBuf,
    pub python: PathBuf,
    pub handbrake: PathBuf,
    pub ffprobe: PathBuf,
    pub ffmpeg: PathBuf,
}

fn root_for(executable: &Path) -> PathBuf {
    let folder = executable.parent().unwrap_or(Path::new("."));
    // Cargo's target/debug and target/release are development locations only.
    if matches!(
        folder.file_name().and_then(|s| s.to_str()),
        Some("debug" | "release")
    ) && let Some(root) = folder.parent().and_then(Path::parent)
        && root.join("Cargo.toml").is_file()
    {
        return root.to_path_buf();
    }
    folder.to_path_buf()
}

pub fn discover() -> Result<Locations> {
    let root = root_for(&env::current_exe().context("Cannot locate the application executable")?);
    let data = env::var_os("LOCALAPPDATA")
        .or_else(|| env::var_os("XDG_DATA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| root.clone())
        .join("BatchMover");
    fs::create_dir_all(&data).context("Cannot create the application data folder")?;
    let existing = root.join("config/NVENC 1080p30 35Q.json");
    let preset = if existing.is_file() {
        existing
    } else {
        let path = data.join("default-video-preset.json");
        if !path.is_file() {
            fs::write(&path, include_bytes!("../config/NVENC 1080p30 35Q.json"))?;
        }
        path
    };
    // Preserve an existing development checkpoint; installed copies use user data.
    let legacy = root.join("sessions/rust-session.json");
    let checkpoint = if root.join("Cargo.toml").is_file() && legacy.is_file() {
        legacy
    } else {
        data.join("rust-session.json")
    };
    let paths = search_paths();
    Ok(Locations {
        root,
        checkpoint,
        preset,
        python: find_tool("python", &paths),
        handbrake: find_tool("HandBrakeCLI", &paths),
        ffprobe: find_tool("ffprobe", &paths),
        ffmpeg: find_tool("ffmpeg", &paths),
    })
}

/// `ffprobe` on the search path, or the bare name. Also the serde default for sessions
/// written before metadata restoration.
pub fn ffprobe() -> PathBuf {
    find_tool("ffprobe", &search_paths())
}
/// `ffmpeg` on the search path, or the bare name.
pub fn ffmpeg() -> PathBuf {
    find_tool("ffmpeg", &search_paths())
}

fn search_paths() -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> =
        env::split_paths(&env::var_os("PATH").unwrap_or_default()).collect();
    #[cfg(windows)]
    {
        for (hive, key) in [
            (winreg::HKCU, "Environment"),
            (
                winreg::HKLM,
                "SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Environment",
            ),
        ] {
            if let Ok(key) = hive.open_subkey(key)
                && let Ok(value) = key.get_value::<String, _>("Path")
            {
                paths.extend(env::split_paths(&expand_environment(&value)));
            }
        }
    }
    paths
}

#[cfg(windows)]
fn expand_environment(value: &str) -> OsString {
    let mut expanded = String::new();
    let mut remaining = value;
    while let Some(start) = remaining.find('%') {
        expanded.push_str(&remaining[..start]);
        let rest = &remaining[start + 1..];
        let Some(end) = rest.find('%') else {
            expanded.push_str(&remaining[start..]);
            return expanded.into();
        };
        let name = &rest[..end];
        expanded.push_str(&env::var(name).unwrap_or_else(|_| format!("%{name}%")));
        remaining = &rest[end + 1..];
    }
    expanded.push_str(remaining);
    expanded.into()
}

fn find_tool(name: &str, paths: &[PathBuf]) -> PathBuf {
    let executable = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_owned()
    };
    paths
        .iter()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.join(&executable))
        .find(|p| p.is_file())
        .unwrap_or_else(|| name.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn installed_executable_uses_its_own_folder_not_the_build_folder() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("Portable App");
        fs::create_dir(&folder).unwrap();
        assert_eq!(root_for(&folder.join("Batch Mover.exe")), folder);
        fs::write(temp.path().join("Cargo.toml"), b"[package]").unwrap();
        let debug = temp.path().join("target/debug");
        fs::create_dir_all(&debug).unwrap();
        assert_eq!(root_for(&debug.join("batch-mover.exe")), temp.path());
    }
    #[test]
    fn executable_lookup_preserves_spaces() {
        let temp = tempfile::tempdir().unwrap();
        let name = if cfg!(windows) {
            "python.exe"
        } else {
            "python"
        };
        fs::write(temp.path().join(name), b"fixture").unwrap();
        assert_eq!(
            find_tool("python", &[temp.path().to_path_buf()]),
            temp.path().join(name)
        );
    }
}
