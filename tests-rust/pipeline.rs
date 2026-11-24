use batch_mover::{
    engine::{Command, Engine, Event},
    model::*,
    planner,
    power::{Abort, Power},
    session,
};
use std::{
    collections::BTreeMap,
    fs,
    process::Command as Process,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

/// Records shutdown requests; integration tests never run the real `shutdown.exe`.
#[derive(Clone, Default)]
struct RecordedPower(Arc<Mutex<Vec<String>>>);
impl Power for RecordedPower {
    fn schedule(&mut self, seconds: u32) -> anyhow::Result<()> {
        self.0.lock().unwrap().push(format!("schedule {seconds}"));
        Ok(())
    }
    fn abort(&mut self) -> anyhow::Result<Abort> {
        self.0.lock().unwrap().push("abort".into());
        Ok(Abort::Cancelled)
    }
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }
    fn boot_time(&self) -> anyhow::Result<SystemTime> {
        Ok(SystemTime::UNIX_EPOCH)
    }
}

#[test]
fn real_pillow_pipeline_publishes_and_restores_completed_job() {
    let root = tempfile::tempdir().unwrap();
    let input = root.path().join("input with spaces");
    fs::create_dir(&input).unwrap();
    assert!(Process::new("python").args(["-c", "from PIL import Image; import sys; Image.new('RGB',(80,40),'red').save(sys.argv[1])"])
        .arg(input.join("sample.png")).status().expect("Python with Pillow is required for the conversion integration test").success());
    let config = Config {
        input,
        output: root.path().join("output with spaces"),
        python: "python".into(),
        handbrake: "HandBrakeCLI".into(),
        ffprobe: "ffprobe".into(),
        ffmpeg: "ffmpeg".into(),
        preset: "".into(),
        convert: true,
        quality: 85,
        resolution: [20, 20],
        reorganize: false,
        rename: false,
        keep_modified_time: false,
        sound: SoundSettings::silent(),
        shutdown: ShutdownSettings {
            enabled: true,
            delay_minutes: 5,
        },
    };
    fs::create_dir_all(&config.output).unwrap();
    let planned = planner::plan(config).unwrap();
    let output = planned.jobs[0].output.clone();
    let checkpoint = root.path().join("session.json");
    let power = RecordedPower::default();
    let engine = Engine::with_power(checkpoint.clone(), Box::new(power.clone()));
    engine.commands.send(Command::Start(planned)).unwrap();
    engine.commands.send(Command::Resume).unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut scheduled = None;
    loop {
        assert!(Instant::now() < deadline, "Pipeline timed out");
        match engine.events.recv_timeout(Duration::from_secs(5)).unwrap() {
            Event::ShutdownScheduled { pending, restored } => {
                assert!(!restored);
                assert_eq!(
                    pending
                        .deadline
                        .duration_since(pending.scheduled_at)
                        .unwrap(),
                    Duration::from_secs(300)
                );
                scheduled = Some(pending);
            }
            Event::Snapshot(s) if s.state == BatchState::Finished => {
                assert_eq!(s.completed(), 1, "{s:?}");
                break;
            }
            Event::Error(e) => panic!("{e}"),
            _ => {}
        }
    }
    let scheduled = scheduled.expect("Finished batch did not schedule its shutdown");
    drop(engine); // Application close must not schedule another shutdown.
    assert_eq!(*power.0.lock().unwrap(), ["schedule 300"]);
    // The next start shows the same countdown again, and Cancel removes its record.
    let record = root.path().join("pending-shutdown.json");
    assert!(record.is_file());
    let engine = Engine::with_power(checkpoint.clone(), Box::new(power.clone()));
    loop {
        match engine.events.recv_timeout(Duration::from_secs(5)).unwrap() {
            Event::ShutdownScheduled { pending, restored } => {
                assert!(restored);
                assert_eq!(pending, scheduled);
                break;
            }
            Event::Error(e) => panic!("{e}"),
            _ => {}
        }
    }
    engine.commands.send(Command::CancelShutdown).unwrap();
    loop {
        match engine.events.recv_timeout(Duration::from_secs(5)).unwrap() {
            Event::ShutdownCancelled => break,
            Event::Error(e) => panic!("{e}"),
            _ => {}
        }
    }
    drop(engine);
    assert!(!record.exists());
    assert_eq!(*power.0.lock().unwrap(), ["schedule 300", "abort"]);
    assert!(Process::new("python").args(["-c", "from PIL import Image; import sys; im=Image.open(sys.argv[1]); assert im.size==(20,10); assert im.format=='JPEG'"])
        .arg(&output).status().unwrap().success());
    let restored = session::load(&checkpoint).unwrap();
    assert_eq!(restored.completed(), 1);
    assert_eq!(restored.jobs[0].state, JobState::Completed);
    assert!(restored.jobs[0].input.is_file());
    assert!(!restored.jobs[0].staging.exists());
    assert!(
        !batch_mover::workspace::root(&restored.config.output, restored.id, restored.version)
            .exists()
    );
    let records: Vec<serde_json::Value> = fs::read_dir(root.path().join("logs"))
        .unwrap()
        .flat_map(|file| {
            fs::read_to_string(file.unwrap().path())
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect::<Vec<_>>()
        })
        .collect();
    // `sequence` restarts for each launch, so order launches by their first record.
    let started = |instance: &serde_json::Value| {
        records
            .iter()
            .filter(|r| r["instance_id"] == *instance)
            .map(|r| r["timestamp"].as_str().unwrap().to_owned())
            .min()
            .unwrap()
    };
    let mut keyed: Vec<_> = records
        .iter()
        .map(|r| {
            (
                started(&r["instance_id"]),
                r["sequence"].as_u64().unwrap(),
                r.clone(),
            )
        })
        .collect();
    keyed.sort_by(|a, b| (&a.0, a.1).cmp(&(&b.0, b.1)));
    let records: Vec<_> = keyed.into_iter().map(|(_, _, r)| r).collect();
    let events: Vec<_> = records
        .iter()
        .map(|r| r["event"].as_str().unwrap())
        .collect();
    let mut previous = 0;
    for event in [
        "job_started",
        "conversion_staged",
        "output_publish_started",
        "output_published",
        "cleanup_finished",
        "batch_finished",
        "shutdown_scheduled",
        "shutdown_restored",
        "shutdown_cancelled",
        "shutdown_record_cleared",
    ] {
        let index = events
            .iter()
            .position(|e| *e == event)
            .unwrap_or_else(|| panic!("Missing diagnostic event: {event}"));
        assert!(
            index > previous,
            "Unexpected lifecycle event order: {events:?}"
        );
        previous = index;
    }
    assert!(
        records
            .iter()
            .filter(|r| r["event"] == "conversion_staged")
            .all(|r| r["batch_id"] == restored.id.to_string()
                && r["job_id"] == restored.jobs[0].id.to_string())
    );
}

