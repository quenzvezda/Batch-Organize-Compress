//! The archive password vault: the legacy `config/archive_passwords.json` format,
//! `{"passwords": ["…", …]}`, so the Python app and this one can share one file during the
//! migration. Saved atomically like legacy `save_passwords`, and created from
//! `archive_passwords.example.json` beside it (else an empty skeleton) when a password is
//! added and the file does not exist yet, like `ensure_password_vault`.
//!
//! Passwords are stored in plain text, as legacy stored them. Errors name the file and what
//! is wrong with it (not JSON, line and column, wrong shape, which entry), never its contents.
use crate::archive::Secret;
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

/// The vault's file name, as legacy names it.
pub const FILE: &str = "archive_passwords.json";

/// The default vault: `config/archive_passwords.json` beside the app.
pub fn default_path(root: &Path) -> PathBuf {
    root.join("config").join(FILE)
}

/// The template legacy copies when the vault is missing: `<name>.example<ext>` beside it,
/// as `os.path.splitext` splits the name.
pub fn example_path(path: &Path) -> PathBuf {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let example = match name.rfind('.') {
        Some(dot) if dot > 0 => format!("{}.example{}", &name[..dot], &name[dot..]),
        _ => format!("{name}.example"),
    };
    path.with_file_name(example)
}

/// The passwords in `path`, in order. A missing file is an empty vault; anything else that
/// cannot be read as `{"passwords": [text, …]}` is an error that does not quote the file.
pub fn load(path: &Path) -> Result<Vec<Secret>> {
    let shown = path.display();
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) if path.is_dir() => bail!("The password vault {shown} is a folder, not a file"),
        Err(error) => bail!("Cannot read the password vault {shown}: {error}"),
    };
    let text = std::str::from_utf8(&bytes)
        .ok()
        .with_context(|| format!("The password vault {shown} is not UTF-8 text"))?;
    // Notepad may add a byte order mark; Python's json module rejects it, this does not.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    // Only the position of a syntax error is reported: serde's messages can quote values.
    let value: serde_json::Value = serde_json::from_str(text).map_err(|error| {
        anyhow::anyhow!(
            "The password vault {shown} is not valid JSON (line {}, column {})",
            error.line(),
            error.column()
        )
    })?;
    let Some(entries) = value.get("passwords").and_then(|p| p.as_array()) else {
        bail!(
            "The password vault {shown} must be a JSON object with a \"passwords\" list, like {{\"passwords\": []}}"
        );
    };
    let mut passwords = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let Some(password) = entry.as_str() else {
            bail!(
                "Entry {} of \"passwords\" in the password vault {shown} is not text",
                index + 1
            );
        };
        passwords.push(Secret::new(password));
    }
    Ok(passwords)
}

/// Write `passwords` to `path` atomically: a temporary file in the same folder, flushed,
/// then renamed over the vault, as legacy `save_passwords` did. Other keys are not kept,
/// as in legacy.
pub fn save(path: &Path, passwords: &[Secret]) -> Result<()> {
    let folder = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let shown = path.display();
    fs::create_dir_all(folder)
        .with_context(|| format!("Cannot create the folder of the password vault {shown}"))?;
    let entries: Vec<&str> = passwords.iter().map(Secret::expose).collect();
    // Two-space indent and unescaped non-ASCII, like `json.dump(…, indent=2, ensure_ascii=False)`.
    let text = serde_json::to_string_pretty(&serde_json::json!({ "passwords": entries }))?;
    let write = || -> std::io::Result<()> {
        let mut temp = tempfile::Builder::new()
            .suffix(".tmp")
            .tempfile_in(folder)?;
        temp.write_all(text.as_bytes())?;
        temp.flush()?;
        temp.as_file().sync_all()?;
        temp.persist(path).map_err(|e| e.error)?;
        Ok(())
    };
    write().with_context(|| format!("Cannot save the password vault {shown}"))
}

