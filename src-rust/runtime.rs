//! Runtime locations must work when launched from Explorer without Cargo, and from an
//! installed, read-only app folder: the app only reads beside itself (the bundled presets,
//! a bundled `bin\7z.exe`). Everything it writes goes to the application data folder
//! (`%LOCALAPPDATA%\BatchMover`: settings, checkpoint and its lock, the pending-shutdown
//! record, logs, the default vault, the fallback preset), the user's output folder and its
//! `.batch-mover-temp` workspace, or the system temp folder.
use anyhow::{Context, Result};
use std::{
    env,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};

/// The checkpoint's file name in the data folder.
pub const CHECKPOINT: &str = "rust-session.json";

pub struct Locations {
    /// The folder of the executable, or the checkout for a Cargo build. Only read.
    pub root: PathBuf,
    /// The application data folder, `%LOCALAPPDATA%\BatchMover`.
    pub data: PathBuf,
    /// `root` is a source checkout (it has `Cargo.toml`): `cargo run`, or `Batch Mover.exe`
    /// built into the checkout.
    pub development: bool,
    /// Always `rust-session.json` in the data folder; its lock, logs and the pending-shutdown
    /// record sit beside it. Only after a failed one-time copy of a development checkpoint is
    /// that one used for the launch (see `migrations`).
    pub checkpoint: PathBuf,
    /// The bundled presets folder, `config` beside the app. Preset Browse starts here.
    pub presets: PathBuf,
    pub preset: PathBuf,
    pub handbrake: PathBuf,
    pub ffprobe: PathBuf,
    pub ffmpeg: PathBuf,
    pub sevenzip: PathBuf,
    /// The default archive password vault, `archive_passwords.json` in the data folder; the
    /// former default beside the app only while copying it failed (see `migrate_vault`).
    pub vault: PathBuf,
    /// Remembered user settings (`crate::settings`), in the data folder.
    pub settings: PathBuf,
    /// The source and destination folders without remembered ones: `input` and `output` in a
    /// development checkout, empty (the user chooses) for an installed copy.
    pub input: PathBuf,
    pub output: PathBuf,
    /// One-time copies from former locations made at this start, for the log and a notice.
    pub migrations: Vec<Migration>,
}

/// A file copied once from its former location at startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Migration {
    /// `vault` or `checkpoint`.
    pub what: &'static str,
    pub from: PathBuf,
    pub to: PathBuf,
    /// Why the copy failed; the former file is used for this launch then.
    pub error: Option<String>,
}
impl Migration {
    /// The notice for the action bar. Paths only, never contents.
    pub fn notice(&self) -> String {
        let name = match self.what {
            "vault" => "archive password vault",
            _ => "saved queue",
        };
        match &self.error {
            None => format!(
                "Your {name} was copied from {} to {}, where it is kept from now on. The original was left in place.",
                self.from.display(),
                self.to.display()
            ),
            Some(error) => format!(
                "Your {name} could not be copied from {} to {} ({error}), so the old file is used for now. The copy is tried again at the next start.",
                self.from.display(),
                self.to.display()
            ),
        }
    }
    /// The log event: `vault_migrated`, `checkpoint_migration_failed`, …
    pub fn event(&self) -> &'static str {
        match (self.what, self.error.is_some()) {
            ("vault", false) => "vault_migrated",
            ("vault", true) => "vault_migration_failed",
            (_, false) => "checkpoint_migrated",
            (_, true) => "checkpoint_migration_failed",
        }
    }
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

/// `%LOCALAPPDATA%\BatchMover` (else `$XDG_DATA_HOME/BatchMover`). Never the app folder.
fn data_folder() -> Option<PathBuf> {
    env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .or_else(|| env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()))
        .map(|base| PathBuf::from(base).join("BatchMover"))
}

