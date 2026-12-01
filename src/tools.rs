//! The external tools: HandBrakeCLI converts videos, 7-Zip extracts archives. Images need
//! neither. This module decides where each tool is looked for, in which order, and what state
//! it is in (`Status`), and it pins the HandBrakeCLI release that first-run setup downloads
//! (`HANDBRAKE`, installed by `crate::download`).
//!
//! Discovery order (the first existing file wins; nothing is run to pick it):
//!
//! - HandBrakeCLI: an app-managed copy of the pinned version
//!   (`<data>\tools\HandBrakeCLI\<version>\HandBrakeCLI.exe`), then app-managed copies of other
//!   versions (newest first, e.g. after the pin was bumped), then a system install under Program
//!   Files or `%LOCALAPPDATA%\Programs` (`HandBrakeCLI\` or `HandBrake\`), then `PATH`.
//! - 7-Zip: the copy bundled beside the app (`<app>\bin\7z.exe`), then a system install
//!   (Program Files, `%LOCALAPPDATA%\Programs\7-Zip`, `%LOCALAPPDATA%\7-Zip`), then `PATH`.
//!
//! A path the user chose (Advanced, or Locate… in setup) comes before all of these; it is
//! stored in `settings.json` only while it differs from what discovery finds
//! (`settings::override_of`).
use crate::worker;
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

/// The two tools the app runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Tool {
    HandBrake,
    SevenZip,
}
impl Tool {
    pub const ALL: [Tool; 2] = [Tool::HandBrake, Tool::SevenZip];
    /// The name shown in the app.
    pub fn name(self) -> &'static str {
        match self {
            Self::HandBrake => "HandBrakeCLI",
            Self::SevenZip => "7-Zip",
        }
    }
    /// The program name without extension: also the bare name a field holds when nothing
    /// was found.
    pub fn program(self) -> &'static str {
        match self {
            Self::HandBrake => "HandBrakeCLI",
            Self::SevenZip => "7z",
        }
    }
    /// The executable's file name.
    pub fn executable(self) -> String {
        if cfg!(windows) {
            format!("{}.exe", self.program())
        } else {
            self.program().to_owned()
        }
    }
    /// What the tool is for, in one line.
    pub fn purpose(self) -> &'static str {
        match self {
            Self::HandBrake => "Converts videos to MP4.",
            Self::SevenZip => "Extracts zip, 7z, rar and tar archives (Auto-extract).",
        }
    }
    /// The kind of file that needs it, for "N videos need HandBrakeCLI".
    pub fn files(self, count: usize) -> String {
        let noun = match (self, count) {
            (Self::HandBrake, 1) => "video",
            (Self::HandBrake, _) => "videos",
            (Self::SevenZip, 1) => "archive",
            (Self::SevenZip, _) => "archives",
        };
        format!("{count} {noun}")
    }
    /// The key in logs and settings.
    pub fn key(self) -> &'static str {
        match self {
            Self::HandBrake => "handbrake",
            Self::SevenZip => "sevenzip",
        }
    }
}

/// Where a tool's path came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// The user chose this path (Advanced, or Locate… in setup).
    Override,
    /// Downloaded by first-run setup into the data folder.
    AppManaged,
    /// Shipped beside the app (`bin\`).
    Bundled,
    /// A standard install location (Program Files, `%LOCALAPPDATA%\Programs`).
    System,
    /// Found on the search path.
    Path,
}
impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Self::Override => "chosen by you",
            Self::AppManaged => "downloaded by Batch Mover",
            Self::Bundled => "bundled with Batch Mover",
            Self::System => "installed on this PC",
            Self::Path => "on PATH",
        }
    }
    pub fn key(self) -> &'static str {
        match self {
            Self::Override => "override",
            Self::AppManaged => "app_managed",
            Self::Bundled => "bundled",
            Self::System => "system",
            Self::Path => "path",
        }
    }
}

