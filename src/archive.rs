//! Auto-extract: finds the archives directly in the source folder and extracts each with
//! 7-Zip into the batch workspace before the files are planned. 7-Zip handles every format
//! (zip, 7z, rar including RAR5, tar and compressed tars); UnRAR is not used.
//!
//! Each archive is tried without a password first (an explicit empty `-p`, so 7-Zip never
//! waits at a prompt), then with each password of the vault in order (`Attempts`), as legacy
//! `try_extract_archive` did. A password is a `Secret` written to 7-Zip's stdin: it never
//! reaches a command line, a log record, a checkpoint or an error message.
use crate::{
    model::ArchiveFailure,
    worker::{self, Captured, Conversion},
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::HashMap,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::AtomicBool,
    time::Duration,
};

/// Archive extensions, as legacy `ARCHIVE_EXTENSIONS` lists them. Matched case-insensitively.
pub const EXTENSIONS: &[&str] = &[
    ".zip", ".rar", ".7z", ".tar", ".tar.gz", ".tar.bz2", ".tar.xz",
];

/// Listing and the tool check are short runs: before an extraction on the engine thread, for
/// the inventory on a thread of their own (`contents::Running`).
const LIST_TIMEOUT: Duration = Duration::from_secs(120);
const CHECK_TIMEOUT: Duration = Duration::from_secs(60);
/// An extraction that writes no output for this long is stopped: a safety net in case 7-Zip
/// hangs, for example at a prompt. Progress lines arrive at least once per percent, so this
/// allows about 1 MB/s on a 100 GB archive.
pub const STALL_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// Free space kept on top of the unpacked size, for file system overhead.
const SPACE_MARGIN: u64 = 64 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Zip,
    SevenZip,
    Rar,
    Tar,
    TarGz,
    TarBz2,
    TarXz,
}
impl Format {
    /// The format of an archive file name (after a volume suffix such as `.001` is removed).
    pub fn of(name: &str) -> Option<Self> {
        let lower = name.to_lowercase();
        [
            (".tar.gz", Self::TarGz),
            (".tar.bz2", Self::TarBz2),
            (".tar.xz", Self::TarXz),
            (".tar", Self::Tar),
            (".zip", Self::Zip),
            (".7z", Self::SevenZip),
            (".rar", Self::Rar),
        ]
        .into_iter()
        .find(|(extension, _)| lower.ends_with(extension))
        .map(|(_, format)| format)
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Zip => "zip",
            Self::SevenZip => "7z",
            Self::Rar => "rar",
            Self::Tar => "tar",
            Self::TarGz => "tar.gz",
            Self::TarBz2 => "tar.bz2",
            Self::TarXz => "tar.xz",
        }
    }
    /// 7-Zip's type of the compression around a tar. 7-Zip extracts `a.tar.gz` to `a.tar`,
    /// so a compressed tar runs as two 7-Zip processes in a pipe.
    fn outer(self) -> Option<&'static str> {
        match self {
            Self::TarGz => Some("gzip"),
            Self::TarBz2 => Some("bzip2"),
            Self::TarXz => Some("xz"),
            _ => None,
        }
    }
    /// The names `7z i` must list under Formats to read this format.
    fn required(self) -> &'static [&'static str] {
        match self {
            Self::Zip => &["zip"],
            Self::SevenZip => &["7z"],
            Self::Rar => &["Rar", "Rar5"],
            Self::Tar => &["tar"],
            Self::TarGz => &["gzip", "tar"],
            Self::TarBz2 => &["bzip2", "tar"],
            Self::TarXz => &["xz", "tar"],
        }
    }
    /// Whether 7-Zip can list the entries without decompressing everything. For a
    /// compressed tar, a listing only shows the inner tar.
    pub fn lists_entries(self) -> bool {
        self.outer().is_none()
    }
    /// Whether a password can open it. gzip, bzip2 and xz have no encryption, and the tar
    /// pipe always gets an empty `-p`, so compressed tars are tried once, without one.
    pub fn takes_password(self) -> bool {
        self.outer().is_none()
    }
}

/// The folder name of an archive, as legacy `_dest_name_for` derives it: the compound tar
/// extensions are removed whole, anything else as `os.path.splitext` splits it.
pub fn folder_name(file: &str) -> String {
    let lower = file.to_lowercase();
    for compound in [".tar.gz", ".tar.bz2", ".tar.xz"] {
        if lower.ends_with(compound) {
            return file[..file.len() - compound.len()].to_owned();
        }
    }
    match file.rfind('.') {
        Some(dot) if file[..dot].chars().any(|c| c != '.') => file[..dot].to_owned(),
        _ => file.to_owned(),
    }
}

/// One archive in the source root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// The file 7-Zip opens: the first volume of a multi-volume set.
    pub path: PathBuf,
    /// The other volumes of a multi-volume set. They are part of this archive and are never
    /// copied or extracted on their own.
    pub volumes: Vec<PathBuf>,
    /// The first-level folder its files go to.
    pub name: String,
    pub format: Format,
    /// Set when the first volume of a set is missing: its expected file name. `path` is then
    /// the lowest volume present, and the archive fails without running 7-Zip.
    pub missing: Option<String>,
}

