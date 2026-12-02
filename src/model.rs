use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub input: PathBuf,
    pub output: PathBuf,
    // Sessions written while images were converted by Python with Pillow also hold a
    // `python` path, and those written while ffprobe and ffmpeg restored the recording date
    // hold `ffprobe` and `ffmpeg` paths. Unknown fields are ignored, so they load without
    // them; the date is now read and written in the app (`crate::metadata`).
    pub handbrake: PathBuf,
    /// Extracts the archives of an Auto-extract batch. Sessions written before archive
    /// support load with the tool found by discovery.
    #[serde(default = "crate::runtime::sevenzip")]
    pub sevenzip: PathBuf,
    /// The archive password vault (`vault`), read when an archive needs a password. Not a
    /// secret itself. Sessions written before the vault load with the default vault in the
    /// application data folder.
    #[serde(default = "crate::runtime::vault")]
    pub vault: PathBuf,
    pub preset: PathBuf,
    /// Convert media to JPEG/MP4. Off copies every input file unchanged, as legacy Convert
    /// Off did. Sessions written before copy-only support load with it on.
    #[serde(default = "converting")]
    pub convert: bool,
    pub quality: u8,
    pub resolution: [u32; 2],
    /// Extract the archives directly in the source folder before planning, each into a
    /// first-level folder named after it. Sessions written before archive support load with
    /// it off, so they keep their meaning; a fresh setup starts with it on, as legacy did.
    #[serde(default)]
    pub auto_extract: bool,
    #[serde(alias = "flatten")]
    pub reorganize: bool,
    pub rename: bool,
    /// Give each published output its source's modified time. Off unless the user opts in.
    #[serde(default)]
    pub keep_modified_time: bool,
    #[serde(default)]
    pub sound: SoundSettings,
    /// Absent from sessions written before shutdown support; those load with it off.
    #[serde(default)]
    pub shutdown: ShutdownSettings,
    /// How many image and copy jobs run at once. Sessions written before parallel
    /// conversion load with Auto.
    #[serde(default)]
    pub parallel: Parallel,
}

fn converting() -> bool {
    true
}

/// How many image and copy jobs may run at the same time (`crate::parallel`). Videos (with
/// their date restore) and archives always run alone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Parallel {
    /// A limit that follows the load of other programs and the free memory.
    #[default]
    Auto,
    /// Exactly this many (at least 1; 1 is the sequential behaviour of earlier versions).
    Fixed(u8),
}
impl Parallel {
    /// The highest fixed number the setting offers.
    pub const MAX_FIXED: u8 = 32;
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct SoundSettings {
    pub enabled: bool,
    pub repeats: u8,
}
impl Default for SoundSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            repeats: 1,
        }
    }
}
impl SoundSettings {
    pub fn silent() -> Self {
        Self {
            enabled: false,
            ..Self::default()
        }
    }
    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            (1..=10).contains(&self.repeats),
            "Sound repeat count must be between 1 and 10"
        );
        Ok(())
    }
}

/// Shut Windows down once the batch finishes. Off unless the user opts in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShutdownSettings {
    pub enabled: bool,
    pub delay_minutes: u32,
}
impl Default for ShutdownSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            delay_minutes: 1,
        }
    }
}
impl ShutdownSettings {
    /// At least a minute, so there is always time to cancel.
    pub const MIN_DELAY_MINUTES: u32 = 1;
    pub const MAX_DELAY_MINUTES: u32 = 24 * 60;
    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            (Self::MIN_DELAY_MINUTES..=Self::MAX_DELAY_MINUTES).contains(&self.delay_minutes),
            "Shutdown delay must be between {} and {} minutes",
            Self::MIN_DELAY_MINUTES,
            Self::MAX_DELAY_MINUTES
        );
        Ok(())
    }
    /// The delay moved into the allowed range, for sessions written with other limits.
    pub fn clamped(self) -> Self {
        Self {
            delay_minutes: self
                .delay_minutes
                .clamp(Self::MIN_DELAY_MINUTES, Self::MAX_DELAY_MINUTES),
            ..self
        }
    }
    pub fn delay_seconds(&self) -> u32 {
        self.clamped().delay_minutes * 60
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Image,
    Video,
    /// Any file, media or not, published unchanged because Convert is off.
    Copy,
    /// An archive in the source root, extracted into the batch workspace before planning. Its
    /// `staging` is the extraction folder and its `output` the first-level output folder its
    /// files go to. It is never published itself.
    Archive,
}