/// Encode a short generated clip through the real pipeline. Returns the published output,
/// the source and the diagnostic records. Needs HandBrakeCLI, ffprobe and ffmpeg on PATH.
fn encode_clip(
    root: &std::path::Path,
    preset: std::path::PathBuf,
    creation_time: Option<&str>,
    keep_modified_time: bool,
) -> (
    std::path::PathBuf,
    std::path::PathBuf,
    Vec<serde_json::Value>,
) {
    let input = root.join("input");
    fs::create_dir(&input).unwrap();
    let source = input.join("clip.mp4");
    let mut generate = Process::new("ffmpeg");
    generate
        .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi"])
        .args(["-i", "testsrc2=size=640x360:rate=30", "-f", "lavfi"])
        .args(["-i", "sine=frequency=440", "-t", "3", "-pix_fmt", "yuv420p"])
        .args(["-c:a", "aac"]);
    if let Some(time) = creation_time {
        generate
            .arg("-metadata")
            .arg(format!("creation_time={time}"));
    }
    assert!(
        generate
            .arg(&source)
            .status()
            .expect("ffmpeg is required to generate the test clip")
            .success()
    );
    assert_eq!(probe(&source).0.as_deref(), creation_time);
    let config = Config {
        input,
        output: root.join("output"),
        python: "python".into(),
        handbrake: "HandBrakeCLI".into(),
        ffprobe: "ffprobe".into(),
        ffmpeg: "ffmpeg".into(),
        preset,
        convert: true,
        quality: 85,
        resolution: [2000, 2000],
        reorganize: false,
        rename: false,
        keep_modified_time,
        sound: SoundSettings::silent(),
        shutdown: ShutdownSettings::default(),
    };
    fs::create_dir_all(&config.output).unwrap();
    let engine = Engine::spawn(root.join("session.json"));
    // Plan through the engine, which checks ffprobe and ffmpeg for video batches.
    engine.commands.send(Command::Plan(config)).unwrap();
    let mut output = None;
    let deadline = Instant::now() + Duration::from_secs(240);
    loop {
        assert!(Instant::now() < deadline, "Pipeline timed out");
        match engine.events.recv_timeout(Duration::from_secs(60)).unwrap() {
            Event::Snapshot(s) if s.state == BatchState::Ready => {
                output = Some(s.jobs[0].output.clone());
                engine.commands.send(Command::Resume).unwrap();
            }
            Event::Snapshot(s) if s.state == BatchState::Finished => {
                assert_eq!(s.completed(), 1, "{s:?}");
                break;
            }
            Event::Error(e) => panic!("{e}"),
            _ => {}
        }
    }
    drop(engine);
    let records = fs::read_dir(root.join("logs"))
        .unwrap()
        .flat_map(|file| {
            fs::read_to_string(file.unwrap().path())
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect::<Vec<_>>()
        })
        .collect();
    (output.unwrap(), source, records)
}

