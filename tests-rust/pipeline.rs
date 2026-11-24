use batch_mover::{
    engine::{Command, Engine, Event},
    model::*,
    planner,
    power::{Abort, Power},
    session,
};
use std::{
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