/// The folders discovery looks in. `system` reads them from the environment; tests build
/// their own so they never see this machine's installs.
#[derive(Debug, Clone, Default)]
pub struct Search {
    /// The app folder: `bin\` beside it holds the bundled 7-Zip.
    pub root: PathBuf,
    /// The application data folder: `tools\` in it holds downloaded tools.
    pub data: PathBuf,
    /// `%ProgramFiles%`, `%ProgramW6432%`, `%ProgramFiles(x86)%`, without duplicates.
    pub program_files: Vec<PathBuf>,
    /// `%LOCALAPPDATA%`.
    pub local: Option<PathBuf>,
    /// The process `PATH`, then the user and machine `Path` from the registry (a PATH changed
    /// after the app or its parent started still counts).
    pub path: Vec<PathBuf>,
}
impl Search {
    pub fn system(root: &Path, data: &Path) -> Self {
        let mut program_files: Vec<PathBuf> = Vec::new();
        for variable in ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"] {
            if let Some(folder) = env::var_os(variable).filter(|v| !v.is_empty()) {
                let folder = PathBuf::from(folder);
                if !program_files.contains(&folder) {
                    program_files.push(folder);
                }
            }
        }
        Self {
            root: root.to_path_buf(),
            data: data.to_path_buf(),
            program_files,
            local: env::var_os("LOCALAPPDATA")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            path: search_paths(),
        }
    }
    /// `<data>\tools\HandBrakeCLI`: one folder per downloaded version.
    pub fn handbrake_versions(&self) -> PathBuf {
        handbrake_versions(&self.data)
    }
}

/// `<data>\tools\HandBrakeCLI`.
pub fn handbrake_versions(data: &Path) -> PathBuf {
    data.join("tools").join("HandBrakeCLI")
}

/// A place a tool may be, in discovery order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub path: PathBuf,
    pub source: Source,
}

/// Every place `tool` is looked for, in order (see the module documentation).
pub fn candidates(tool: Tool, search: &Search) -> Vec<Candidate> {
    let executable = tool.executable();
    let mut list = Vec::new();
    let mut add = |path: PathBuf, source: Source| {
        if !list.iter().any(|c: &Candidate| c.path == path) {
            list.push(Candidate { path, source });
        }
    };
    match tool {
        Tool::HandBrake => {
            let versions = search.handbrake_versions();
            add(
                versions.join(HANDBRAKE.version).join(&executable),
                Source::AppManaged,
            );
            for version in installed_versions(&versions) {
                add(versions.join(version).join(&executable), Source::AppManaged);
            }
            for folder in &search.program_files {
                add(
                    folder.join("HandBrakeCLI").join(&executable),
                    Source::System,
                );
                add(folder.join("HandBrake").join(&executable), Source::System);
            }
            if let Some(local) = &search.local {
                let programs = local.join("Programs");
                add(
                    programs.join("HandBrakeCLI").join(&executable),
                    Source::System,
                );
                add(programs.join("HandBrake").join(&executable), Source::System);
            }
        }
        Tool::SevenZip => {
            add(search.root.join("bin").join(&executable), Source::Bundled);
            for folder in &search.program_files {
                add(folder.join("7-Zip").join(&executable), Source::System);
            }
            if let Some(local) = &search.local {
                add(
                    local.join("Programs").join("7-Zip").join(&executable),
                    Source::System,
                );
                add(local.join("7-Zip").join(&executable), Source::System);
            }
        }
    }
    for folder in search.path.iter().filter(|p| !p.as_os_str().is_empty()) {
        add(folder.join(&executable), Source::Path);
    }
    list
}

/// The folder names below `versions` that look like versions (`1.11.2`), newest first.
/// Temporary folders of an install in progress (`.staging-…`) are not versions.
fn installed_versions(versions: &Path) -> Vec<String> {
    let mut found: Vec<(Vec<u64>, String)> = std::fs::read_dir(versions)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name().into_string().ok()?;
            let parts = version_parts(&name)?;
            Some((parts, name))
        })
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().map(|(_, name)| name).collect()
}

fn version_parts(name: &str) -> Option<Vec<u64>> {
    name.split('.').map(|part| part.parse().ok()).collect()
}

/// The first candidate that exists.
pub fn discover(tool: Tool, search: &Search) -> Option<Candidate> {
    candidates(tool, search)
        .into_iter()
        .find(|c| c.path.is_file())
}

/// The discovered path, or the bare program name when nothing exists, so the scan-time
/// check reports the tool as missing.
pub fn discovered_path(tool: Tool, search: &Search) -> PathBuf {
    discover(tool, search).map_or_else(|| tool.program().into(), |c| c.path)
}

/// The bare program name (`HandBrakeCLI`, `7z`), as a field holds it when nothing was found.
pub fn is_bare(path: &Path) -> bool {
    path.is_relative() && path.components().count() == 1
}