/// Why an archive could not be extracted. `PasswordRequired` moves on to the next vault
/// password; the other classes end the attempts until the cause is fixed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ArchiveFailure {
    /// Encrypted, and no password or only wrong ones were given.
    PasswordRequired,
    /// Damaged, truncated, not an archive, a missing volume, or content that is refused for
    /// safety (links).
    Corrupt,
    /// 7-Zip could not be started.
    ToolMissing,
    /// 7-Zip was ended by something other than this app before it finished.
    Stopped,
    /// Anything else: not enough space, no files in the archive, an unexpected exit code.
    Other,
}
impl ArchiveFailure {
    /// The short status shown on a failed archive in the queue.
    pub fn label(self) -> &'static str {
        match self {
            Self::PasswordRequired => "Password required",
            Self::Corrupt => "Corrupt or unsupported",
            Self::ToolMissing => "7-Zip missing",
            Self::Stopped => "Stopped",
            Self::Other => "Failed",
        }
    }
}

/// Windows and macOS system files that a copy-only batch leaves out, in lower case. They
/// only describe the folder they sit in (thumbnail caches, folder view settings), so a
/// copy renamed into an album would be junk that also takes a Rename number. Legacy
/// copied them; leaving them out is a deliberate divergence.
pub const SYSTEM_FILES: &[&str] = &["desktop.ini", "thumbs.db", "ehthumbs.db", ".ds_store"];

/// True for a file named like one of `SYSTEM_FILES`, in any case.
pub fn is_system_file(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| SYSTEM_FILES.contains(&name.to_string_lossy().to_lowercase().as_str()))
}

/// The media type of a file by its extension, as the converters accept it. `None` for
/// every other file. Never returns `Kind::Copy`.
pub fn media_kind(path: &Path) -> Option<Kind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "bmp" | "gif" | "webp" => Some(Kind::Image),
        // Only in builds with the experimental `heic` feature (docs/heic.md).
        #[cfg(feature = "heic")]
        "heic" | "heif" => Some(Kind::Image),
        // What HandBrakeCLI reads. `metadata::read` finds the recording date by content:
        // ISO BMFF (mp4 mov m4v 3gp), Matroska (mkv webm), AVI and ASF (wmv) carry one;
        // MPEG-TS (ts m2ts mts), MPEG-PS (mpg mpeg) and FLV keep none to restore.
        "mp4" | "mov" | "m4v" | "3gp" | "mkv" | "webm" | "avi" | "wmv" | "ts" | "m2ts" | "mts"
        | "mpg" | "mpeg" | "flv" => Some(Kind::Video),
        _ => None,
    }
}

/// `media_kind`, confirmed by content where the extension is shared with other files: a
/// `.ts` file is a video only when it starts like an MPEG transport stream
/// (`metadata::is_mpeg_ts`), because `.ts` is also TypeScript source. Every other extension
/// is taken as it is (`m2ts` and `mts` name nothing else). The Input scan and the planner
/// both call this, so the inventory counts what a batch plans.
pub fn detected_media_kind(path: &Path) -> Option<Kind> {
    let kind = media_kind(path)?;
    let ts = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("ts"));
    (!ts || crate::metadata::is_mpeg_ts(path)).then_some(kind)
}