pub fn discover() -> Result<Locations> {
    let root = root_for(&env::current_exe().context("Cannot locate the application executable")?);
    let data = data_folder().context(
        "Cannot find the application data folder: the LOCALAPPDATA environment variable is not set",
    )?;
    locate(root, data)
}

/// The locations for an app in `root` with its data in `data`. Creates `data` (and, when
/// `root` has no bundled default preset, a copy of the embedded one there); writes nothing
/// under `root`. A checkpoint of a development checkout under `sessions` is copied to `data`
/// once.
fn locate(root: PathBuf, data: PathBuf) -> Result<Locations> {
    fs::create_dir_all(&data).context("Cannot create the application data folder")?;
    let development = root.join("Cargo.toml").is_file();
    let presets = root.join("config");
    let existing = presets.join("NVENC 1080p30 35Q.json");
    let preset = if existing.is_file() {
        existing
    } else {
        let path = data.join("default-video-preset.json");
        if !path.is_file() {
            fs::write(&path, include_bytes!("../config/NVENC 1080p30 35Q.json"))?;
        }
        path
    };
    let mut migrations = Vec::new();
    let checkpoint = migrate_checkpoint(&root, &data, &mut migrations);
    let (input, output) = default_folders(&root, development);
    let paths = search_paths();
    let sevenzip = find_sevenzip(&root, &paths);
    Ok(Locations {
        vault: crate::vault::default_path(&data),
        settings: data.join(crate::settings::FILE),
        handbrake: find_tool("HandBrakeCLI", &paths),
        ffprobe: find_tool("ffprobe", &paths),
        ffmpeg: find_tool("ffmpeg", &paths),
        sevenzip,
        root,
        data,
        development,
        checkpoint,
        presets,
        preset,
        input,
        output,
        migrations,
    })
}

/// The checkpoint in `data`. Earlier builds kept a development checkout's checkpoint in
/// `<root>\sessions\rust-session.json` while one existed there; it is copied to `data` once
/// (when `data` has none) and left in place. When that copy fails, the old one is used for
/// this launch so its queue stays available.
fn migrate_checkpoint(root: &Path, data: &Path, migrations: &mut Vec<Migration>) -> PathBuf {
    let checkpoint = data.join(CHECKPOINT);
    let legacy = root.join("sessions").join(CHECKPOINT);
    if checkpoint.exists() || !legacy.is_file() {
        return checkpoint;
    }
    let error = crate::vault::copy_new(&legacy, &checkpoint)
        .err()
        .map(|e| format!("{e:#}"));
    let used = if error.is_some() {
        legacy.clone()
    } else {
        checkpoint.clone()
    };
    migrations.push(Migration {
        what: "checkpoint",
        from: legacy,
        to: checkpoint,
        error,
    });
    used
}

/// `input` and `output` beside a development checkout's sources; empty for an installed
/// copy, whose own folder is no place for the user's media (and may be read-only). The
/// sidebar then asks the user to choose.
fn default_folders(root: &Path, development: bool) -> (PathBuf, PathBuf) {
    if development {
        (root.join("input"), root.join("output"))
    } else {
        (PathBuf::new(), PathBuf::new())
    }
}