/// `creation_time` at format level and on the first video stream, as ffprobe prints it.
fn probe(path: &std::path::Path) -> (Option<String>, Option<String>) {
    let output = Process::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries"])
        .args([
            "format_tags=creation_time:stream_tags=creation_time",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
        .expect("ffprobe is required");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let tag =
        |value: &serde_json::Value| value["tags"]["creation_time"].as_str().map(str::to_owned);
    (tag(&json["format"]), tag(&json["streams"][0]))
}

fn bundled_preset() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("config/NVENC 1080p30 35Q.json")
}

/// Types of the top-level MP4 boxes in file order, e.g. `["ftyp", "moov", "mdat"]`.
fn top_level_atoms(path: &std::path::Path) -> Vec<String> {
    let bytes = fs::read(path).unwrap();
    let mut atoms = Vec::new();
    let mut at = 0usize;
    while at + 8 <= bytes.len() {
        let size = u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as u64;
        atoms.push(String::from_utf8_lossy(&bytes[at + 4..at + 8]).into_owned());
        let size = match size {
            0 => (bytes.len() - at) as u64, // Runs to the end of the file.
            1 => u64::from_be_bytes(bytes[at + 8..at + 16].try_into().unwrap()),
            size => size,
        };
        assert!(size >= 8, "invalid atom size in {}", path.display());
        at += size as usize;
    }
    atoms
}

fn moov_before_mdat(path: &std::path::Path) -> bool {
    let atoms = top_level_atoms(path);
    let index = |name| atoms.iter().position(|a| a == name).unwrap();
    index("moov") < index("mdat")
}

fn count(records: &[serde_json::Value], event: &str) -> usize {
    records.iter().filter(|r| r["event"] == event).count()
}

/// HandBrakeCLI stamps the encode time; the published output must carry the source's.
/// `cargo test -- --ignored real_handbrake`.
#[test]
#[ignore]
fn real_handbrake_pipeline_restores_source_creation_time() {
    const TAKEN: &str = "2021-06-15T08:30:00.000000Z";
    let root = tempfile::tempdir().unwrap();
    let (output, source, records) = encode_clip(root.path(), bundled_preset(), Some(TAKEN), true);
    assert_eq!(probe(&output), (Some(TAKEN.into()), Some(TAKEN.into())));
    assert!(!moov_before_mdat(&output)); // `Optimize: false`: no fast start added.
    assert_eq!(probe(&source).0.as_deref(), Some(TAKEN)); // Source untouched.
    assert_eq!(
        fs::metadata(&output).unwrap().modified().unwrap(),
        fs::metadata(&source).unwrap().modified().unwrap()
    );
    for event in [
        "metadata_read",
        "metadata_remux_started",
        "metadata_remux_finished",
    ] {
        assert_eq!(count(&records, event), 1, "{event}");
    }
    assert_eq!(count(&records, "metadata_remux_failed"), 0);
    // Nothing is left next to the source, unlike the legacy `<name>.txt` helper file.
    assert_eq!(fs::read_dir(source.parent().unwrap()).unwrap().count(), 1);
}

/// A web-optimized preset keeps `moov` before `mdat` through the metadata remux.
#[test]
#[ignore]
fn real_handbrake_pipeline_keeps_fast_start_for_optimized_presets() {
    const TAKEN: &str = "2021-06-15T08:30:00.000000Z";
    let root = tempfile::tempdir().unwrap();
    let mut preset: serde_json::Value =
        serde_json::from_slice(&fs::read(bundled_preset()).unwrap()).unwrap();
    preset["PresetList"][0]["Optimize"] = serde_json::Value::Bool(true);
    let optimized = root.path().join("optimized.json");
    fs::write(&optimized, serde_json::to_vec_pretty(&preset).unwrap()).unwrap();
    let (output, _, records) = encode_clip(root.path(), optimized, Some(TAKEN), false);
    assert_eq!(probe(&output), (Some(TAKEN.into()), Some(TAKEN.into())));
    assert!(moov_before_mdat(&output), "{:?}", top_level_atoms(&output));
    let started: Vec<_> = records
        .iter()
        .filter(|r| r["event"] == "metadata_remux_started")
        .collect();
    assert_eq!(started[0]["data"]["faststart"], true);
}

/// A source without a tag publishes HandBrake's output as it is, without a remux.
#[test]
#[ignore]
fn real_handbrake_pipeline_without_creation_time_skips_the_remux() {
    let root = tempfile::tempdir().unwrap();
    let (output, source, records) = encode_clip(root.path(), bundled_preset(), None, false);
    assert!(output.is_file());
    assert_eq!(probe(&source), (None, None));
    let read: Vec<_> = records
        .iter()
        .filter(|r| r["event"] == "metadata_read")
        .collect();
    assert_eq!(read.len(), 1);
    assert!(read[0]["data"]["creation_time"].is_null());
    assert_eq!(count(&records, "metadata_remux_started"), 0);
    assert_ne!(
        fs::metadata(&output).unwrap().modified().unwrap(),
        fs::metadata(&source).unwrap().modified().unwrap()
    );
}

/// Needs HandBrakeCLI and ffmpeg on PATH: `cargo test -- --ignored real_handbrake`.
#[test]
#[ignore]
fn real_handbrake_pipeline_reports_encode_progress() {
    let root = tempfile::tempdir().unwrap();
    let input = root.path().join("input");
    fs::create_dir(&input).unwrap();
    assert!(
        Process::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi"])
            .args(["-i", "testsrc2=size=1280x720:rate=30", "-t", "20"])
            .args(["-pix_fmt", "yuv420p"])
            .arg(input.join("clip.mp4"))
            .status()
            .expect("ffmpeg is required to generate the test clip")
            .success()
    );
    let config = Config {
        input,
        output: root.path().join("output"),
        python: "python".into(),
        handbrake: "HandBrakeCLI".into(),
        ffprobe: "ffprobe".into(),
        ffmpeg: "ffmpeg".into(),
        preset: std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("config/NVENC 1080p30 35Q.json"),
        convert: true,
        quality: 85,
        resolution: [2000, 2000],
        reorganize: false,
        rename: false,
        keep_modified_time: false,
        sound: SoundSettings::silent(),
        shutdown: ShutdownSettings::default(),
    };
    fs::create_dir_all(&config.output).unwrap();
    let planned = planner::plan(config).unwrap();
    let video = planned.jobs[0].id;
    let engine = Engine::spawn(root.path().join("session.json"));
    engine.commands.send(Command::Start(planned)).unwrap();
    engine.commands.send(Command::Resume).unwrap();
    let deadline = Instant::now() + Duration::from_secs(240);
    let mut updates = Vec::new();
    loop {
        assert!(Instant::now() < deadline, "Pipeline timed out");
        match engine.events.recv_timeout(Duration::from_secs(30)).unwrap() {
            Event::Progress { job, progress } => {
                assert_eq!(job, video);
                updates.push(progress.fraction());
            }
            Event::Snapshot(s) if s.state == BatchState::Finished => {
                assert_eq!(s.completed(), 1, "{s:?}");
                break;
            }
            Event::Error(e) => panic!("{e}"),
            _ => {}
        }
    }
    assert!(
        updates.len() >= 2,
        "expected several progress updates: {updates:?}"
    );
    assert!(updates.windows(2).all(|w| w[0] <= w[1]), "{updates:?}");
    assert!(*updates.last().unwrap() > 0.5, "{updates:?}");
}

#[test]
fn parent_child_plans_match_the_actual_legacy_organize_and_rename() {
    for reorganize in [false, true] {
        for rename in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let input = root.path().join("input");
            for relative in [
                "root.png",
                "Album 2/direct.png",
                "Album 2/clip 2.mp4",
                "Album 2/Chapter 2/pic 10.png",
                "Album 2/Chapter 2/pic 2.png",
                "Album 2/Chapter 10/nested/one.png",
                "Album 10/子/another.png",
            ] {
                let path = input.join(relative);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, relative).unwrap();
            }
            let reference = root.path().join("reference");
            let preset = root.path().join("preset.json");
            fs::write(&preset, b"{}").unwrap();
            let script = r#"
import sys,shutil
from pathlib import Path
sys.path.insert(0,sys.argv[1])
from move import reorganize_files
from rename import rename_files
source,target=Path(sys.argv[2]),Path(sys.argv[3])
shutil.copytree(source,target)
for path in list(target.rglob('*.png')): path.rename(path.with_suffix('.jpg'))
if sys.argv[4]=='true': reorganize_files(str(target))
if sys.argv[5]=='true': rename_files(str(target))
"#;
            let result = Process::new("python")
                .args(["-c", script])
                .arg(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"))
                .arg(&input)
                .arg(&reference)
                .arg(reorganize.to_string())
                .arg(rename.to_string())
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            let s = planner::plan(Config {
                input,
                output: root.path().join("output"),
                python: "python".into(),
                handbrake: "HandBrakeCLI".into(),
                ffprobe: "ffprobe".into(),
                ffmpeg: "ffmpeg".into(),
                preset,
                convert: true,
                quality: 85,
                resolution: [2000, 2000],
                reorganize,
                rename,
                keep_modified_time: false,
                sound: SoundSettings::silent(),
                shutdown: ShutdownSettings::default(),
            })
            .unwrap();
            for job in &s.jobs {
                let relative = job.output.strip_prefix(&s.config.output).unwrap();
                assert_eq!(
                    fs::read(reference.join(relative)).unwrap_or_else(|e| panic!(
                        "{reorganize}/{rename}: {}: {e}",
                        relative.display()
                    )),
                    fs::read(&job.input).unwrap()
                );
            }
            assert_eq!(
                walkdir::WalkDir::new(&reference)
                    .into_iter()
                    .filter_map(Result::ok)
                    .filter(|e| e.file_type().is_file())
                    .count(),
                s.jobs.len()
            );
        }
    }
}