/// Where `path` comes from: the candidate it is (an app-managed copy, the bundled one, a
/// system install, a PATH entry), else a path the user chose.
pub fn source_of(tool: Tool, path: &Path, search: &Search) -> Source {
    let path = plain(path);
    candidates(tool, search)
        .into_iter()
        .find(|c| same(&c.path, &path))
        .map_or(Source::Override, |c| c.source)
}

fn plain(path: &Path) -> PathBuf {
    crate::settings::plain(&path.to_string_lossy())
}

/// Paths compare without case on Windows.
fn same(a: &Path, b: &Path) -> bool {
    if cfg!(windows) {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}

/// What the setup screen shows for a tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// It ran and reported `version`.
    Found {
        path: PathBuf,
        version: String,
        source: Source,
    },
    /// Nothing at any discovery location, and no path chosen.
    Missing,
    /// A file is there but it does not work as the tool (or the chosen file is gone).
    Broken {
        path: PathBuf,
        source: Source,
        error: String,
    },
}
impl Status {
    pub fn is_found(&self) -> bool {
        matches!(self, Self::Found { .. })
    }
    /// The path, for Found and Broken.
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Found { path, .. } | Self::Broken { path, .. } => Some(path),
            Self::Missing => None,
        }
    }
    pub fn key(&self) -> &'static str {
        match self {
            Self::Found { .. } => "found",
            Self::Missing => "missing",
            Self::Broken { .. } => "broken",
        }
    }
}

/// The status of the tool at `path` (the field's value: a chosen path, a discovered one or
/// the bare program name). Runs `check` once when a file is there; never for a missing one.
pub fn status(
    tool: Tool,
    path: &Path,
    search: &Search,
    check: impl Fn(Tool, &Path) -> Result<String>,
) -> Status {
    let path = plain(path);
    let (path, source) = if path.as_os_str().is_empty() || is_bare(&path) {
        // A bare name runs from PATH: the first PATH entry that has it.
        let executable = tool.executable();
        let name = if path.as_os_str().is_empty() {
            executable.clone()
        } else if path.extension().is_none() && cfg!(windows) {
            format!("{}.exe", path.display())
        } else {
            path.display().to_string()
        };
        match search
            .path
            .iter()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.join(&name))
            .find(|p| p.is_file())
        {
            Some(found) => (found, Source::Path),
            None => return Status::Missing,
        }
    } else {
        let source = source_of(tool, &path, search);
        (path, source)
    };
    if !path.is_file() {
        return Status::Broken {
            path,
            source,
            error: "The file does not exist.".into(),
        };
    }
    match check(tool, &path) {
        Ok(version) => Status::Found {
            path,
            version,
            source,
        },
        Err(error) => Status::Broken {
            path,
            source,
            error: format!("{error:#}"),
        },
    }
}

/// How long `--version` or `7z i` may take. HandBrakeCLI probes the GPU encoders first,
/// which takes about a second.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(30);

/// Run the tool the way the app will and return the version it reports. No console window
/// opens (`worker::capture`).
pub fn check(tool: Tool, path: &Path) -> Result<String> {
    match tool {
        Tool::HandBrake => {
            let run = worker::capture(Command::new(path).arg("--version"), None, CHECK_TIMEOUT)?;
            let version = handbrake_version(&run.stdout);
            ensure!(
                run.code == Some(0) && version.is_some(),
                "{} does not identify itself as HandBrakeCLI (exit code {:?})",
                path.display(),
                run.code
            );
            version.context("no version")
        }
        Tool::SevenZip => {
            let run = worker::capture(Command::new(path).arg("i"), None, CHECK_TIMEOUT)?;
            let version = sevenzip_version(&run.stdout);
            ensure!(
                run.code == Some(0) && version.is_some(),
                "{} does not identify itself as 7-Zip (exit code {:?})",
                path.display(),
                run.code
            );
            version.context("no version")
        }
    }
}

/// `HandBrake 1.11.2` on stdout of `HandBrakeCLI --version` (the log goes to stderr).
pub fn handbrake_version(stdout: &str) -> Option<String> {
    stdout.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("HandBrake ")?;
        let version = rest.split_whitespace().next()?;
        version
            .starts_with(|c: char| c.is_ascii_digit())
            .then(|| version.to_owned())
    })
}