/// `base.partN.rar` (RAR 3+ volume naming): the base and the volume number text.
fn rar_part(name: &str) -> Option<(&str, &str)> {
    let stem = name.get(..name.len().checked_sub(4)?)?;
    if !name[stem.len()..].eq_ignore_ascii_case(".rar") {
        return None;
    }
    let dot = stem.rfind('.')?;
    let part = &stem[dot + 1..];
    let digits = part.get(..4).filter(|p| p.eq_ignore_ascii_case("part"))?;
    let number = &part[digits.len()..];
    (dot > 0 && !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
        .then_some((&stem[..dot], number))
}

/// `base.7z.001` / `base.zip.001` (7-Zip split volumes): the base with its extension and the
/// number text.
fn split_part(name: &str) -> Option<(&str, &str)> {
    let dot = name.rfind('.')?;
    let number = &name[dot + 1..];
    let base = &name[..dot];
    let lower = base.to_lowercase();
    (number.len() >= 3
        && number.bytes().all(|b| b.is_ascii_digit())
        && (lower.ends_with(".7z") || lower.ends_with(".zip"))
        && base.len() > 3)
        .then_some((base, number))
}

/// `base.r00` / `base.z01`: an old-style RAR volume or a zip split part, which belongs to
/// `base.rar` or `base.zip` when that file exists. Returns the base and that extension.
fn old_part(name: &str) -> Option<(&str, &'static str)> {
    let dot = name.rfind('.')?;
    let tail = &name[dot + 1..];
    let (letter, digits) = tail.split_at_checked(1)?;
    let extension = match letter {
        "r" | "R" => ".rar",
        "z" | "Z" => ".zip",
        _ => return None,
    };
    (dot > 0 && digits.len() >= 2 && digits.bytes().all(|b| b.is_ascii_digit()))
        .then_some((&name[..dot], extension))
}

/// The format of an archive job's file: by its name, or by the name before a split suffix
/// such as `.001`.
pub fn format_of(path: &Path) -> Option<Format> {
    let name = path.file_name()?.to_string_lossy();
    match split_part(&name) {
        Some((base, _)) => Format::of(base),
        None => Format::of(&name),
    }
}

/// When `path` is a later volume of a set (its first volume was missing at the scan): the
/// file name the first volume should have.
pub fn later_volume(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_string_lossy();
    if let Some((base, number)) = rar_part(&name) {
        let width = number.len();
        return (number.parse::<u64>().ok() != Some(1))
            .then(|| format!("{base}.part{:0width$}.rar", 1));
    }
    let (base, number) = split_part(&name)?;
    (number.parse::<u64>().ok() != Some(1)).then(|| format!("{base}.{:0>3}", 1))
}

/// One volume of a set: its number as written, its path and the set's base name as written.
type Volume = (String, PathBuf, String);

/// The archives directly in `input` (not in subfolders, as legacy `os.listdir` found them),
/// with multi-volume sets grouped, in natural order of their file names. Only regular
/// files count; links are ignored.
pub fn discover(input: &Path) -> Result<Vec<Found>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(input).context("Cannot list the source folder")? {
        let entry = entry.context("Cannot list the source folder")?;
        if entry.file_type()?.is_file() {
            files.push((
                entry.file_name().to_string_lossy().into_owned(),
                entry.path(),
            ));
        }
    }
    files.sort_by(|a, b| crate::planner::natural(&a.0, &b.0));
    let mut found: Vec<Found> = Vec::new();
    // Volume sets by (kind, lower-case base).
    let mut sets: HashMap<(&str, String), Vec<Volume>> = HashMap::new();
    let mut old = Vec::new();
    for (name, path) in &files {
        if let Some((base, number)) = rar_part(name) {
            let key = ("rar", base.to_lowercase());
            sets.entry(key)
                .or_default()
                .push((number.into(), path.clone(), base.into()));
        } else if let Some((base, number)) = split_part(name) {
            let key = ("split", base.to_lowercase());
            sets.entry(key)
                .or_default()
                .push((number.into(), path.clone(), base.into()));
        } else if let Some(format) = Format::of(name) {
            found.push(Found {
                path: path.clone(),
                volumes: Vec::new(),
                name: folder_name(name),
                format,
                missing: None,
            });
        } else if let Some((base, extension)) = old_part(name) {
            old.push((format!("{}{extension}", base.to_lowercase()), path.clone()));
        }
    }
    // `x.r00` and `x.z01` join `x.rar` / `x.zip`; without that file they are ordinary files.
    // Only single-file archives are in `found` yet, so a volume set never takes them.
    for (owner, path) in old {
        if let Some(archive) = found.iter_mut().find(|f| {
            f.path
                .file_name()
                .is_some_and(|n| n.to_string_lossy().to_lowercase() == owner)
        }) {
            archive.volumes.push(path);
        }
    }
    for ((kind, _), mut volumes) in sets {
        volumes.sort_by_key(|(number, _, _)| number.parse::<u64>().unwrap_or(u64::MAX));
        let (number, path, base) = volumes.remove(0);
        let (name, format, first) = if kind == "rar" {
            let width = number.len();
            (
                base.clone(),
                Format::Rar,
                format!("{base}.part{:0width$}.rar", 1),
            )
        } else {
            let format = Format::of(&base).context("Split archive without a format")?;
            (folder_name(&base), format, format!("{base}.{:0>3}", 1))
        };
        found.push(Found {
            missing: (number.parse::<u64>().ok() != Some(1)).then_some(first),
            path,
            volumes: volumes.into_iter().map(|(_, path, _)| path).collect(),
            name,
            format,
        });
    }
    for archive in &mut found {
        // A valid archive name may have a space before its extension. Windows
        // folder names cannot end in a space. Keep the original volume names.
        archive
            .name
            .truncate(archive.name.trim_end_matches(' ').len());
    }
    found.sort_by(|a, b| {
        crate::planner::natural(
            &a.path.file_name().unwrap_or_default().to_string_lossy(),
            &b.path.file_name().unwrap_or_default().to_string_lossy(),
        )
    });
    Ok(found)
}

/// An archive's folder would merge with an entry of the source root or with another
/// archive's folder. Legacy `copytree(dirs_exist_ok=True)` merged them silently; the scan is
/// refused instead, before anything is extracted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Collision {
    pub archive: PathBuf,
    pub name: String,
    /// The source entry, or the other archive, already using that name.
    pub with: PathBuf,
    pub with_archive: bool,
}
impl std::fmt::Display for Collision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let file = |p: &Path| {
            p.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        };
        if self.with_archive {
            write!(
                f,
                "Archives {} and {} would both be extracted into a folder named \"{}\". Rename one of the archives before extracting.",
                file(&self.with),
                file(&self.archive),
                self.name
            )
        } else {
            write!(
                f,
                "Archive {} would be extracted into a folder named \"{}\", but Input already contains \"{}\". Rename the archive or the existing item before extracting.",
                file(&self.archive),
                self.name,
                file(&self.with)
            )
        }
    }
}
impl std::error::Error for Collision {}

/// Check the folder names of `found` before anything is extracted: each must be a valid
/// Windows name and unique, case-insensitively, among the other archives and the entries
/// of the source root that are not part of an archive.
pub fn check_names(input: &Path, found: &[Found]) -> Result<()> {
    let members: Vec<&PathBuf> = found
        .iter()
        .flat_map(|f| std::iter::once(&f.path).chain(&f.volumes))
        .collect();
    let mut entries = Vec::new();
    for entry in fs::read_dir(input).context("Cannot list the source folder")? {
        let path = entry.context("Cannot list the source folder")?.path();
        if !members.contains(&&path) {
            entries.push(path);
        }
    }
    let mut seen: HashMap<String, &Found> = HashMap::new();
    for archive in found {
        let file = archive
            .path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        ensure!(
            !archive.name.is_empty(),
            "Archive {file} needs a name that can also be used for its extracted folder. Rename the archive before extracting."
        );
        crate::paths::check_name(&archive.name, &format!("The folder for archive {file}"))?;
        let key = archive.name.to_lowercase();
        if let Some(other) = seen.get(&key) {
            return Err(Collision {
                archive: archive.path.clone(),
                name: archive.name.clone(),
                with: other.path.clone(),
                with_archive: true,
            }
            .into());
        }
        if let Some(entry) = entries.iter().find(|e| {
            e.file_name()
                .is_some_and(|n| n.to_string_lossy().to_lowercase() == key)
        }) {
            return Err(Collision {
                archive: archive.path.clone(),
                name: archive.name.clone(),
                with: entry.clone(),
                with_archive: false,
            }
            .into());
        }
        seen.insert(key, archive);
    }
    Ok(())
}

/// A password for an encrypted archive, from the vault. Never printed, serialized or put on
/// a command line: `Debug` hides it, there is no `Display` or `Serialize`, and 7-Zip reads it
/// from stdin. Only the vault file holds it in plain text, as legacy stored it.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);
impl Secret {
    pub fn new(password: impl Into<String>) -> Self {
        Self(password.into())
    }
    /// The password itself, for the vault file only.
    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
    /// What 7-Zip reads at its password prompt.
    fn input(&self) -> Vec<u8> {
        format!("{}\n", self.0).into_bytes()
    }
    /// Whether 7-Zip's prompt can take it: not empty (the attempt without a password covers
    /// that) and on one line, since a line break ends the answer.
    pub fn usable(&self) -> bool {
        !self.0.is_empty() && !self.0.contains(['\r', '\n'])
    }
}
impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(***)")
    }
}