/// Files of the Convert × Re-organize × Rename matrix. Each holds its own relative path.
/// Root files, two parents and children in natural order (2 < 10), deep children, CJK
/// names, mixed images and videos, non-media files including the Windows special files
/// `desktop.ini` and `Thumbs.db`, a name without extension, a dot file and a double extension.
/// System files sit beside other files, alone in a child folder (`Only thumbs`) and alone
/// in a first-level folder (`System only`), in different letter cases.
const MATRIX: &[&str] = &[
    "root.png",
    "root notes.txt",
    "Album 2/direct.png",
    "Album 2/clip 2.mp4",
    "Album 2/README",
    "Album 2/notes.txt",
    "Album 2/notes 10.txt",
    "Album 2/notes 2.txt",
    "Album 2/desktop.ini",
    "Album 2/Thumbs.db",
    "Album 2/Chapter 2/pic 10.png",
    "Album 2/Chapter 2/pic 2.png",
    "Album 2/Chapter 2/info.txt",
    "Album 2/Chapter 10/nested/one.png",
    "Album 2/Chapter 10/nested/deep/two.JPG",
    "Album 10/子/another.png",
    "Album 10/女巫 1.mov",
    "Album 10/女巫 10.gif",
    "Album 10/女巫 2.bmp",
    "Album 10/.hidden",
    "Album 10/archive.tar.gz",
    "Only text/notes.txt",
    "Album 2/Only thumbs/Thumbs.db",
    "Album 10/.DS_Store",
    "Album 10/EHTHUMBS.DB",
    "System only/desktop.ini",
];
/// Empty folders: a first-level one, children at several depths, and one below a folder
/// that holds only non-media files.
const MATRIX_EMPTY: &[&str] = &[
    "Empty album",
    "Album 2/Empty child",
    "Album 10/子/空",
    "Only text/sub/empty",
];