/// Create the vault when it does not exist: a copy of the example file beside it, or the
/// empty skeleton. Returns whether it was created.
pub fn ensure(path: &Path) -> Result<bool> {
    if path.is_file() {
        return Ok(false);
    }
    ensure!(
        !path.exists(),
        "The password vault {} is not a file",
        path.display()
    );
    let example = example_path(path);
    // Validated first, so a broken template does not become the vault.
    let passwords = if example.is_file() {
        load(&example).context("The password vault template cannot be used")?
    } else {
        Vec::new()
    };
    save(path, &passwords)?;
    Ok(true)
}

/// The outcome of adding a password.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Added {
    /// Saved; the vault now holds this many passwords.
    Added(usize),
    /// Already in the vault, so nothing changed.
    Duplicate,
}

/// Add `password`, without leading and trailing spaces as legacy `_add_vault_password` did,
/// at the end of the vault. Creates the vault first when it does not exist.
pub fn add(path: &Path, password: &str) -> Result<Added> {
    let password = password.trim();
    ensure!(!password.is_empty(), "Enter a password");
    let password = Secret::new(password);
    ensure!(
        password.usable(),
        "A password cannot contain a line break: 7-Zip reads it as one line"
    );
    ensure(path)?;
    let mut passwords = load(path)?;
    if passwords.contains(&password) {
        return Ok(Added::Duplicate);
    }
    passwords.push(password);
    save(path, &passwords)?;
    Ok(Added::Added(passwords.len()))
}