/// `7-Zip 26.06 (x64) : Copyright …` (or `7-Zip (a) 23.01 …`) at the top of `7z i`.
pub fn sevenzip_version(stdout: &str) -> Option<String> {
    stdout.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("7-Zip")?;
        rest.split_whitespace()
            .find(|word| word.starts_with(|c: char| c.is_ascii_digit()))
            .map(str::to_owned)
    })
}

/// A pinned download: the official HandBrakeCLI zip for this architecture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Release {
    pub version: &'static str,
    /// The asset's file name, also the name of the partial download.
    pub file: &'static str,
    pub url: &'static str,
    /// Lower-case hex, from <https://handbrake.fr/checksums.php> (the same value GitHub lists
    /// as the asset's digest).
    pub sha256: &'static str,
    pub size: u64,
}

/// HandBrakeCLI 1.11.2 (released 2026-06-07), the newest stable release when this was
/// pinned; the bundled presets import and encode with it. To bump: see
/// `docs/porting-milestones.md`, roadmap item 4.
pub const HANDBRAKE_X64: Release = Release {
    version: "1.11.2",
    file: "HandBrakeCLI-1.11.2-win-x86_64.zip",
    url: "https://github.com/HandBrake/HandBrake/releases/download/1.11.2/HandBrakeCLI-1.11.2-win-x86_64.zip",
    sha256: "80bfe8d5f5d11cc3ef76b834add3ed4e82dee6523ffeb435c283f88b1a21f09d",
    size: 25_721_458,
};
/// The same release for Windows on Arm.
pub const HANDBRAKE_ARM64: Release = Release {
    version: "1.11.2",
    file: "HandBrakeCLI-1.11.2-win-aarch64.zip",
    url: "https://github.com/HandBrake/HandBrake/releases/download/1.11.2/HandBrakeCLI-1.11.2-win-aarch64.zip",
    sha256: "708ac040bf1ca41d46dbe5f355b588863d60366a67072a974e6829c314ac060d",
    size: 19_316_730,
};
/// The release setup downloads on this build's architecture.
pub const HANDBRAKE: Release = if cfg!(target_arch = "aarch64") {
    HANDBRAKE_ARM64
} else {
    HANDBRAKE_X64
};