/// Write the fixture tree. Each file gets its own old modified time, so a copy that loses
/// it shows up.
fn matrix_input(root: &std::path::Path, files: &[&str], empty: &[&str]) -> std::path::PathBuf {
    let input = root.join("input");
    for (index, relative) in files.iter().enumerate() {
        let path = input.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, relative).unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(
                SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000 + 86_400 * index as u64),
            )
            .unwrap();
    }
    for relative in empty {
        fs::create_dir_all(input.join(relative)).unwrap();
    }
    input
}

/// Run the legacy pipeline on a copy of `input`: copy or (stubbed) convert into `reference`,
/// then the actual `reorganize_files` and `rename_files`. The conversion stub is the legacy
/// collection and naming (`collect_files`, `prepare_output_path`) with the bytes copied.
/// Legacy copied system files; Rust leaves them out on purpose, so the legacy side first
/// gets a copy of the input without them (`copytree` keeps the modified times).
fn legacy(
    input: &std::path::Path,
    reference: &std::path::Path,
    convert: bool,
    reorganize: bool,
    rename: bool,
) -> std::process::Output {
    let script = r#"
import sys,shutil
sys.path.insert(0,sys.argv[1])
from move import reorganize_files
from rename import rename_files
from file_utils import collect_files, prepare_output_path
from convert import IMAGE_EXTENSIONS
from convert_video import VIDEO_EXTENSIONS
source,target=sys.argv[2],sys.argv[3]
convert,reorganize,rename=(a=='true' for a in sys.argv[4:7])
system=sys.argv[7].split('|')
stripped=target+'-input'
shutil.copytree(source,stripped,ignore=lambda d,names:[n for n in names if n.lower() in system])
source=stripped
if convert:
    for extensions,ext in ((IMAGE_EXTENSIONS,'.jpg'),(VIDEO_EXTENSIONS,'.mp4')):
        for path in collect_files(source,extensions):
            shutil.copy2(path,prepare_output_path(path,source,target,ext))
else:
    shutil.copytree(source,target)
if reorganize: reorganize_files(target)
if rename: rename_files(target)
"#;
    Process::new("python")
        .args(["-c", script])
        .arg(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"))
        .arg(input)
        .arg(reference)
        .args([convert, reorganize, rename].map(|v| v.to_string()))
        .arg(SYSTEM_FILES.join("|"))
        .env("PYTHONIOENCODING", "utf-8")
        .output()
        .expect("Python with natsort, Pillow and rich is required for the legacy comparison")
}

/// Every folder and file below `root` by relative path with `/`; files map to their text.
fn tree(root: &std::path::Path) -> BTreeMap<String, Option<String>> {
    walkdir::WalkDir::new(root)
        .min_depth(1)
        .into_iter()
        .map(Result::unwrap)
        .map(|e| {
            let relative = e.path().strip_prefix(root).unwrap();
            let content = e
                .file_type()
                .is_file()
                .then(|| String::from_utf8(fs::read(e.path()).unwrap()).unwrap());
            (relative.to_string_lossy().replace('\\', "/"), content)
        })
        .collect()
}

fn matrix_config(
    input: std::path::PathBuf,
    output: std::path::PathBuf,
    preset: std::path::PathBuf,
    convert: bool,
    reorganize: bool,
    rename: bool,
) -> Config {
    Config {
        input,
        output,
        // Copies must not need any of these; conversion plans never run them here.
        python: "missing-python.exe".into(),
        handbrake: "missing-handbrake.exe".into(),
        ffprobe: "missing-ffprobe.exe".into(),
        ffmpeg: "missing-ffmpeg.exe".into(),
        preset,
        convert,
        quality: 85,
        resolution: [2000, 2000],
        reorganize,
        rename,
        keep_modified_time: false,
        sound: SoundSettings::silent(),
        shutdown: ShutdownSettings::default(),
    }
}

/// Snapshots until `done` accepts one; errors fail the test.
fn wait_for(engine: &Engine, done: impl Fn(&Session) -> bool) -> Session {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        assert!(Instant::now() < deadline, "Batch timed out");
        match engine.events.recv_timeout(Duration::from_secs(20)).unwrap() {
            Event::Snapshot(s) if done(&s) => return *s,
            Event::Error(e) => panic!("{e}"),
            _ => {}
        }
    }
}