impl Locations {
    /// Copy the former default vault (`config\archive_passwords.json` beside the app) to the
    /// new default once, unless the user chose a vault in the settings (`chosen`). When the
    /// copy fails the former file stays the default for this launch, so its passwords are
    /// still tried.
    pub fn migrate_vault(&mut self, chosen: bool) {
        let legacy = crate::vault::legacy_path(&self.root);
        let error = match crate::vault::migrate(&legacy, &self.vault, chosen) {
            crate::vault::Migration::NotNeeded => return,
            crate::vault::Migration::Copied => None,
            crate::vault::Migration::Failed(error) => Some(error),
        };
        let to = if error.is_some() {
            std::mem::replace(&mut self.vault, legacy.clone())
        } else {
            self.vault.clone()
        };
        self.migrations.push(Migration {
            what: "vault",
            from: legacy,
            to,
            error,
        });
    }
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
/// written before the vault. Creates nothing. (Sessions written later record their vault,
/// also the former default beside the app; the GUI maps that one to the copy, see `ui`.)
pub fn vault() -> PathBuf {
    let data = data_folder().unwrap_or_else(|| env::temp_dir().join("BatchMover"));
    crate::vault::default_path(&data)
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
    /// Every entry under `root` with its size and (files) modified time, to prove nothing
    /// changed.
    fn snapshot(root: &Path) -> Vec<(PathBuf, u64, Option<std::time::SystemTime>)> {
        let mut entries: Vec<_> = walkdir::WalkDir::new(root)
            .into_iter()
            .map(|e| {
                let e = e.unwrap();
                let meta = e.metadata().unwrap();
                // A folder's own modified time is not compared: NTFS may record the
                // creation of its last entry a moment late. Its entries are compared.
                let modified = meta.is_file().then(|| meta.modified().ok()).flatten();
                (e.path().to_path_buf(), meta.len(), modified)
            })
            .collect();
        entries.sort();
        entries
    }
    /// An installed copy: the executable and the bundled presets, as the installer ships them.
    fn installed(temp: &Path) -> PathBuf {
        let root = temp.join("Programs").join("Batch Mover");
        fs::create_dir_all(root.join("config")).unwrap();
        fs::write(root.join("Batch Mover.exe"), b"exe").unwrap();
        fs::write(root.join("config").join("NVENC 1080p30 35Q.json"), b"{}").unwrap();
        root
    }
    #[test]
    fn an_installed_copy_keeps_everything_it_writes_in_the_data_folder() {
        let temp = tempfile::tempdir().unwrap();
        let root = installed(temp.path());
        let data = temp.path().join("Local").join("BatchMover");
        let before = snapshot(&root);
        let mut l = locate(root.clone(), data.clone()).unwrap();
        l.migrate_vault(false);
        assert!(!l.development);
        assert_eq!(l.checkpoint, data.join(CHECKPOINT));
        assert_eq!(l.settings, data.join("settings.json"));
        assert_eq!(l.vault, data.join("archive_passwords.json"));
        assert_eq!(l.presets, root.join("config"));
        assert_eq!(l.preset, root.join("config").join("NVENC 1080p30 35Q.json"));
        // No folders beside an installed app: the user chooses them.
        assert_eq!(l.input, PathBuf::new());
        assert_eq!(l.output, PathBuf::new());
        assert!(l.migrations.is_empty());
        // What the app creates at runtime beside the checkpoint: its lock, logs, the vault.
        crate::session::lock(&l.checkpoint).unwrap();
        crate::diagnostics::Log::open(&l.checkpoint.with_file_name("logs")).unwrap();
        crate::vault::add(&l.vault, "fixture").unwrap();
        assert_eq!(
            snapshot(&root),
            before,
            "something was written beside the app"
        );
        assert!(data.join("rust-session.lock").is_file());
        // Without the bundled preset the embedded copy goes to the data folder, not `config`.
        fs::remove_dir_all(root.join("config")).unwrap();
        let before = snapshot(&root);
        let l = locate(root.clone(), data.clone()).unwrap();
        assert_eq!(l.preset, data.join("default-video-preset.json"));
        assert!(l.preset.is_file());
        assert_eq!(snapshot(&root), before);
    }
    #[test]
    fn the_former_default_vault_beside_the_app_is_copied_once() {
        let temp = tempfile::tempdir().unwrap();
        let root = installed(temp.path());
        let data = temp.path().join("data");
        let legacy = root.join("config").join("archive_passwords.json");
        fs::write(&legacy, b"{\"passwords\": [\"fixture\"]}").unwrap();
        // The user chose a vault of their own: nothing is copied.
        let mut l = locate(root.clone(), data.clone()).unwrap();
        l.migrate_vault(true);
        assert!(l.migrations.is_empty() && !l.vault.exists());
        let mut l = locate(root.clone(), data.clone()).unwrap();
        l.migrate_vault(false);
        assert_eq!(l.vault, data.join("archive_passwords.json"));
        assert_eq!(
            l.migrations,
            [Migration {
                what: "vault",
                from: legacy.clone(),
                to: l.vault.clone(),
                error: None
            }]
        );
        assert_eq!(l.migrations[0].event(), "vault_migrated");
        assert!(l.migrations[0].notice().contains("copied from"));
        assert_eq!(fs::read(&l.vault).unwrap(), fs::read(&legacy).unwrap());
        // Once: the next start finds the copy.
        let mut l = locate(root.clone(), data.clone()).unwrap();
        l.migrate_vault(false);
        assert!(l.migrations.is_empty());
        // A failed copy (a file in place of the vault's folder) keeps the former vault in use
        // for this launch.
        let blocked = temp.path().join("blocked");
        fs::create_dir_all(&blocked).unwrap();
        let mut l = locate(root.clone(), blocked.clone()).unwrap();
        l.vault = blocked.join("not a folder").join("archive_passwords.json");
        fs::write(blocked.join("not a folder"), b"").unwrap();
        l.migrate_vault(false);
        assert_eq!(l.vault, legacy);
        assert_eq!(l.migrations[0].event(), "vault_migration_failed");
        assert!(l.migrations[0].notice().contains("tried again"));
    }
    #[test]
    fn a_development_checkout_keeps_its_folders_and_moves_its_checkpoint_once() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("checkout");
        fs::create_dir_all(root.join("sessions")).unwrap();
        fs::write(root.join("Cargo.toml"), b"[package]").unwrap();
        let data = temp.path().join("data");
        let l = locate(root.clone(), data.clone()).unwrap();
        assert!(l.development);
        assert_eq!(l.input, root.join("input"));
        assert_eq!(l.output, root.join("output"));
        assert_eq!(l.checkpoint, data.join(CHECKPOINT));
        assert!(l.migrations.is_empty());
        // A checkpoint an earlier build kept under `sessions`: copied, original kept.
        let legacy = root.join("sessions").join(CHECKPOINT);
        fs::write(&legacy, b"{\"queue\": 1}").unwrap();
        fs::remove_dir_all(&data).unwrap();
        let l = locate(root.clone(), data.clone()).unwrap();
        assert_eq!(l.checkpoint, data.join(CHECKPOINT));
        assert_eq!(l.migrations.len(), 1);
        assert_eq!(l.migrations[0].event(), "checkpoint_migrated");
        assert_eq!(fs::read(&l.checkpoint).unwrap(), b"{\"queue\": 1}");
        assert!(legacy.is_file());
        // The data folder's checkpoint wins from now on; no second copy.
        fs::write(&l.checkpoint, b"{\"queue\": 2}").unwrap();
        let l = locate(root.clone(), data.clone()).unwrap();
        assert!(l.migrations.is_empty());
        assert_eq!(fs::read(&l.checkpoint).unwrap(), b"{\"queue\": 2}");
        // A copy that fails keeps the old checkpoint for the launch: a file in place of the
        // data folder.
        let mut migrations = Vec::new();
        let blocked = temp.path().join("blocked data");
        fs::write(&blocked, b"").unwrap();
        assert_eq!(migrate_checkpoint(&root, &blocked, &mut migrations), legacy);
        assert_eq!(migrations[0].event(), "checkpoint_migration_failed");
    }
    #[test]
    fn default_folders_only_beside_a_checkout() {
        let root = Path::new(r"C:\Programs\Batch Mover");
        assert_eq!(
            default_folders(root, true),
            (root.join("input"), root.join("output"))
        );
        assert_eq!(
            default_folders(root, false),
            (PathBuf::new(), PathBuf::new())
        );
    }
}