/// Which step a job runs when it is dispatched next. Persisted so an interrupted or failed
/// date restore runs again on its own instead of repeating an encode that can take hours.
/// Checkpoints from the ffmpeg remux build use the same `Metadata` step and resume alike.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Step {
    /// Convert the source into the staging file.
    #[default]
    Convert,
    /// The staging file holds the finished encode; only `creation_time` is still missing.
    Metadata,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum JobState {
    Pending,
    Running,
    Staged,
    Completed,
    Failed(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Job {
    pub id: Uuid,
    pub input: PathBuf,
    pub output: PathBuf,
    pub staging: PathBuf,
    pub kind: Kind,
    pub state: JobState,
    pub source_size: u64,
    pub source_modified: u128,
    /// Absent from sessions written before metadata restoration; those load as `Convert`.
    #[serde(default)]
    pub step: Step,
    /// The source `creation_time` read before encoding, as ffprobe prints it (an older build
    /// stored ffprobe's own output here). `None` when the source has no tag or has not been
    /// read yet.
    #[serde(default)]
    pub creation_time: Option<String>,
    /// Where the source kept `creation_time`, for the log. Absent from older sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creation_tag: Option<crate::metadata::Tag>,
    /// For a file extracted from an archive: that archive's job. Its `input` lies in the
    /// archive's extraction folder. Absent for source files and from older sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive: Option<Uuid>,
    /// For a failed archive: the failure class. The message is in `JobState::Failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<ArchiveFailure>,
    /// For a multi-volume archive: the volumes after the first (`input`), which are part of
    /// it and neither copied nor extracted on their own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub volumes: Vec<PathBuf>,
    /// For an archive: how many extractions its last run tried, without a password and with
    /// each vault password. Only the count; which password worked is never stored.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub attempts: u32,
    /// The size of the published output, measured when it was published. Absent until then
    /// and from older sessions; the batch size summary counts only jobs that have it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_size: Option<u64>,
}
fn is_zero(value: &u32) -> bool {
    *value == 0
}
impl Job {
    /// The source's modified time recorded at planning.
    pub fn source_time(&self) -> anyhow::Result<SystemTime> {
        let nanos = u64::try_from(self.source_modified)
            .map_err(|_| anyhow::anyhow!("The source modified time is out of range"))?;
        Ok(SystemTime::UNIX_EPOCH + Duration::from_nanos(nanos))
    }
}

/// Live HandBrake encode progress for the running video, or the copied share of a copy job
/// (one task, no fps). Transient: never checkpointed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VideoProgress {
    /// 1-based encode pass (multi-pass presets run several tasks).
    pub task: u8,
    pub tasks: u8,
    /// Percent of the current task, 0..=100.
    pub percent: f32,
    pub fps: Option<f32>,
    pub avg_fps: Option<f32>,
    /// HandBrake's estimate for the current task.
    pub eta_seconds: Option<u64>,
}
impl VideoProgress {
    /// Fraction of the whole job, counting earlier passes as complete.
    pub fn fraction(&self) -> f32 {
        let tasks = f32::from(self.tasks.max(1));
        let done = f32::from(self.task.clamp(1, self.tasks.max(1)) - 1);
        ((done + self.percent.clamp(0.0, 100.0) / 100.0) / tasks).clamp(0.0, 1.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BatchState {
    Ready,
    Running,
    Finalizing,
    Pausing,
    Paused,
    Finished,
    Stopped,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub version: u32,
    pub id: Uuid,
    pub config: Config,
    pub state: BatchState,
    pub jobs: Vec<Job>,
    #[serde(default)]
    pub completion_notified: bool,
    /// Empty input folders that a copy-only batch still has to create in the output, as
    /// legacy `copytree` did. Finalization creates them after the files and removes each
    /// entry once it exists. Absent from older sessions; always empty when converting.
    #[serde(default)]
    pub folders: Vec<PathBuf>,
    /// Files a scan left out, relative to the input: the system files (`SYSTEM_FILES`) of a
    /// copy-only batch, or the files that are not media (system files aside) of a
    /// converting one. They stay where they are. Absent from older sessions.
    #[serde(default)]
    pub skipped: Vec<PathBuf>,
    /// True from an Auto-extract scan until every archive job is extracted or failed and
    /// the files are planned; `jobs` then holds archive jobs only. The extraction runs as
    /// `BatchState::Running` (Pause and Force stop work as for conversions) and ends in
    /// Ready. Absent from older sessions, which never extract.
    #[serde(default)]
    pub extracting: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_setup: Option<ArchiveSetup>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchiveSetup {
    pub archived_originals: PathBuf,
    pub start_after_extract: bool,
}

/// Source and output bytes of the files a batch published (`Session::sizes`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Sizes {
    pub files: usize,
    pub input: u64,
    pub output: u64,
}
impl Sizes {
    /// The output's change against the input in percent: negative when it is smaller.
    pub fn change_percent(&self) -> Option<f64> {
        (self.input > 0).then(|| (self.output as f64 / self.input as f64 - 1.0) * 100.0)
    }
}

impl Session {
    /// The sizes of the completed file jobs whose output size was measured (archives aside).
    /// `None` before any was.
    pub fn sizes(&self) -> Option<Sizes> {
        let mut sizes = Sizes::default();
        for job in &self.jobs {
            if let (Kind::Image | Kind::Video | Kind::Copy, JobState::Completed, Some(output)) =
                (job.kind, &job.state, job.output_size)
            {
                sizes.files += 1;
                sizes.input += job.source_size;
                sizes.output += output;
            }
        }
        (sizes.files > 0).then_some(sizes)
    }
    pub fn completed(&self) -> usize {
        self.jobs
            .iter()
            .filter(|j| j.state == JobState::Completed)
            .count()
    }
    pub fn failed(&self) -> usize {
        self.jobs
            .iter()
            .filter(|j| matches!(j.state, JobState::Failed(_)))
            .count()
    }
    /// The archive jobs of an Auto-extract batch.
    pub fn archives(&self) -> impl Iterator<Item = &Job> {
        self.jobs.iter().filter(|j| j.kind == Kind::Archive)
    }
    /// The files of `skipped` that lie in Input, relative to it: those of an archive
    /// extracted into the batch's workspace (below its folder name, `planner::plan_files`)
    /// are left out. These are the ones the queue can move to Archived originals.
    pub fn skipped_in_input(&self) -> Vec<PathBuf> {
        let extracted: Vec<&Path> = self
            .archives()
            .filter(|j| j.state == JobState::Completed)
            .filter_map(|j| j.output.strip_prefix(&self.config.output).ok())
            .collect();
        self.skipped
            .iter()
            .filter(|path| !extracted.iter().any(|folder| path.starts_with(folder)))
            .cloned()
            .collect()
    }
    /// True while no file has been converted, copied or attempted, so the files can be
    /// planned again from scratch. Retry failed then re-extracts the failed archives and plans
    /// the whole queue anew; later, an archive extracted again only appends its own files.
    pub fn replannable(&self) -> bool {
        self.jobs
            .iter()
            .filter(|j| j.kind != Kind::Archive)
            .all(|j| j.state == JobState::Pending && j.step == Step::Convert)
    }
    /// Failed jobs that Retry failed would queue again: every failed file and archive. An
    /// archive can be extracted again at any time, also after Start (`planner::plan_archive`).
    pub fn retryable(&self) -> usize {
        self.failed()
    }
    /// Failed archives that need a password, for the hint after one is added to the vault.
    pub fn need_password(&self) -> usize {
        self.archives()
            .filter(|j| {
                matches!(j.state, JobState::Failed(_))
                    && j.failure == Some(ArchiveFailure::PasswordRequired)
            })
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn configs_without_shutdown_load_with_it_off() {
        let config: Config = serde_json::from_value(serde_json::json!({
            "input":"C:/in","output":"C:/out","python":"python","handbrake":"HandBrakeCLI",
            "preset":"","quality":85,"resolution":[2000,2000],"flatten":false,"rename":false}))
        .unwrap();
        assert_eq!(config.shutdown, ShutdownSettings::default());
        assert!(!config.shutdown.enabled);
        assert!(!config.keep_modified_time);
        assert!(config.convert); // Older sessions always converted.
        assert_eq!(config.parallel, Parallel::Auto);
        let fixed: Config = serde_json::from_value(serde_json::json!({
            "input":"C:/in","output":"C:/out","handbrake":"","preset":"","quality":85,
            "resolution":[2000,2000],"reorganize":false,"rename":false,"parallel":{"Fixed":4}}))
        .unwrap();
        assert_eq!(fixed.parallel, Parallel::Fixed(4));
    }
    #[test]
    fn sessions_from_the_pillow_worker_load_and_are_saved_without_python() {
        // Written while images were converted by Python: the `python` path is ignored.
        let session: Session = serde_json::from_value(serde_json::json!({
            "version":2,"id":uuid::Uuid::nil(),"state":"Paused",
            "jobs":[{"id":uuid::Uuid::nil(),"input":"C:/in/a.png","output":"C:/out/a.jpg",
                "staging":"C:/temp/a.jpg","kind":"Image","state":"Pending",
                "source_size":1,"source_modified":2}],
            "config":{"input":"C:/in","output":"C:/out","handbrake":"HandBrakeCLI",
                "python":"C:/Python312/python.exe","ffprobe":"ffprobe","ffmpeg":"ffmpeg",
                "preset":"","quality":85,"resolution":[2000,2000],"reorganize":false,
                "rename":false}}))
        .unwrap();
        assert_eq!(session.jobs[0].kind, Kind::Image);
        let saved = serde_json::to_value(&session).unwrap();
        assert!(saved["config"].get("python").is_none());
        // Nor are ffprobe and ffmpeg: the recording date no longer needs them.
        assert!(saved["config"].get("ffprobe").is_none());
        assert!(saved["config"].get("ffmpeg").is_none());
        assert_eq!(saved["config"]["handbrake"], "HandBrakeCLI");
    }
    #[test]
    fn a_job_waiting_for_the_ffmpeg_remux_loads_with_its_step_and_date() {
        // Written by the build that restored the date with ffmpeg, during or after a remux.
        let job: Job = serde_json::from_value(serde_json::json!({
            "id":uuid::Uuid::nil(),"input":"C:/in/a.mp4","output":"C:/out/a.mp4",
            "staging":"C:/temp/a.mp4","kind":"Video","state":"Running",
            "source_size":1,"source_modified":2,"step":"Metadata",
            "creation_time":"2021-06-15T08:30:00.000000Z"}))
        .unwrap();
        assert_eq!(job.step, Step::Metadata);
        assert_eq!(
            job.creation_time.as_deref(),
            Some("2021-06-15T08:30:00.000000Z")
        );
        assert_eq!(job.creation_tag, None);
        let saved = serde_json::to_value(&job).unwrap();
        assert!(saved.get("creation_tag").is_none());
        let tagged = Job {
            creation_tag: Some(crate::metadata::Tag::VideoStream),
            ..job
        };
        let saved = serde_json::to_value(&tagged).unwrap();
        assert_eq!(saved["creation_tag"], "video_stream");
        let back: Job = serde_json::from_value(saved).unwrap();
        assert_eq!(back.creation_tag, Some(crate::metadata::Tag::VideoStream));
    }
    #[test]
    fn sessions_without_folders_load_and_copy_jobs_round_trip() {
        let session: Session = serde_json::from_value(serde_json::json!({
            "version":2,"id":uuid::Uuid::nil(),"state":"Paused","jobs":[],
            "config":{"input":"C:/in","output":"C:/out","python":"","handbrake":"",
                "preset":"","quality":85,"resolution":[2000,2000],"reorganize":true,"rename":true}}))
        .unwrap();
        assert!(session.folders.is_empty());
        let job: Job = serde_json::from_value(serde_json::json!({
            "id":uuid::Uuid::nil(),"input":"C:/in/notes.txt","output":"C:/out/notes.txt",
            "staging":"C:/temp/x.copy","kind":"Copy","state":"Staged",
            "source_size":0,"source_modified":2}))
        .unwrap();
        assert_eq!(job.kind, Kind::Copy);
        assert_eq!(serde_json::to_value(job.kind).unwrap(), "Copy");
    }
    #[test]
    fn media_kind_follows_the_converter_extensions() {
        assert_eq!(media_kind(Path::new("a/B.PNG")), Some(Kind::Image));
        for video in [
            "clip.mkv", "a.M4V", "b.webm", "c.wmv", "d.MTS", "e.m2ts", "f.mpg",
        ] {
            assert_eq!(media_kind(Path::new(video)), Some(Kind::Video), "{video}");
        }
        for other in ["notes.txt", "Thumbs.db", "README", ".png"] {
            assert_eq!(media_kind(Path::new(other)), None, "{other}");
        }
        let heic = cfg!(feature = "heic").then_some(Kind::Image);
        for photo in ["IMG_0001.HEIC", "b.heif"] {
            assert_eq!(media_kind(Path::new(photo)), heic, "{photo}");
        }
    }
    #[test]
    fn a_ts_file_is_a_video_only_with_transport_stream_content() {
        let dir = tempfile::tempdir().unwrap();
        let mut stream = vec![0u8; 188 * 3];
        for packet in stream.chunks_mut(188) {
            packet[0] = 0x47;
        }
        for (name, bytes) in [
            ("clip.ts", stream.as_slice()),
            ("CLIP2.TS", stream.as_slice()),
            ("app.ts", b"export const answer = 42;\n".as_slice()),
            // Only `.ts` is read: an `.mts` (AVCHD) is a video by its extension alone.
            ("camera.mts", b"not checked".as_slice()),
        ] {
            std::fs::write(dir.path().join(name), bytes).unwrap();
        }
        let kind = |name: &str| detected_media_kind(&dir.path().join(name));
        assert_eq!(kind("clip.ts"), Some(Kind::Video));
        assert_eq!(kind("CLIP2.TS"), Some(Kind::Video));
        assert_eq!(kind("app.ts"), None);
        assert_eq!(kind("camera.mts"), Some(Kind::Video));
        assert_eq!(kind("missing.ts"), None);
        assert_eq!(kind("photo.jpg"), Some(Kind::Image), "not read at all");
    }

    #[test]
    fn system_files_match_in_any_case() {
        for name in [
            "desktop.ini",
            "a/DESKTOP.INI",
            "Thumbs.db",
            "EHTHUMBS.DB",
            "b/.DS_Store",
        ] {
            assert!(is_system_file(Path::new(name)), "{name}");
        }
        for name in ["desktop.ini.bak", "my thumbs.db", "DS_Store", "photo.png"] {
            assert!(!is_system_file(Path::new(name)), "{name}");
        }
    }
    #[test]
    fn skipped_files_of_an_extracted_archive_are_not_in_input() {
        let mut session: Session = serde_json::from_value(serde_json::json!({
            "version":2,"id":uuid::Uuid::nil(),"state":"Ready",
            "jobs":[{"id":uuid::Uuid::nil(),"input":"C:/in/set.zip","output":"C:/out/set",
                "staging":"C:/temp/set","kind":"Archive","state":"Completed",
                "source_size":1,"source_modified":2}],
            "skipped":["A/notes.txt","set/readme.txt","settings.txt"],
            "config":{"input":"C:/in","output":"C:/out","handbrake":"",
                "preset":"","quality":85,"resolution":[2000,2000],"reorganize":false,"rename":false}}))
        .unwrap();
        let in_input = |s: &Session| -> Vec<String> {
            s.skipped_in_input()
                .iter()
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .collect()
        };
        // `settings.txt` only starts with the folder's name.
        assert_eq!(in_input(&session), ["A/notes.txt", "settings.txt"]);
        // Not extracted (yet): nothing of it is planned, so nothing is left out.
        session.jobs[0].state = JobState::Pending;
        assert_eq!(in_input(&session).len(), 3);
    }
    #[test]
    fn sessions_without_archive_fields_load_without_extraction() {
        let session: Session = serde_json::from_value(serde_json::json!({
            "version":2,"id":uuid::Uuid::nil(),"state":"Paused",
            "jobs":[{"id":uuid::Uuid::nil(),"input":"C:/in/a.png","output":"C:/out/a.jpg",
                "staging":"C:/temp/a.jpg","kind":"Image","state":"Pending",
                "source_size":1,"source_modified":2}],
            "config":{"input":"C:/in","output":"C:/out","python":"","handbrake":"",
                "preset":"","quality":85,"resolution":[2000,2000],"reorganize":true,"rename":true}}))
        .unwrap();
        assert!(!session.extracting);
        assert!(!session.config.auto_extract); // Keeps its meaning: no extraction.
        assert!(session.config.sevenzip.to_string_lossy().contains("7z"));
        // The default vault in the application data folder.
        assert_eq!(session.config.vault, crate::runtime::vault());
        assert!(
            session
                .config
                .vault
                .ends_with("BatchMover/archive_passwords.json")
        );
        let job = &session.jobs[0];
        assert_eq!((job.archive, job.failure, job.attempts), (None, None, 0));
        assert!(job.volumes.is_empty());
        // Files written for jobs without archives leave the new fields out.
        let written = serde_json::to_value(job).unwrap();
        for field in ["archive", "failure", "volumes", "attempts"] {
            assert!(written.get(field).is_none(), "{field}");
        }
        assert_eq!(serde_json::to_value(Kind::Archive).unwrap(), "Archive");
        assert_eq!(
            serde_json::to_value(ArchiveFailure::PasswordRequired).unwrap(),
            "PasswordRequired"
        );
        assert!(session.replannable());
        assert_eq!(session.retryable(), 0);
    }
    #[test]
    fn jobs_without_a_step_load_as_convert() {
        let job: Job = serde_json::from_value(serde_json::json!({
            "id":uuid::Uuid::nil(),"input":"C:/in/a.mp4","output":"C:/out/a.mp4",
            "staging":"C:/temp/a.mp4","kind":"Video","state":"Pending",
            "source_size":1,"source_modified":2}))
        .unwrap();
        assert_eq!((job.step, job.creation_time), (Step::Convert, None));
    }
    #[test]
    fn shutdown_delay_is_one_minute_to_one_day() {
        let at = |delay_minutes| ShutdownSettings {
            enabled: true,
            delay_minutes,
        };
        assert!(at(0).validate().is_err());
        assert!(at(1).validate().is_ok());
        assert_eq!(at(1).delay_seconds(), 60);
        assert!(at(1440).validate().is_ok());
        assert_eq!(at(1440).delay_seconds(), 86_400);
        assert!(at(1441).validate().is_err());
        assert_eq!(at(0).clamped(), at(1));
        assert_eq!(at(100_000).clamped(), at(1440));
        assert_eq!(at(30).clamped(), at(30));
    }
}