/// `PATH`, then the user and machine `Path` from the registry, with `%VAR%` expanded.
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
fn expand_environment(value: &str) -> std::ffi::OsString {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A machine with nothing installed: every folder is below `temp`.
    fn isolated(temp: &Path) -> Search {
        let search = Search {
            root: temp.join("app"),
            data: temp.join("data"),
            program_files: vec![temp.join("Program Files"), temp.join("Program Files (x86)")],
            local: Some(temp.join("Local")),
            path: vec![temp.join("path one"), PathBuf::new(), temp.join("path two")],
        };
        for folder in [&search.root, &search.data]
            .into_iter()
            .chain(&search.program_files)
            .chain(&search.path)
            .chain(search.local.iter())
        {
            if !folder.as_os_str().is_empty() {
                fs::create_dir_all(folder).unwrap();
            }
        }
        search
    }
    fn put(path: &Path) -> PathBuf {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"fixture").unwrap();
        path.to_path_buf()
    }
    fn found(tool: Tool, search: &Search) -> Option<(PathBuf, Source)> {
        discover(tool, search).map(|c| (c.path, c.source))
    }

    #[test]
    fn handbrake_discovery_prefers_the_pinned_download_then_older_downloads_then_installs_then_path()
     {
        let temp = tempfile::tempdir().unwrap();
        let s = isolated(temp.path());
        let exe = Tool::HandBrake.executable();
        assert_eq!(found(Tool::HandBrake, &s), None);
        assert_eq!(
            discovered_path(Tool::HandBrake, &s),
            PathBuf::from("HandBrakeCLI")
        );
        let on_path = put(&s.path[2].join(&exe));
        assert_eq!(found(Tool::HandBrake, &s), Some((on_path, Source::Path)));
        // PATH order counts: the first entry wins.
        let first = put(&s.path[0].join(&exe));
        assert_eq!(
            found(Tool::HandBrake, &s),
            Some((first.clone(), Source::Path))
        );
        let local = put(&temp.path().join("Local/Programs/HandBrakeCLI").join(&exe));
        assert_eq!(found(Tool::HandBrake, &s), Some((local, Source::System)));
        let x86 = put(&s.program_files[1].join("HandBrake").join(&exe));
        assert_eq!(
            found(Tool::HandBrake, &s),
            Some((x86.clone(), Source::System))
        );
        let system = put(&s.program_files[0].join("HandBrakeCLI").join(&exe));
        assert_eq!(
            found(Tool::HandBrake, &s),
            Some((system.clone(), Source::System))
        );
        // Downloads by the app: an older version, a newer non-pinned one, a staging folder.
        let versions = s.handbrake_versions();
        put(&versions.join("1.9.0").join(&exe));
        let newer = put(&versions.join("1.10.2").join(&exe));
        put(&versions.join(".staging-x").join(&exe));
        assert_eq!(
            found(Tool::HandBrake, &s),
            Some((newer.clone(), Source::AppManaged))
        );
        let pinned = put(&versions.join(HANDBRAKE.version).join(&exe));
        assert_eq!(
            found(Tool::HandBrake, &s),
            Some((pinned.clone(), Source::AppManaged))
        );
        // Each path is classified by where discovery would find it; others were chosen.
        assert_eq!(source_of(Tool::HandBrake, &newer, &s), Source::AppManaged);
        assert_eq!(source_of(Tool::HandBrake, &system, &s), Source::System);
        assert_eq!(source_of(Tool::HandBrake, &first, &s), Source::Path);
        assert_eq!(
            source_of(Tool::HandBrake, &temp.path().join("mine.exe"), &s),
            Source::Override
        );
        // A bundled 7-Zip is not a HandBrake location.
        assert_eq!(
            source_of(Tool::HandBrake, &s.root.join("bin").join(&exe), &s),
            Source::Override
        );
    }

    #[test]
    fn sevenzip_discovery_prefers_the_bundled_copy_then_installs_then_path() {
        let temp = tempfile::tempdir().unwrap();
        let s = isolated(temp.path());
        let exe = Tool::SevenZip.executable();
        assert_eq!(discovered_path(Tool::SevenZip, &s), PathBuf::from("7z"));
        let on_path = put(&s.path[0].join(&exe));
        assert_eq!(found(Tool::SevenZip, &s), Some((on_path, Source::Path)));
        let local = put(&temp.path().join("Local/7-Zip").join(&exe));
        assert_eq!(found(Tool::SevenZip, &s), Some((local, Source::System)));
        let programs = put(&temp.path().join("Local/Programs/7-Zip").join(&exe));
        assert_eq!(found(Tool::SevenZip, &s), Some((programs, Source::System)));
        let system = put(&s.program_files[0].join("7-Zip").join(&exe));
        assert_eq!(
            found(Tool::SevenZip, &s),
            Some((system.clone(), Source::System))
        );
        let bundled = put(&s.root.join("bin").join(&exe));
        assert_eq!(
            found(Tool::SevenZip, &s),
            Some((bundled.clone(), Source::Bundled))
        );
        assert_eq!(source_of(Tool::SevenZip, &system, &s), Source::System);
        // The `\\?\` prefix of a scanned session does not make it an override.
        let verbatim = PathBuf::from(format!(r"\\?\{}", bundled.display()));
        if cfg!(windows) {
            assert_eq!(source_of(Tool::SevenZip, &verbatim, &s), Source::Bundled);
        }
    }

    #[test]
    fn status_runs_the_check_only_for_a_file_that_is_there() {
        let temp = tempfile::tempdir().unwrap();
        let s = isolated(temp.path());
        let exe = Tool::HandBrake.executable();
        let calls = std::cell::RefCell::new(Vec::new());
        let check = |tool: Tool, path: &Path| -> Result<String> {
            calls.borrow_mut().push(path.to_path_buf());
            ensure!(tool == Tool::HandBrake, "wrong tool");
            ensure!(
                !path.to_string_lossy().contains("broken"),
                "fixture: crashed"
            );
            Ok("1.11.2".into())
        };
        // Nothing found: the field holds the bare name.
        assert_eq!(
            status(Tool::HandBrake, Path::new("HandBrakeCLI"), &s, check),
            Status::Missing
        );
        assert_eq!(
            status(Tool::HandBrake, Path::new(""), &s, check),
            Status::Missing
        );
        assert!(calls.borrow().is_empty());
        // A bare name resolves on PATH.
        let on_path = put(&s.path[0].join(&exe));
        assert_eq!(
            status(Tool::HandBrake, Path::new("HandBrakeCLI"), &s, check),
            Status::Found {
                path: on_path.clone(),
                version: "1.11.2".into(),
                source: Source::Path
            }
        );
        // A downloaded copy.
        let pinned = put(&s.handbrake_versions().join(HANDBRAKE.version).join(&exe));
        assert_eq!(
            status(Tool::HandBrake, &pinned, &s, check),
            Status::Found {
                path: pinned.clone(),
                version: "1.11.2".into(),
                source: Source::AppManaged
            }
        );
        // A chosen file that fails its check, and one that is gone.
        let broken = put(&temp.path().join("broken").join(&exe));
        let Status::Broken { source, error, .. } = status(Tool::HandBrake, &broken, &s, check)
        else {
            panic!("expected Broken");
        };
        assert_eq!(source, Source::Override);
        assert!(error.contains("crashed"), "{error}");
        let gone = temp.path().join("gone").join(&exe);
        let before = calls.borrow().len();
        assert!(matches!(
            status(Tool::HandBrake, &gone, &s, check),
            Status::Broken { ref error, .. } if error.contains("does not exist")
        ));
        assert_eq!(calls.borrow().len(), before, "a missing file is never run");
    }

    #[test]
    fn versions_are_read_from_the_tools_own_output() {
        assert_eq!(
            handbrake_version("HandBrake 1.11.2\n").as_deref(),
            Some("1.11.2")
        );
        assert_eq!(
            handbrake_version("[17:01] log line\r\nHandBrake 1.8.1\r\n").as_deref(),
            Some("1.8.1")
        );
        assert_eq!(handbrake_version("HandBrake has crashed"), None);
        assert_eq!(handbrake_version(""), None);
        assert_eq!(
            sevenzip_version(
                "\n7-Zip 26.06 (x64) : Copyright (c) 1999-2026 Igor Pavlov : 2026-05-01\n"
            )
            .as_deref(),
            Some("26.06")
        );
        assert_eq!(
            sevenzip_version("7-Zip (a) 23.01 (x64) : Copyright").as_deref(),
            Some("23.01")
        );
        assert_eq!(sevenzip_version("p7zip"), None);
    }

    /// Real processes: batch files stand in for the tools (`cmd` runs them), and a text file
    /// named `.exe` is a broken one.
    #[test]
    #[cfg(windows)]
    fn the_real_check_runs_the_tool_without_a_console_and_reads_its_version() {
        let temp = tempfile::tempdir().unwrap();
        let handbrake = temp.path().join("HandBrakeCLI.bat");
        fs::write(
            &handbrake,
            "@echo off\r\nif \"%1\"==\"--version\" (echo HandBrake 9.8.7& echo log 1>&2& exit /b 0)\r\nexit /b 3\r\n",
        )
        .unwrap();
        assert_eq!(check(Tool::HandBrake, &handbrake).unwrap(), "9.8.7");
        let sevenzip = temp.path().join("7z.bat");
        fs::write(
            &sevenzip,
            "@echo off\r\necho.\r\necho 7-Zip 26.06 (x64) : Copyright (c) 1999-2026 Igor Pavlov\r\n",
        )
        .unwrap();
        assert_eq!(check(Tool::SevenZip, &sevenzip).unwrap(), "26.06");
        // 7-Zip is not HandBrake.
        let error = check(Tool::HandBrake, &sevenzip).unwrap_err();
        assert!(format!("{error:#}").contains("HandBrakeCLI"), "{error:#}");
        let fake = temp.path().join("HandBrakeCLI.exe");
        fs::write(&fake, b"not a program").unwrap();
        assert!(check(Tool::HandBrake, &fake).is_err());
        assert!(check(Tool::HandBrake, &temp.path().join("missing.exe")).is_err());
    }

    #[test]
    fn the_pinned_release_is_an_official_https_asset_with_a_full_hash() {
        for release in [HANDBRAKE_X64, HANDBRAKE_ARM64] {
            assert!(
                release
                    .url
                    .starts_with("https://github.com/HandBrake/HandBrake/releases/download/")
            );
            assert!(release.url.ends_with(release.file));
            assert!(release.url.contains(release.version));
            assert_eq!(release.sha256.len(), 64);
            assert!(
                release
                    .sha256
                    .chars()
                    .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
            );
            assert!(release.size > 10_000_000);
        }
    }
}