/// All eight Convert × Re-organize × Rename combinations against the legacy modules.
/// Convert On compares the plan with stubbed legacy conversion. Convert Off runs the whole
/// copy batch through the engine and compares the complete output tree, empty folders and
/// modified times included, first with a failed copy and again after Retry failed.
#[test]
fn convert_reorganize_rename_matrix_matches_the_legacy_modules() {
    for convert in [true, false] {
        for reorganize in [false, true] {
            for rename in [false, true] {
                let label = format!("convert={convert} reorganize={reorganize} rename={rename}");
                let root = tempfile::tempdir().unwrap();
                let input = matrix_input(root.path(), MATRIX, MATRIX_EMPTY);
                let reference = root.path().join("reference");
                let result = legacy(&input, &reference, convert, reorganize, rename);
                assert!(
                    result.status.success(),
                    "{label}: {}",
                    String::from_utf8_lossy(&result.stderr)
                );
                let expected = tree(&reference);
                let preset = root.path().join("preset.json");
                fs::write(&preset, br#"{"PresetList":[{"PresetName":"Fixture"}]}"#).unwrap();
                let output = root.path().join("output");
                fs::create_dir(&output).unwrap();
                let config =
                    matrix_config(input, output.clone(), preset, convert, reorganize, rename);
                if convert {
                    let planned = planner::plan(config).unwrap();
                    assert!(planned.skipped.is_empty(), "{label}");
                    // Planned outputs and the folders they need, with the source bytes.
                    let mut planned_tree = BTreeMap::new();
                    for job in &planned.jobs {
                        let relative = job.output.strip_prefix(&planned.config.output).unwrap();
                        for folder in relative.ancestors().skip(1) {
                            if !folder.as_os_str().is_empty() {
                                let folder = folder.to_string_lossy().replace('\\', "/");
                                planned_tree.insert(folder, None);
                            }
                        }
                        let content = String::from_utf8(fs::read(&job.input).unwrap()).unwrap();
                        planned_tree
                            .insert(relative.to_string_lossy().replace('\\', "/"), Some(content));
                    }
                    assert!(planned.folders.is_empty(), "{label}");
                    assert!(planned.jobs.iter().all(|j| j.kind != Kind::Copy), "{label}");
                    assert_eq!(planned_tree, expected, "{label}");
                    continue;
                }
                // Scan through the engine, which logs the skipped system files.
                let engine = Engine::with_power(
                    root.path().join("session.json"),
                    Box::new(RecordedPower::default()),
                );
                engine.commands.send(Command::Plan(config)).unwrap();
                let planned = wait_for(&engine, |s| s.state == BatchState::Ready);
                let system: Vec<_> = MATRIX
                    .iter()
                    .filter(|f| is_system_file(std::path::Path::new(f)))
                    .collect();
                let copied = MATRIX.len() - system.len();
                assert_eq!(planned.skipped.len(), system.len(), "{label}");
                assert!(planned.jobs.iter().all(|j| j.kind == Kind::Copy), "{label}");
                assert_eq!(planned.jobs.len(), copied, "{label}");
                // A source changed after the scan fails its copy; the other files finish.
                let broken = planned
                    .jobs
                    .iter()
                    .find(|j| j.input.ends_with("Album 2/notes 2.txt"))
                    .unwrap();
                let (source, source_time) = (broken.input.clone(), broken.source_time().unwrap());
                let original = fs::read(&source).unwrap();
                fs::write(&source, b"changed after the scan").unwrap();
                engine.commands.send(Command::Resume).unwrap();
                let s = wait_for(&engine, |s| s.state == BatchState::Finished);
                assert_eq!((s.completed(), s.failed()), (copied - 1, 1), "{label}");
                // Legacy renumbered the files that remained after a failure; Rust keeps the
                // numbers it planned, so the failed file only leaves a gap.
                let mut partial = expected.clone();
                let missing = expected
                    .iter()
                    .find(|(_, content)| content.as_deref() == Some("Album 2/notes 2.txt"))
                    .map(|(path, _)| path.clone())
                    .unwrap();
                partial.remove(&missing);
                assert_eq!(tree(&output), partial, "{label}");
                fs::write(&source, original).unwrap();
                fs::File::options()
                    .write(true)
                    .open(&source)
                    .unwrap()
                    .set_modified(source_time)
                    .unwrap();
                engine.commands.send(Command::RetryFailed).unwrap();
                engine.commands.send(Command::Resume).unwrap();
                let s = wait_for(&engine, |s| {
                    s.state == BatchState::Finished && s.failed() == 0
                });
                assert_eq!(s.completed(), copied, "{label}");
                drop(engine);
                let logged: Vec<serde_json::Value> = fs::read_dir(root.path().join("logs"))
                    .unwrap()
                    .flat_map(|file| {
                        fs::read_to_string(file.unwrap().path())
                            .unwrap()
                            .lines()
                            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
                            .collect::<Vec<_>>()
                    })
                    .filter(|r| r["event"] == "system_files_skipped")
                    .collect();
                assert_eq!(logged.len(), 1, "{label}");
                assert_eq!(logged[0]["data"]["count"], system.len(), "{label}");
                assert_eq!(logged[0]["batch_id"], s.id.to_string(), "{label}");
                assert_eq!(tree(&output), expected, "{label}");
                for (path, content) in &expected {
                    if content.is_some() {
                        let time = |root: &std::path::Path| {
                            fs::metadata(root.join(path)).unwrap().modified().unwrap()
                        };
                        assert_eq!(time(&output), time(&reference), "{label}: {path}");
                    }
                }
                assert!(!batch_mover::workspace::root(&s.config.output, s.id, s.version).exists());
            }
        }
    }
}

/// Collisions the legacy pipeline resolved by losing a file or by crashing midway. Rust
/// refuses the scan before anything is created.
#[test]
fn matrix_name_collisions_are_rejected_before_any_work() {
    for (files, convert, reorganize, rename, error, legacy_outcome) in [
        // Conversion maps both to `same.jpg`; legacy kept the last one written.
        (
            &["Album/same.png", "Album/same.jpg"][..],
            true,
            false,
            false,
            "collision",
            "lost",
        ),
        // Re-organize maps both to `Album/a_b_1.txt`; legacy `shutil.move` overwrote one.
        (
            &["Album/a_b/x.txt", "Album/a/b/y.txt"][..],
            false,
            true,
            false,
            "collision",
            "lost",
        ),
        // Rename turns `notes` into `Album 1`, the folder holding `x.txt`; legacy crashed.
        (
            &["Album/notes", "Album/Album 1/x.txt"][..],
            false,
            false,
            true,
            "both a file and a folder",
            "crash",
        ),
    ] {
        let label = format!("{files:?}");
        let root = tempfile::tempdir().unwrap();
        let input = matrix_input(root.path(), files, &[]);
        let reference = root.path().join("reference");
        let result = legacy(&input, &reference, convert, reorganize, rename);
        match legacy_outcome {
            "lost" => {
                assert!(result.status.success(), "{label}");
                let kept = tree(&reference).values().filter(|c| c.is_some()).count();
                assert_eq!(kept, files.len() - 1, "{label}");
            }
            _ => assert!(!result.status.success(), "{label}"),
        }
        let output = root.path().join("output");
        fs::create_dir(&output).unwrap();
        let config = matrix_config(
            input,
            output.clone(),
            "".into(),
            convert,
            reorganize,
            rename,
        );
        let message = planner::plan(config).unwrap_err().to_string();
        assert!(message.contains(error), "{label}: {message}");
        assert_eq!(fs::read_dir(&output).unwrap().count(), 0, "{label}");
        assert!(!root.path().join(".batch-mover-temp").exists(), "{label}");
    }
}