/// The passwords one archive is extracted with, in order: none, then each usable vault
/// password once, as legacy `try_extract_archive` tried them. A password that already worked
/// for this archive in this app session goes first, while it is still in the vault. Only
/// `PasswordRequired` moves on to the next one (`retries`).
pub struct Attempts {
    order: Vec<Option<Secret>>,
    made: usize,
}
impl Attempts {
    pub fn new(format: Format, vault: &[Secret], remembered: Option<&Secret>) -> Self {
        let mut order: Vec<Option<Secret>> = vec![None];
        if format.takes_password() {
            for password in vault.iter().filter(|p| p.usable()) {
                if !order.iter().flatten().any(|p| p == password) {
                    order.push(Some(password.clone()));
                }
            }
            if let Some(remembered) = remembered
                && let Some(at) = order.iter().position(|p| p.as_ref() == Some(remembered))
            {
                let first = order.remove(at);
                order.insert(0, first);
            }
        }
        Self { order, made: 0 }
    }
    /// The next password to try, `Some(None)` for none, or `None` once all were tried.
    pub fn next_password(&mut self) -> Option<Option<Secret>> {
        let next = self.order.get(self.made).cloned()?;
        self.made += 1;
        Some(next)
    }
    /// Attempts made so far.
    pub fn made(&self) -> usize {
        self.made
    }
    /// All attempts: one without a password plus the vault passwords.
    pub fn total(&self) -> usize {
        self.order.len()
    }
    /// The password of the latest attempt.
    pub fn current(&self) -> Option<&Secret> {
        self.made
            .checked_sub(1)
            .and_then(|i| self.order[i].as_ref())
    }
}

/// Whether a failed attempt lets the next password be tried. A damaged archive, a missing
/// 7-Zip or a stop fails the same way with any password, so it ends the attempts.
pub fn retries(class: ArchiveFailure) -> bool {
    class == ArchiveFailure::PasswordRequired
}

/// The message of an archive that every attempt failed with Password required.
pub fn passwords_failed(vault: usize, vault_error: Option<&str>) -> Failure {
    let message = match (vault_error, vault) {
        (Some(error), _) => format!(
            "Password required. The archive is encrypted, and the password vault could not be read: {error}"
        ),
        (None, 0) => "Password required. The archive is encrypted and the password vault is empty: add its password under Archives · Archive passwords, then use Retry failed.".to_owned(),
        (None, 1) => "Password required — the one vault password did not work. Add the right password under Archives · Archive passwords, then use Retry failed.".to_owned(),
        (None, n) => format!(
            "Password required — none of {n} vault passwords worked. Add the right password under Archives · Archive passwords, then use Retry failed."
        ),
    };
    Failure::new(ArchiveFailure::PasswordRequired, message)
}

/// One extraction of `archive` into the empty folder `target`.
#[derive(Debug)]
pub struct Extract<'a> {
    pub archive: &'a Path,
    pub target: &'a Path,
    pub format: Format,
    /// `None` passes an empty `-p`, so an encrypted archive fails at once instead of
    /// waiting at a prompt. A password is written to stdin and is never part of `args`.
    pub password: Option<&'a Secret>,
}
impl Extract<'_> {
    /// The arguments of the 7-Zip run, or of the unpacking side of a compressed tar, which
    /// reads the tar from stdin. `-aou` renames a second entry whose name differs only in
    /// case instead of overwriting the first, which Windows would otherwise do.
    pub fn args(&self) -> Vec<OsString> {
        let mut args: Vec<OsString> = Vec::new();
        args.push("x".into());
        if self.format.outer().is_some() {
            // Progress comes from the decompressing side, which knows the archive size.
            args.extend(["-si", "-ttar", "-bsp0"].map(OsString::from));
        } else {
            args.push("-bsp1".into());
        }
        args.extend(["-y", "-aou", "-bb0", "-bso1", "-bse2", "-sccUTF-8"].map(OsString::from));
        if self.password.is_none() || self.format.outer().is_some() {
            args.push("-p".into());
        }
        let mut output = OsString::from("-o");
        output.push(self.target);
        args.push(output);
        if self.format.outer().is_none() {
            args.push("--".into());
            args.push(self.archive.into());
        }
        args
    }
    /// The decompressing side of a compressed tar, writing the tar to stdout; `None` for the
    /// other formats.
    pub fn upstream_args(&self) -> Option<Vec<OsString>> {
        let outer = self.format.outer()?;
        let mut args: Vec<OsString> = ["x", "-so", &format!("-t{outer}")]
            .map(OsString::from)
            .into();
        args.extend(["-bsp2", "-bse2", "-sccUTF-8", "-p", "--"].map(OsString::from));
        args.push(self.archive.into());
        Some(args)
    }
}

/// The arguments of `7z l -slt`. Like extraction, an empty `-p` unless a password is
/// written to stdin.
pub fn list_args(archive: &Path, password: Option<&Secret>) -> Vec<OsString> {
    let mut args: Vec<OsString> = ["l", "-slt", "-sccUTF-8"].map(OsString::from).into();
    if password.is_none() {
        args.push("-p".into());
    }
    args.push("--".into());
    args.push(archive.into());
    args
}

/// Why an archive failed, with a message for the queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub class: ArchiveFailure,
    pub message: String,
}
impl Failure {
    pub fn new(class: ArchiveFailure, message: impl Into<String>) -> Self {
        Self {
            class,
            message: message.into(),
        }
    }
}

/// One entry of a `7z l -slt` listing: a file or a folder inside the archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// As 7-Zip prints it, relative to the archive's root (`sub\photo.jpg` on Windows).
    pub path: String,
    /// The unpacked size; 0 for a folder.
    pub size: u64,
    pub is_dir: bool,
    /// Its data is encrypted (`Encrypted = +`).
    pub encrypted: bool,
}

/// What `7z l -slt` says about the entries.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing {
    pub files: u64,
    /// Unpacked size of all files. For a compressed tar: the size of the inner tar.
    pub bytes: u64,
    /// Some entry is encrypted.
    pub encrypted: bool,
    /// Entries that are symbolic links, junctions or hard links.
    pub links: Vec<String>,
    /// Every entry with a path, folders included, in the order 7-Zip lists them.
    pub entries: Vec<Entry>,
}

/// Read a `7z l -slt` result. A failed listing is classified like a failed extraction; an
/// archive with encrypted headers fails here already.
pub fn read_listing(output: &Captured) -> std::result::Result<Listing, Failure> {
    if output.code != Some(0) {
        return Err(classify(
            output.code,
            &format!("{}\n{}", output.stdout, output.stderr),
        ));
    }
    let mut listing = Listing::default();
    // The entries follow a line of ten dashes, after the block about the archive itself.
    let text = format!("\n{}", output.stdout.replace('\r', ""));
    let Some((_, entries)) = text.split_once("\n----------\n") else {
        return Ok(listing);
    };
    for block in entries.split("\n\n") {
        let fields: HashMap<&str, &str> = block
            .lines()
            .filter_map(|line| line.split_once(" = ").or_else(|| line.split_once(" =")))
            .map(|(key, value)| (key.trim(), value.trim()))
            .collect();
        let Some(path) = fields.get("Path") else {
            continue;
        };
        let get = |key| fields.get(key).copied().unwrap_or("");
        let attributes = get("Attributes");
        // Windows attribute letters (`DL`: a directory that is a reparse point) and a Unix
        // mode (`lrwxrwxrwx`) both mark links; tar has its own fields.
        let windows = attributes.split(' ').next().unwrap_or("");
        let link = !get("Symbolic Link").is_empty()
            || !get("Hard Link").is_empty()
            || (windows.chars().all(|c| c.is_ascii_uppercase()) && windows.contains('L'))
            || attributes
                .split(' ')
                .any(|part| part.len() == 10 && part.starts_with('l'))
            || get("Mode").starts_with('l')
            || get("Characteristics").contains("Link:");
        if link {
            listing.links.push((*path).to_owned());
        }
        let encrypted = get("Encrypted") == "+";
        if encrypted {
            listing.encrypted = true;
        }
        let folder = get("Folder") == "+" || windows.contains('D');
        let size = if folder {
            0
        } else {
            get("Size").parse::<u64>().unwrap_or(0)
        };
        if !folder {
            listing.files += 1;
            listing.bytes += size;
        }
        listing.entries.push(Entry {
            path: (*path).to_owned(),
            size,
            is_dir: folder,
            encrypted,
        });
    }
    Ok(listing)
}