/// Remove the password at `index` (0-based) of a vault that was shown with `shown`
/// passwords. Refused when the file changed since, so the wrong entry is never removed.
pub fn remove(path: &Path, index: usize, shown: usize) -> Result<usize> {
    let mut passwords = load(path)?;
    ensure!(
        passwords.len() == shown && index < passwords.len(),
        "The password vault changed on disk since it was shown, so nothing was removed. Check the list and try again."
    );
    passwords.remove(index);
    save(path, &passwords)?;
    Ok(passwords.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn texts(passwords: &[Secret]) -> Vec<&str> {
        passwords.iter().map(Secret::expose).collect()
    }
    #[test]
    fn the_legacy_format_round_trips_and_saves_like_json_dump() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("config").join(FILE);
        assert!(load(&path).unwrap().is_empty()); // Missing: an empty vault.
        // As legacy wrote it, with a key legacy ignores.
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            "{\n  \"passwords\": [\n    \"one\",\n    \"女巫 2\"\n  ],\n  \"note\": 1\n}",
        )
        .unwrap();
        let passwords = load(&path).unwrap();
        assert_eq!(texts(&passwords), ["one", "女巫 2"]);
        save(&path, &passwords).unwrap();
        // What Python's json.dump(indent=2, ensure_ascii=False) writes for the same list.
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "{\n  \"passwords\": [\n    \"one\",\n    \"女巫 2\"\n  ]\n}"
        );
        save(&path, &[]).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "{\n  \"passwords\": []\n}"
        );
        // A byte order mark from Notepad is accepted.
        fs::write(&path, "\u{feff}{\"passwords\": [\"x\"]}").unwrap();
        assert_eq!(texts(&load(&path).unwrap()), ["x"]);
    }
    #[test]
    fn save_is_atomic_and_leaves_no_temporary_file() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(FILE);
        save(&path, &[Secret::new("a")]).unwrap();
        // The old vault stays whole when the replacement cannot be written: a folder in its
        // place cannot be replaced by a file.
        let blocked = root.path().join("blocked.json");
        fs::create_dir(&blocked).unwrap();
        assert!(save(&blocked, &[Secret::new("b")]).is_err());
        assert!(blocked.is_dir());
        save(&path, &[Secret::new("a"), Secret::new("b")]).unwrap();
        assert_eq!(texts(&load(&path).unwrap()), ["a", "b"]);
        let left: Vec<_> = fs::read_dir(root.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left.len(), 2, "{left:?}"); // The vault and the blocking folder.
    }
    #[test]
    fn a_missing_vault_is_created_from_the_example_or_a_skeleton() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("config").join(FILE);
        assert_eq!(
            example_path(&path),
            root.path().join("config/archive_passwords.example.json")
        );
        assert_eq!(example_path(Path::new("vault")), Path::new("vault.example"));
        assert!(ensure(&path).unwrap());
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "{\n  \"passwords\": []\n}"
        );
        assert!(!ensure(&path).unwrap()); // Kept as it is.
        let other = root.path().join("other").join(FILE);
        fs::create_dir_all(other.parent().unwrap()).unwrap();
        fs::write(example_path(&other), "{\"passwords\": [\"from example\"]}").unwrap();
        assert!(ensure(&other).unwrap());
        assert_eq!(texts(&load(&other).unwrap()), ["from example"]);
        // A broken template is refused instead of becoming the vault.
        let third = root.path().join("third").join(FILE);
        fs::create_dir_all(third.parent().unwrap()).unwrap();
        fs::write(example_path(&third), "not json").unwrap();
        assert!(ensure(&third).is_err());
        assert!(!third.exists());
    }
    #[test]
    fn invalid_vaults_are_reported_without_their_contents() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(FILE);
        for (text, expected) in [
            (
                "{\"passwords\": [\"hunter2\", ",
                "not valid JSON (line 1, column",
            ),
            (
                "[\"hunter2\"]",
                "must be a JSON object with a \"passwords\" list",
            ),
            ("{\"passwords\": \"hunter2\"}", "\"passwords\" list"),
            ("{\"secrets\": [\"hunter2\"]}", "\"passwords\" list"),
            (
                "{\"passwords\": [\"ok\", 7, \"hunter2\"]}",
                "Entry 2 of \"passwords\"",
            ),
            ("{\"passwords\": [\"hunter2\" \"x\"]}", "not valid JSON"),
        ] {
            fs::write(&path, text).unwrap();
            let message = format!("{:#}", load(&path).unwrap_err());
            assert!(message.contains(expected), "{text}: {message}");
            assert!(!message.contains("hunter2"), "{text}: {message}");
            assert!(message.contains(&path.display().to_string()), "{message}");
        }
        fs::write(&path, [0xff, 0xfe, b'{']).unwrap();
        assert!(format!("{:#}", load(&path).unwrap_err()).contains("not UTF-8"));
        let folder = root.path().join("folder.json");
        fs::create_dir(&folder).unwrap();
        assert!(format!("{:#}", load(&folder).unwrap_err()).contains("is a folder"));
        assert!(ensure(&folder).is_err());
        // A vault below a file cannot be created.
        assert!(add(&path.join("vault.json"), "x").is_err());
    }
    #[test]
    fn add_trims_skips_duplicates_and_remove_checks_the_shown_list() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("new folder").join(FILE);
        assert_eq!(add(&path, "  first  ").unwrap(), Added::Added(1));
        assert_eq!(add(&path, "second").unwrap(), Added::Added(2));
        assert_eq!(add(&path, "first").unwrap(), Added::Duplicate);
        assert!(add(&path, "   ").is_err());
        assert!(add(&path, "two\nlines").is_err());
        assert_eq!(texts(&load(&path).unwrap()), ["first", "second"]);
        // Shown with two entries, then the file changed on disk: nothing is removed.
        save(&path, &[Secret::new("first")]).unwrap();
        assert!(remove(&path, 1, 2).is_err());
        assert_eq!(texts(&load(&path).unwrap()), ["first"]);
        add(&path, "second").unwrap();
        add(&path, "third").unwrap();
        assert_eq!(remove(&path, 1, 3).unwrap(), 2);
        assert_eq!(texts(&load(&path).unwrap()), ["first", "third"]);
        assert!(remove(&path, 5, 2).is_err());
    }
}
