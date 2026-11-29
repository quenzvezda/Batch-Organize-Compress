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
    pub handbrake: PathBuf,
    pub ffprobe: PathBuf,
    pub ffmpeg: PathBuf,
    pub sevenzip: PathBuf,
    /// The default archive password vault, `config/archive_passwords.json` beside the app.
    pub vault: PathBuf,
    /// Remembered user settings (`crate::settings`): always in the data folder, also for a
    /// development checkout whose checkpoint stays under `sessions`.
    pub settings: PathBuf,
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
    let sevenzip = find_sevenzip(&root, &paths);
    let vault = crate::vault::default_path(&root);
    Ok(Locations {
        root,
        checkpoint,
        preset,
        handbrake: find_tool("HandBrakeCLI", &paths),
        ffprobe: find_tool("ffprobe", &paths),
        ffmpeg: find_tool("ffmpeg", &paths),
        sevenzip,
        vault,
        settings: data.join(crate::settings::FILE),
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

/// `7z.exe` as `discover` finds it. Also the serde default for sessions written before
/// archive support.
pub fn sevenzip() -> PathBuf {
    let root = env::current_exe()
        .map(|exe| root_for(&exe))
        .unwrap_or_else(|_| PathBuf::from("."));
    find_sevenzip(&root, &search_paths())
}

/// The default password vault, as `discover` places it. Also the serde default for sessions
/// written before the vault.
pub fn vault() -> PathBuf {
    let root = env::current_exe()
        .map(|exe| root_for(&exe))
        .unwrap_or_else(|_| PathBuf::from("."));
    crate::vault::default_path(&root)
}

/// 7-Zip's console `7z.exe`: a copy bundled in `bin`, then the standard 7-Zip installs under
/// Program Files and the user's local programs, then the search path. The bare name when
/// none exists, so the scan-time check reports it.
fn find_sevenzip(root: &Path, paths: &[PathBuf]) -> PathBuf {
    let executable = if cfg!(windows) { "7z.exe" } else { "7z" };
    let mut candidates = vec![root.join("bin").join(executable)];
    for variable in ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"] {
        if let Some(folder) = env::var_os(variable) {
            candidates.push(PathBuf::from(folder).join("7-Zip").join(executable));
        }
    }
    if let Some(local) = env::var_os("LOCALAPPDATA") {
        let local = PathBuf::from(local);
        candidates.push(local.join("Programs").join("7-Zip").join(executable));
        candidates.push(local.join("7-Zip").join(executable));
    }
    candidates
        .into_iter()
        .find(|p| p.is_file())
        .unwrap_or_else(|| find_tool("7z", paths))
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
    fn sevenzip_prefers_the_bundled_copy_then_installs_then_path() {
        let temp = tempfile::tempdir().unwrap();
        let name = if cfg!(windows) { "7z.exe" } else { "7z" };
        let on_path = temp.path().join("path dir");
        fs::create_dir(&on_path).unwrap();
        fs::write(on_path.join(name), b"fixture").unwrap();
        let root = temp.path().join("app");
        fs::create_dir_all(root.join("bin")).unwrap();
        let found = find_sevenzip(&root, std::slice::from_ref(&on_path));
        // Without a bundled copy: an installed 7-Zip if this machine has one, else PATH.
        assert!(found.ends_with(name), "{}", found.display());
        fs::write(root.join("bin").join(name), b"bundled").unwrap();
        assert_eq!(
            find_sevenzip(&root, &[on_path]),
            root.join("bin").join(name)
        );
        let nowhere = temp.path().join("empty");
        fs::create_dir(&nowhere).unwrap();
        let bare = find_sevenzip(&nowhere, &[]);
        assert!(
            bare == Path::new("7z") || bare.ends_with(name),
            "{}",
            bare.display()
        );
    }
    #[test]
    fn executable_lookup_preserves_spaces() {
        let temp = tempfile::tempdir().unwrap();
        let name = if cfg!(windows) {
            "HandBrakeCLI.exe"
        } else {
            "HandBrakeCLI"
        };
        fs::write(temp.path().join(name), b"fixture").unwrap();
        assert_eq!(
            find_tool("HandBrakeCLI", &[temp.path().to_path_buf()]),
            temp.path().join(name)
        );
    }
}