/// Lines of 7-Zip's output that describe an error, joined, at most about 300 characters.
fn summary(output: &str) -> String {
    let markers = [
        "ERROR",
        "Wrong password",
        "Cannot open",
        "Can't open",
        "Is not archive",
        "Unexpected end",
        "Missing volume",
        "Headers Error",
        "Data Error",
        "CRC Failed",
        "Unsupported",
        "There are data after",
        "not enough",
    ];
    let mut lines: Vec<&str> = Vec::new();
    for line in output.split(['\r', '\n']).map(str::trim) {
        let line = line.strip_prefix("ERROR: ").unwrap_or(line);
        if line.is_empty() || line == "ERROR:" || line == "ERRORS:" || lines.contains(&line) {
            continue;
        }
        if markers.iter().any(|m| line.contains(m)) {
            lines.push(line);
        }
    }
    let mut text = lines.join(" · ");
    if text.len() > 300 {
        let cut = (0..=300)
            .rev()
            .find(|i| text.is_char_boundary(*i))
            .unwrap_or(0);
        text.truncate(cut);
        text.push('…');
    }
    text
}

/// Classify a failed 7-Zip run from its exit code and output. 7-Zip's codes: 1 warning,
/// 2 fatal error, 7 command line error, 8 out of memory, 255 stopped. The text decides
/// between a missing password and a damaged archive, because both exit with 2.
pub fn classify(code: Option<i32>, output: &str) -> Failure {
    // 7-Zip prints its prompt before reading a password from stdin; it says nothing about
    // the outcome, so a damaged archive opened with a password stays Corrupt.
    let output: String = output
        .split_inclusive(['\r', '\n'])
        .filter(|line| !line.trim_start().starts_with("Enter password"))
        .collect();
    let output = output.as_str();
    let lower = output.to_lowercase();
    let detail = summary(output);
    let with = |text: &str| {
        if detail.is_empty() {
            text.to_owned()
        } else {
            format!("{text} 7-Zip: {detail}")
        }
    };
    if ["wrong password", "encrypted archive"]
        .iter()
        .any(|m| lower.contains(m))
    {
        return Failure::new(
            ArchiveFailure::PasswordRequired,
            "Password required. The archive is encrypted and the password is missing or wrong.",
        );
    }
    if code == Some(255) {
        return Failure::new(
            ArchiveFailure::Stopped,
            with("7-Zip was stopped before it finished."),
        );
    }
    if lower.contains("not enough space") || lower.contains("disk is full") {
        return Failure::new(
            ArchiveFailure::Other,
            with("The disk of the temporary workspace is full."),
        );
    }
    let corrupt = [
        "can't open as archive",
        "cannot open the file as",
        "is not archive",
        "unexpected end",
        "missing volume",
        "headers error",
        "data error",
        "crc failed",
        "unsupported",
        "unconfirmed start",
    ];
    if corrupt.iter().any(|m| lower.contains(m)) {
        return Failure::new(
            ArchiveFailure::Corrupt,
            with("The archive is damaged, incomplete or not a supported format."),
        );
    }
    let text = match code {
        Some(8) => "7-Zip ran out of memory.".to_owned(),
        Some(7) => "7-Zip rejected its command line.".to_owned(),
        Some(code) => format!("7-Zip exited with code {code}."),
        None => "7-Zip ended without an exit code.".to_owned(),
    };
    Failure::new(ArchiveFailure::Other, with(&text))
}

/// Whether `error` comes from a tool that could not be started because it does not exist.
pub fn tool_missing(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    })
}

/// The newest percent in 7-Zip's progress output (`-bsp1`/`-bsp2`), e.g. ` 42% 3 - a.jpg`.
pub fn progress(output: &str) -> Option<f32> {
    output.rsplit(['\r', '\n']).find_map(|line| {
        let line = line.trim_start();
        let digits = line.find(|c: char| !c.is_ascii_digit())?;
        (digits > 0 && line[digits..].starts_with('%'))
            .then(|| line[..digits].parse::<f32>().ok())
            .flatten()
            .map(|p| p.min(100.0))
    })
}

/// Stop early when the unpacked size does not fit on the workspace volume.
pub fn check_space(needed: u64, available: u64) -> std::result::Result<(), Failure> {
    if needed.saturating_add(SPACE_MARGIN) <= available {
        return Ok(());
    }
    Err(Failure::new(
        ArchiveFailure::Other,
        format!(
            "Not enough free space: the archive unpacks to {}, but the temporary workspace has {} free.",
            size(needed),
            size(available)
        ),
    ))
}

/// `1.5 GB`, `12 MB`, `512 bytes`.
pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1000 {
        return format!("{bytes} bytes");
    }
    let mut value = bytes as f64;
    let mut unit = "";
    for name in UNITS {
        value /= 1000.0;
        unit = name;
        if value < 1000.0 {
            break;
        }
    }
    format!("{value:.1} {unit}")
}

/// What a finished extraction left in its folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Extracted {
    pub files: u64,
    pub bytes: u64,
}

/// Remove a file or folder without following links. `remove_dir_all` removes a link
/// itself, never its target.
fn remove(path: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path).or_else(|_| fs::remove_dir(path)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Remove an archive's partial or rejected folder.
pub fn remove_folder(target: &Path) -> Result<()> {
    remove(target).with_context(|| format!("Cannot remove {}", target.display()))
}

/// A symbolic link, junction or other reparse point. Not followed.
fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

/// Check what 7-Zip wrote after it reported success. 7-Zip already keeps `..` and absolute
/// entry paths inside the target and skips links that point outside it; this makes sure:
/// nothing appeared beside `target` in its parent (only `known` job folders may be there;
/// strays are removed), there is no link or other reparse point below `target`, and there
/// is at least one file.
pub fn verify(target: &Path, known: &[PathBuf]) -> std::result::Result<Extracted, Failure> {
    let other = |error: &dyn std::fmt::Display| {
        Failure::new(
            ArchiveFailure::Other,
            format!("Cannot check the extracted files: {error}"),
        )
    };
    let parent = target.parent().ok_or_else(|| other(&"no parent folder"))?;
    let mut strays = Vec::new();
    for entry in fs::read_dir(parent).map_err(|e| other(&e))? {
        let path = entry.map_err(|e| other(&e))?.path();
        if path != target && !known.contains(&path) {
            strays.push(path);
        }
    }
    if !strays.is_empty() {
        let names: Vec<_> = strays
            .iter()
            .map(|p| {
                p.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        for stray in &strays {
            let _ = remove(stray);
        }
        return Err(Failure::new(
            ArchiveFailure::Corrupt,
            format!(
                "7-Zip wrote outside the archive's folder ({}). It was removed and the archive is not used.",
                names.join(", ")
            ),
        ));
    }
    let mut found = Extracted { files: 0, bytes: 0 };
    for entry in walkdir::WalkDir::new(target)
        .min_depth(1)
        .follow_links(false)
    {
        let entry = entry.map_err(|e| other(&e))?;
        let meta = fs::symlink_metadata(entry.path()).map_err(|e| other(&e))?;
        if is_link(&meta) {
            let relative = entry.path().strip_prefix(target).unwrap_or(entry.path());
            return Err(Failure::new(
                ArchiveFailure::Corrupt,
                format!(
                    "The archive contains a link ({}). Links are not extracted, for safety.",
                    relative.display()
                ),
            ));
        }
        if meta.is_file() {
            found.files += 1;
            found.bytes += meta.len();
        }
    }
    if found.files == 0 {
        return Err(Failure::new(
            ArchiveFailure::Other,
            "The archive contains no files.",
        ));
    }
    Ok(found)
}

/// The external side of extraction. One seam so engine tests never need 7-Zip and can make
/// each step succeed or fail deterministically.
pub trait Archiver: Send {
    /// Confirm that `tool` is a working 7-Zip that reads every format in `formats`.
    fn check(&mut self, tool: &Path, formats: &[Format]) -> Result<()>;
    /// `7z l -slt` of `archive`.
    fn list(&mut self, tool: &Path, archive: &Path, password: Option<&Secret>) -> Result<Captured>;
    /// Start the extraction with `extract.args()` (and `upstream_args()` in a pipe).
    fn extract(&mut self, tool: &Path, extract: &Extract) -> Result<Conversion>;
    /// A lister for the Input inventory's archive contents, which runs on a thread of the
    /// engine's (`contents::Running`) while this archiver stays with the engine.
    fn lister(&self) -> Box<dyn Lister>;
}

/// Lists an archive on a thread of its own, for the Input inventory's archive contents.
pub trait Lister: Send {
    /// `7z l -slt` of `archive`, as `Archiver::list` runs it. When `stop` is set, the
    /// process is killed and the run ends with an error.
    fn list(
        &mut self,
        tool: &Path,
        archive: &Path,
        password: Option<&Secret>,
        stop: &AtomicBool,
    ) -> Result<Captured>;
}

/// A stored zip holding `probe.txt` = `batch-mover`, extracted by the scan-time tool check.
const PROBE_ZIP: &[u8] = &[
    80, 75, 3, 4, 20, 0, 0, 0, 0, 0, 0, 0, 33, 92, 9, 31, 64, 89, 11, 0, 0, 0, 11, 0, 0, 0, 9, 0,
    0, 0, 112, 114, 111, 98, 101, 46, 116, 120, 116, 98, 97, 116, 99, 104, 45, 109, 111, 118, 101,
    114, 80, 75, 1, 2, 20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 33, 92, 9, 31, 64, 89, 11, 0, 0, 0, 11, 0,
    0, 0, 9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128, 1, 0, 0, 0, 0, 112, 114, 111, 98, 101, 46, 116,
    120, 116, 80, 75, 5, 6, 0, 0, 0, 0, 1, 0, 1, 0, 55, 0, 0, 0, 50, 0, 0, 0, 0, 0,
];

/// The format names in the `Formats:` section of `7z i`.
fn formats(info: &str) -> Vec<&str> {
    let Some((_, rest)) = info.split_once("Formats:") else {
        return Vec::new();
    };
    let section = rest.split("Codecs:").next().unwrap_or(rest);
    section.split_whitespace().collect()
}

/// The real `7z.exe`.
pub struct SevenZip;

impl Archiver for SevenZip {
    fn check(&mut self, tool: &Path, needed: &[Format]) -> Result<()> {
        let info = worker::capture(Command::new(tool).arg("i"), None, CHECK_TIMEOUT)?;
        ensure!(
            info.code == Some(0) && info.stdout.contains("7-Zip"),
            "{} does not identify itself as 7-Zip",
            tool.display()
        );
        let listed = formats(&info.stdout);
        for format in needed {
            for name in format.required() {
                ensure!(
                    listed.contains(name),
                    "{} cannot read {} archives: its format list has no {name}",
                    tool.display(),
                    format.name()
                );
            }
        }
        // A real extraction of a tiny archive, as the batch will run it.
        let folder = tempfile::tempdir().context("Cannot create a folder for the 7-Zip check")?;
        let probe = folder.path().join("probe.zip");
        fs::write(&probe, PROBE_ZIP)?;
        let target = folder.path().join("out");
        let extract = Extract {
            archive: &probe,
            target: &target,
            format: Format::Zip,
            password: None,
        };
        let run = worker::capture(Command::new(tool).args(extract.args()), None, CHECK_TIMEOUT)?;
        ensure!(
            run.code == Some(0)
                && fs::read(target.join("probe.txt")).ok().as_deref() == Some(b"batch-mover"),
            "{} could not extract a test archive (exit code {:?}): {}",
            tool.display(),
            run.code,
            summary(&format!("{}\n{}", run.stdout, run.stderr))
        );
        Ok(())
    }
    fn list(&mut self, tool: &Path, archive: &Path, password: Option<&Secret>) -> Result<Captured> {
        Lister::list(self, tool, archive, password, &AtomicBool::new(false))
    }
    fn lister(&self) -> Box<dyn Lister> {
        Box::new(SevenZip)
    }
    fn extract(&mut self, tool: &Path, extract: &Extract) -> Result<Conversion> {
        let launched = if let Some(upstream) = extract.upstream_args() {
            Conversion::pipe(
                Command::new(tool).args(upstream).stdin(Stdio::null()),
                Command::new(tool).args(extract.args()),
            )
        } else if let Some(password) = extract.password {
            Conversion::start_with_input(Command::new(tool).args(extract.args()), &password.input())
        } else {
            Conversion::start(Command::new(tool).args(extract.args()).stdin(Stdio::null()))
        };
        launched.with_context(|| format!("Cannot launch {}", tool.display()))
    }
}

impl Lister for SevenZip {
    fn list(
        &mut self,
        tool: &Path,
        archive: &Path,
        password: Option<&Secret>,
        stop: &AtomicBool,
    ) -> Result<Captured> {
        let input = password.map(Secret::input);
        worker::capture_until(
            Command::new(tool).args(list_args(archive, password)),
            input.as_deref(),
            LIST_TIMEOUT,
            stop,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn touch(root: &Path, names: &[&str]) {
        for name in names {
            fs::write(root.join(name), name.as_bytes()).unwrap();
        }
    }
    fn names(found: &[Found]) -> Vec<(String, String, Vec<String>, Option<String>)> {
        let file = |p: &PathBuf| p.file_name().unwrap().to_string_lossy().into_owned();
        found
            .iter()
            .map(|f| {
                (
                    file(&f.path),
                    f.name.clone(),
                    f.volumes.iter().map(file).collect(),
                    f.missing.clone(),
                )
            })
            .collect()
    }
    #[test]
    fn folder_names_follow_the_legacy_dest_name() {
        for (file, name) in [
            ("a.zip", "a"),
            ("photos.TAR.GZ", "photos"),
            ("b.tar.bz2", "b"),
            ("c.tar.xz", "c"),
            ("d.tar", "d"),
            ("e.v2.7z", "e.v2"),
            ("女巫.rar", "女巫"),
            (".zip", ".zip"),
            ("x.tgz", "x"),
        ] {
            assert_eq!(folder_name(file), name, "{file}");
        }
        assert_eq!(Format::of("A.ZIP"), Some(Format::Zip));
        assert_eq!(Format::of("a.tar.gz"), Some(Format::TarGz));
        assert_eq!(Format::of("a.tgz"), None); // Not in the legacy list.
        assert_eq!(Format::of("a.gz"), None);
    }
    #[test]
    fn discovery_is_root_only_and_groups_volumes() {
        let root = tempfile::tempdir().unwrap();
        touch(
            root.path(),
            &[
                "b.zip",
                "a.Part2.rar",
                "a.part1.rar",
                "a.part10.rar",
                "c.7z.002",
                "c.7z.001",
                "d.zip.001",
                "old.rar",
                "old.r00",
                "old.r01",
                "split.zip",
                "split.z01",
                "lonely.r00",
                "half.part2.rar",
                "half.part3.rar",
                "notes.txt",
                "e.TAR.GZ",
            ],
        );
        fs::create_dir(root.path().join("nested.zip")).unwrap(); // A folder, not an archive.
        fs::create_dir(root.path().join("sub")).unwrap();
        touch(&root.path().join("sub"), &["inner.zip"]);
        let found = discover(root.path()).unwrap();
        let s = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            names(&found),
            [
                (
                    "a.part1.rar".into(),
                    "a".into(),
                    s(&["a.Part2.rar", "a.part10.rar"]),
                    None
                ),
                ("b.zip".into(), "b".into(), vec![], None),
                ("c.7z.001".into(), "c".into(), s(&["c.7z.002"]), None),
                ("d.zip.001".into(), "d".into(), vec![], None),
                ("e.TAR.GZ".into(), "e".into(), vec![], None),
                (
                    "half.part2.rar".into(),
                    "half".into(),
                    s(&["half.part3.rar"]),
                    Some("half.part1.rar".into())
                ),
                (
                    "old.rar".into(),
                    "old".into(),
                    s(&["old.r00", "old.r01"]),
                    None
                ),
                ("split.zip".into(), "split".into(), s(&["split.z01"]), None),
            ]
        );
        assert_eq!(found[2].format, Format::SevenZip);
        assert_eq!(found[3].format, Format::Zip);
        assert_eq!(found[4].format, Format::TarGz);
        assert_eq!(format_of(&found[2].path), Some(Format::SevenZip));
        assert_eq!(format_of(&found[0].path), Some(Format::Rar));
        assert_eq!(later_volume(&found[0].path), None);
        assert_eq!(
            later_volume(&found[5].path).as_deref(),
            Some("half.part1.rar")
        );
        assert_eq!(
            later_volume(Path::new("x.7z.003")).as_deref(),
            Some("x.7z.001")
        );
    }
    #[test]
    fn zero_padded_volumes_name_the_missing_first_with_the_same_width() {
        let root = tempfile::tempdir().unwrap();
        touch(root.path(), &["set.part02.rar", "x.7z.002"]);
        let found = discover(root.path()).unwrap();
        assert_eq!(found[0].missing.as_deref(), Some("set.part01.rar"));
        assert_eq!(found[1].missing.as_deref(), Some("x.7z.001"));
    }
    #[test]
    fn normalized_archive_folder_names_are_checked_for_collisions() {
        let root = tempfile::tempdir().unwrap();
        touch(root.path(), &["Album .rar", "Album.zip"]);
        let found = discover(root.path()).unwrap();
        assert!(found.iter().all(|archive| archive.name == "Album"));
        let error = check_names(root.path(), &found).unwrap_err();
        assert!(error.downcast_ref::<Collision>().unwrap().with_archive);
    }

    #[test]
    fn folder_names_must_not_collide_with_root_entries_or_each_other() {
        let collide = |files: &[&str], folders: &[&str]| {
            let root = tempfile::tempdir().unwrap();
            touch(root.path(), files);
            for folder in folders {
                fs::create_dir(root.path().join(folder)).unwrap();
            }
            let found = discover(root.path()).unwrap();
            check_names(root.path(), &found)
                .err()
                .map(|e| (e.downcast_ref::<Collision>().cloned(), e.to_string()))
        };
        assert!(collide(&["a.zip", "b.7z", "a.txt", "notes"], &["c"]).is_none());
        let (collision, message) = collide(&["a.zip"], &["A"]).unwrap();
        let collision = collision.unwrap();
        assert!(!collision.with_archive);
        assert!(message.contains("already contains \"A\""), "{message}");
        let (collision, _) = collide(&["photos.zip", "PHOTOS"], &[]).unwrap();
        assert!(collision.unwrap().with.ends_with("PHOTOS"));
        let (collision, message) = collide(&["a.zip", "a.7z"], &[]).unwrap();
        assert!(collision.unwrap().with_archive);
        assert!(message.contains("both be extracted"), "{message}");
        let (collision, _) = collide(&["x.tar.gz", "x.part1.rar", "x.part2.rar"], &[]).unwrap();
        assert!(collision.is_some());
        // Volumes of the same set are one archive, not a collision.
        assert!(collide(&["v.part1.rar", "v.part2.rar"], &[]).is_none());
        // A folder name Windows cannot create.
        let (collision, message) = collide(&["CON.zip"], &[]).unwrap();
        assert!(collision.is_none());
        assert!(message.contains("reserved"), "{message}");
        let (_, message) = collide(&["trailing..zip"], &[]).unwrap();
        assert!(message.contains("invalid"), "{message}");
    }
    #[test]
    fn extraction_never_prompts_and_keeps_passwords_off_the_command_line() {
        let text = |args: Vec<OsString>| {
            args.into_iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        let archive = Path::new("C:/in/-女巫.zip");
        let target = Path::new("C:/temp/extracted/job");
        let plain = text(
            Extract {
                archive,
                target,
                format: Format::Zip,
                password: None,
            }
            .args(),
        );
        assert_eq!(
            plain,
            [
                "x",
                "-bsp1",
                "-y",
                "-aou",
                "-bb0",
                "-bso1",
                "-bse2",
                "-sccUTF-8",
                "-p",
                "-oC:/temp/extracted/job",
                "--",
                "C:/in/-女巫.zip"
            ]
        );
        let secret = Secret::new("hunter2");
        assert_eq!(format!("{secret:?}"), "Secret(***)");
        let with_password = Extract {
            archive,
            target,
            format: Format::Rar,
            password: Some(&secret),
        };
        assert!(!format!("{with_password:?}").contains("hunter2"));
        let args = text(with_password.args());
        assert!(!args.iter().any(|a| a.contains("hunter2")));
        assert!(!args.contains(&"-p".to_owned())); // 7-Zip asks, and stdin answers.
        assert_eq!(secret.input(), b"hunter2\n");
        assert!(
            !text(list_args(archive, Some(&secret)))
                .iter()
                .any(|a| a.contains("hunter2"))
        );
        assert!(text(list_args(archive, None)).contains(&"-p".to_owned()));
        // A compressed tar runs as a pipe; both sides get the empty password.
        let tar = Extract {
            archive,
            target,
            format: Format::TarXz,
            password: None,
        };
        let upstream = text(tar.upstream_args().unwrap());
        assert_eq!(&upstream[..3], ["x", "-so", "-txz"]);
        assert!(upstream.contains(&"-p".to_owned()) && upstream.contains(&"-bsp2".to_owned()));
        assert_eq!(upstream.last().unwrap(), "C:/in/-女巫.zip");
        let downstream = text(tar.args());
        assert_eq!(&downstream[..4], ["x", "-si", "-ttar", "-bsp0"]);
        assert!(downstream.contains(&"-p".to_owned()));
        assert!(!downstream.contains(&"C:/in/-女巫.zip".to_owned())); // Reads stdin.
        assert!(
            Extract {
                archive,
                target,
                format: Format::SevenZip,
                password: None
            }
            .upstream_args()
            .is_none()
        );
    }
    fn captured(code: i32, stdout: &str, stderr: &str) -> Captured {
        Captured {
            code: Some(code),
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }
    /// Verbatim `7z l -slt` output of 7-Zip 26.06, trimmed to the fields used.
    const LISTED_ZIP: &str = "\r\n7-Zip 26.06 (x64)\r\n\r\nListing archive: fx\\enc.zip\r\n\r\n--\r\nPath = fx\\enc.zip\r\nType = zip\r\nPhysical Size = 440\r\n\r\n----------\r\nPath = a.txt\r\nFolder = -\r\nSize = 6\r\nEncrypted = +\r\nAttributes = A\r\n\r\nPath = sub\r\nFolder = +\r\nSize = 0\r\nAttributes = D\r\nEncrypted = -\r\n\r\nPath = sub\\女巫.txt\r\nFolder = -\r\nSize = 6\r\nEncrypted = +\r\n\r\n";
    #[test]
    fn listing_counts_files_and_finds_encryption_and_links() {
        let listing = read_listing(&captured(0, LISTED_ZIP, "")).unwrap();
        assert_eq!(
            (listing.files, listing.bytes, listing.encrypted),
            (2, 12, true)
        );
        assert!(listing.links.is_empty());
        assert_eq!(listing.entries.len(), 3);
        // A tar symlink, a zip symlink (Unix mode), a RAR junction and a tar hard link.
        let links = "----------\nPath = good.txt\nFolder = -\nSize = 1\nMode = -rw-r--r--\nSymbolic Link = \nHard Link = \n\nPath = link_out\nFolder = -\nSize = 13\nMode = lrw-r--r--\nSymbolic Link = ../../outside\n\nPath = zl\nFolder = -\nSize = 10\nAttributes =  lrwxrwxrwx\n\nPath = junc\nFolder = +\nSize = 0\nAttributes = DL\nCharacteristics = Dir Time:M Link:WinJunction:D\nSymbolic Link = /??/C:/Windows/Temp\n\nPath = hard\nFolder = -\nSize = 0\nHard Link = good.txt\n\n";
        let listing = read_listing(&captured(0, links, "")).unwrap();
        assert_eq!(listing.links, ["link_out", "zl", "junc", "hard"]);
        assert!(!listing.encrypted);
        // Encrypted headers: the listing itself fails, as a missing password.
        let failed = read_listing(&captured(
            2,
            "Can't open as archive: 1",
            "ERROR: fx\\enchead.7z\r\nCannot open encrypted archive. Wrong password?\r\n",
        ))
        .unwrap_err();
        assert_eq!(failed.class, ArchiveFailure::PasswordRequired);
    }
    #[test]
    fn listing_entries_keep_folders_sizes_encryption_and_utf8_names() {
        let entry = |path: &str, size, is_dir, encrypted| Entry {
            path: path.into(),
            size,
            is_dir,
            encrypted,
        };
        let listing = read_listing(&captured(0, LISTED_ZIP, "")).unwrap();
        assert_eq!(
            listing.entries,
            [
                entry("a.txt", 6, false, true),
                entry("sub", 0, true, false),
                entry("sub\\女巫.txt", 6, false, true),
            ]
        );
        // A folder known only by its attributes (RAR), a size that is not a number, a
        // folder's size never counted, names with spaces and of other scripts, and a block
        // without a path (the archive's own block) left out.
        let text = "Path = x.rar\nType = Rar5\n\n----------\nPath = Album 1\nSize = 4096\nAttributes = D...\n\nPath = Album 1\\写真 01.JPG\nFolder = -\nSize = 3145728\nEncrypted = -\n\nPath = Album 1\\clip.mp4\nFolder = -\nSize = ?\n\nType = Rar5\n\n";
        let listing = read_listing(&captured(0, text, "")).unwrap();
        assert_eq!(
            listing.entries,
            [
                entry("Album 1", 0, true, false),
                entry("Album 1\\写真 01.JPG", 3_145_728, false, false),
                entry("Album 1\\clip.mp4", 0, false, false),
            ]
        );
        assert_eq!((listing.files, listing.bytes), (2, 3_145_728));
        // Nothing after the dashes: an empty archive.
        assert!(
            read_listing(&captured(0, "Path = e.7z\n", ""))
                .unwrap()
                .entries
                .is_empty()
        );
    }
    #[test]
    fn failures_are_classified_from_the_verified_7zip_messages() {
        // Verbatim stderr of 7-Zip 26.06 with an empty -p, exit code 2 unless noted.
        for (code, stderr, class) in [
            (
                2,
                "ERROR: Wrong password : a.txt",
                ArchiveFailure::PasswordRequired,
            ), // zip, rar
            (
                2,
                "ERROR: Data Error in encrypted file. Wrong password? : a.txt",
                ArchiveFailure::PasswordRequired,
            ), // 7z
            (
                2,
                "ERROR: x.7z\r\nCannot open encrypted archive. Wrong password?",
                ArchiveFailure::PasswordRequired,
            ), // 7z -mhe=on, rar -hp
            (
                2,
                "ERROR: random.7z\r\nOpen ERROR: Cannot open the file as [7z] archive\r\n\r\nERRORS:\r\nIs not archive",
                ArchiveFailure::Corrupt,
            ),
            (
                2,
                "\r\nERRORS:\r\nUnexpected end of archive\r\n",
                ArchiveFailure::Corrupt,
            ),
            (
                2,
                "ERRORS:\r\nMissing volume : vol.part3.rar\r\nERROR: Data Error : data.bin",
                ArchiveFailure::Corrupt,
            ),
            (
                2,
                "ERROR: Unexpected end of data : plain.tar",
                ArchiveFailure::Corrupt,
            ), // bad gzip
            (
                2,
                "ERROR: There is not enough space on the disk : a.bin",
                ArchiveFailure::Other,
            ),
            (255, "\r\nBreak signaled", ArchiveFailure::Stopped),
            (8, "", ArchiveFailure::Other),
            (2, "ERROR: Something new", ArchiveFailure::Other),
        ] {
            let failure = classify(Some(code), stderr);
            assert_eq!(failure.class, class, "{stderr}");
            assert!(!failure.message.is_empty());
        }
        let corrupt = classify(Some(2), "ERRORS:\r\nUnexpected end of archive\r\n");
        assert!(
            corrupt.message.contains("Unexpected end of archive"),
            "{}",
            corrupt.message
        );
        let long = format!("ERROR: Data Error : {}", "x".repeat(500));
        assert!(classify(Some(2), &long).message.chars().count() < 420);
        assert_eq!(classify(None, "").class, ArchiveFailure::Other);
    }
    #[test]
    fn progress_reads_the_newest_percent() {
        assert_eq!(
            progress("  0%\r    \r 50% - a.txt\r            \r"),
            Some(50.0)
        );
        assert_eq!(progress("\r100% 1 T sub\\a 7%.txt\r"), Some(100.0));
        assert_eq!(progress("  0M Scan\r         \r  3%\r"), Some(3.0));
        assert_eq!(progress("Everything is Ok\r\n"), None);
        assert_eq!(progress(""), None);
    }
    #[test]
    fn space_check_keeps_a_margin() {
        assert!(check_space(1 << 30, 2 << 30).is_ok());
        let failure = check_space(2_000_000_000, 2_000_000_000).unwrap_err();
        assert_eq!(failure.class, ArchiveFailure::Other);
        assert!(failure.message.contains("2.0 GB"), "{}", failure.message);
        assert_eq!(size(512), "512 bytes");
        assert_eq!(size(1_500_000), "1.5 MB");
    }
    #[test]
    fn verify_counts_files_and_rejects_strays_links_and_empty_archives() {
        let root = tempfile::tempdir().unwrap();
        let extracted = root.path().join("extracted");
        let target = extracted.join("job");
        let other = extracted.join("other job");
        fs::create_dir_all(target.join("sub")).unwrap();
        fs::create_dir_all(&other).unwrap();
        fs::write(target.join("sub/女巫.txt"), b"12345").unwrap();
        fs::write(target.join("a.txt"), b"1").unwrap();
        let known = [target.clone(), other.clone()];
        assert_eq!(
            verify(&target, &known).unwrap(),
            Extracted { files: 2, bytes: 6 }
        );
        // A file beside the job folder, as a path escape would leave it.
        fs::write(extracted.join("escape.txt"), b"x").unwrap();
        let failure = verify(&target, &known).unwrap_err();
        assert_eq!(failure.class, ArchiveFailure::Corrupt);
        assert!(
            failure.message.contains("escape.txt"),
            "{}",
            failure.message
        );
        assert!(!extracted.join("escape.txt").exists());
        assert!(other.is_dir()); // Other archives' folders stay.
        // A junction needs no privilege, unlike a symbolic link.
        #[cfg(windows)]
        {
            let outside = root.path().join("outside");
            fs::create_dir(&outside).unwrap();
            fs::write(outside.join("keep.txt"), b"keep").unwrap();
            let status = Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(target.join("sub").join("junction"))
                .arg(&outside)
                .stdout(Stdio::null())
                .status()
                .unwrap();
            assert!(status.success());
            let failure = verify(&target, &known).unwrap_err();
            assert_eq!(failure.class, ArchiveFailure::Corrupt);
            assert!(failure.message.contains("junction"), "{}", failure.message);
            remove_folder(&target).unwrap();
            assert!(!target.exists());
            assert_eq!(fs::read(outside.join("keep.txt")).unwrap(), b"keep");
        }
        fs::create_dir_all(target.join("only/folders")).unwrap();
        let failure = verify(&target, &known).unwrap_err();
        assert_eq!(failure.message, "The archive contains no files.");
    }
    #[test]
    fn tool_check_reads_the_format_list() {
        let info = "7-Zip 26.06\r\n\r\nFormats:\r\n 0 C...F..  7z       7z            7 z BC AF\r\n 0  ...F..  Rar      rar r00       R a r ! 1A 07 00\r\n 0  ...F..  Rar5     rar r00       R a r\r\n 0 CK....  gzip     gz gzip tgz (.tar) 1F 8B 08\r\n\r\nCodecs:\r\n 0 4ED  303011B BCJ2\r\n";
        let listed = formats(info);
        assert!(listed.contains(&"Rar5") && listed.contains(&"7z") && listed.contains(&"gzip"));
        assert!(!listed.contains(&"BCJ2")); // Codecs are not formats.
        assert!(!listed.contains(&"tar")); // Only `(.tar)`, which is not the tar format.
    }
    #[test]
    fn missing_tools_are_recognized_from_the_spawn_error() {
        let error = worker::capture(
            &mut Command::new("Z:/does/not/exist/7z.exe"),
            None,
            CHECK_TIMEOUT,
        )
        .unwrap_err();
        assert!(tool_missing(&error), "{error:#}");
        assert!(!tool_missing(&anyhow::anyhow!("other")));
    }
    fn order(attempts: &mut Attempts) -> Vec<Option<String>> {
        let mut order = Vec::new();
        while let Some(password) = attempts.next_password() {
            order.push(password.map(|p| p.expose().to_owned()));
        }
        order
    }
    #[test]
    fn attempts_follow_the_legacy_order_and_a_password_that_worked_goes_first() {
        let vault: Vec<Secret> = ["one", "two", "one", "", "two\nlines", "three"]
            .map(Secret::new)
            .into();
        let some = |s: &str| Some(s.to_owned());
        let mut attempts = Attempts::new(Format::Zip, &vault, None);
        assert_eq!((attempts.made(), attempts.total()), (0, 4));
        assert!(attempts.current().is_none());
        assert_eq!(attempts.next_password(), Some(None));
        assert!(attempts.current().is_none()); // The attempt without a password.
        assert_eq!(attempts.next_password(), Some(Some(Secret::new("one"))));
        assert_eq!(attempts.current().map(Secret::expose), Some("one"));
        // Legacy order: none, then the vault in order; duplicates, empty entries and entries
        // 7-Zip's prompt cannot take are left out.
        assert_eq!(
            order(&mut Attempts::new(Format::SevenZip, &vault, None)),
            [None, some("one"), some("two"), some("three")]
        );
        let worked = Secret::new("three");
        assert_eq!(
            order(&mut Attempts::new(Format::Rar, &vault, Some(&worked))),
            [some("three"), None, some("one"), some("two")]
        );
        // Removed from the vault since: not tried.
        let gone = Secret::new("gone");
        assert_eq!(
            order(&mut Attempts::new(Format::Zip, &vault, Some(&gone))).len(),
            4
        );
        // gzip, bzip2 and xz have no encryption.
        assert_eq!(
            order(&mut Attempts::new(Format::TarXz, &vault, None)),
            [None]
        );
        assert_eq!(Attempts::new(Format::Tar, &vault, None).total(), 4);
        // Only a missing or wrong password moves on to the next one.
        assert!(retries(ArchiveFailure::PasswordRequired));
        for class in [
            ArchiveFailure::Corrupt,
            ArchiveFailure::ToolMissing,
            ArchiveFailure::Stopped,
            ArchiveFailure::Other,
        ] {
            assert!(!retries(class), "{class:?}");
        }
        for (count, error, expected) in [
            (3, None, "none of 3 vault passwords worked"),
            (1, None, "the one vault password did not work"),
            (0, None, "password vault is empty"),
            (0, Some("broken vault"), "could not be read: broken vault"),
        ] {
            let failure = passwords_failed(count, error);
            assert_eq!(failure.class, ArchiveFailure::PasswordRequired);
            assert!(failure.message.contains(expected), "{}", failure.message);
            assert!(failure.message.contains("Retry failed") || error.is_some());
        }
    }
    #[test]
    fn secrets_never_print() {
        let secret = Secret::new("hunter2");
        let nested = (vec![secret.clone()], Some(&secret));
        assert_eq!(format!("{nested:?}"), "([Secret(***)], Some(Secret(***)))");
        assert!(!format!("{nested:#?}").contains("hunter2"));
        let extract = Extract {
            archive: Path::new("a.zip"),
            target: Path::new("out"),
            format: Format::Zip,
            password: Some(&secret),
        };
        assert!(!format!("{extract:?} {extract:#?}").contains("hunter2"));
        // A panic that formats it carries only the mask.
        let payload =
            std::panic::catch_unwind(|| panic!("{:?}", Secret::new("hunter2"))).unwrap_err();
        assert_eq!(payload.downcast_ref::<String>().unwrap(), "Secret(***)");
        assert!(Secret::new("x").usable() && !Secret::new("").usable());
        assert!(!Secret::new("a\rb").usable());
    }
    #[test]
    fn the_password_prompt_does_not_turn_a_damaged_archive_into_a_password_case() {
        let prompt = "Enter password (will not be echoed):";
        let damaged = classify(
            Some(2),
            &format!("{prompt}\r\nERRORS:\r\nUnexpected end of archive\r\n"),
        );
        assert_eq!(damaged.class, ArchiveFailure::Corrupt);
        let wrong = classify(
            Some(2),
            &format!("{prompt}\r\nERROR: Wrong password : a.txt\r\n"),
        );
        assert_eq!(wrong.class, ArchiveFailure::PasswordRequired);
        let stopped = classify(Some(255), &format!("{prompt}\r\nBreak signaled"));
        assert_eq!(stopped.class, ArchiveFailure::Stopped);
    }
}
