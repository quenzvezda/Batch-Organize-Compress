use batch_mover::{
    archive::{self, Archiver},
    engine::{Command, Engine, Event, HANDBRAKE_NOT_SET_UP, ToolAnswer},
    metadata,
    model::*,
    planner,
    power::{Abort, Power},
    session, vault,
    worker::{Captured, Conversion},
};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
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

/// A solid-colour image, saved in the format its extension names.
fn save_image(path: &Path, width: u32, height: u32, colour: [u8; 3]) {
    image::RgbImage::from_pixel(width, height, image::Rgb(colour))
        .save(path)
        .unwrap();
}

/// `path` is a JPEG of `size`, whatever its name says.
fn assert_jpeg(path: &Path, size: (u32, u32)) {
    let bytes = fs::read(path).unwrap();
    assert_eq!(
        image::guess_format(&bytes).unwrap(),
        image::ImageFormat::Jpeg,
        "{}",
        path.display()
    );
    let decoded = image::load_from_memory(&bytes).unwrap();
    assert_eq!(
        (decoded.width(), decoded.height()),
        size,
        "{}",
        path.display()
    );
}

#[test]
fn real_image_pipeline_publishes_and_restores_completed_job() {
    let root = tempfile::tempdir().unwrap();
    let input = root.path().join("input with spaces");
    fs::create_dir(&input).unwrap();
    save_image(&input.join("sample.png"), 80, 40, [255, 0, 0]);
    let config = Config {
        input,
        output: root.path().join("output with spaces"),
        handbrake: "HandBrakeCLI".into(),
        sevenzip: "7z".into(),
        vault: "unused-vault.json".into(),
        preset: "".into(),
        convert: true,
        quality: 85,
        resolution: [20, 20],
        auto_extract: false,
        reorganize: false,
        rename: false,
        keep_modified_time: false,
        sound: SoundSettings::silent(),
        shutdown: ShutdownSettings {
            enabled: true,
            delay_minutes: 5,
        },
        parallel: Parallel::default(),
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
    assert_jpeg(&output, (20, 10));
    let red = image::open(&output).unwrap().to_rgb8();
    assert!(red.get_pixel(10, 5)[0] > 240 && red.get_pixel(10, 5)[1] < 16);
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
    // Converted inside the app: no process, and the steps are timed.
    let started = records
        .iter()
        .find(|r| r["event"] == "job_started")
        .unwrap();
    assert!(started["data"]["converter_pid"].is_null() && started["data"]["executable"].is_null());
    let staged = records
        .iter()
        .find(|r| r["event"] == "conversion_staged")
        .unwrap();
    assert_eq!(staged["data"]["image"]["width"], 20);
    assert!(staged["data"]["image"]["encode_ms"].is_f64());
}

/// Encode a short generated clip through the real pipeline. Returns the published output,
/// the source and the diagnostic records. Needs HandBrakeCLI and ffmpeg (which generates the
/// clip) on PATH; the app itself runs neither ffmpeg nor ffprobe.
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
    assert_eq!(dates(&source).0.as_deref(), creation_time);
    let config = Config {
        input,
        output: root.join("output"),
        handbrake: handbrake(),
        sevenzip: "7z".into(),
        vault: "unused-vault.json".into(),
        preset,
        convert: true,
        quality: 85,
        resolution: [2000, 2000],
        auto_extract: false,
        reorganize: false,
        rename: false,
        keep_modified_time,
        sound: SoundSettings::silent(),
        shutdown: ShutdownSettings::default(),
        parallel: Parallel::default(),
    };
    fs::create_dir_all(&config.output).unwrap();
    let engine = Engine::spawn(root.join("session.json"));
    // Plan through the engine, like a scan.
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

/// `creation_time` at format level and on the first video stream, as the app reads it.
/// When ffprobe is installed, it must print the same: an outside witness of the reader.
fn dates(path: &Path) -> (Option<String>, Option<String>) {
    let reading = metadata::read(path).unwrap();
    let ours = (
        reading.format.map(|f| f.value),
        reading.stream.map(|f| f.value),
    );
    if let Some(theirs) = ffprobe_dates(path) {
        assert_eq!(
            ours,
            theirs,
            "reader and ffprobe differ on {}",
            path.display()
        );
    }
    ours
}

fn ffprobe() -> Process {
    Process::new(std::env::var_os("FFPROBE").unwrap_or("ffprobe".into()))
}

/// ffprobe's `creation_time` tags exactly as the engine called it before the reader replaced
/// it, or `None` when ffprobe is not installed. `Err` when ffprobe cannot read the file.
fn ffprobe_json(path: &Path) -> Option<Result<serde_json::Value, String>> {
    let output = ffprobe()
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries"])
        .args([
            "format_tags=creation_time:stream_tags=creation_time",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
        .ok()?;
    if !output.status.success() {
        return Some(Err(String::from_utf8_lossy(&output.stderr)
            .trim()
            .to_owned()));
    }
    Some(serde_json::from_slice(&output.stdout).map_err(|e| e.to_string()))
}

/// The format and first video stream `creation_time` in ffprobe's JSON, the key in any case,
/// as the engine's former `metadata::creation_time` took them.
fn ffprobe_tags(json: &serde_json::Value) -> (Option<String>, Option<String>) {
    let tag = |tags: &serde_json::Value| {
        tags.as_object()?
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case("creation_time"))
            .and_then(|(_, value)| value.as_str())
            .map(str::to_owned)
    };
    (
        tag(&json["format"]["tags"]),
        tag(&json["streams"][0]["tags"]),
    )
}

fn ffprobe_dates(path: &Path) -> Option<(Option<String>, Option<String>)> {
    Some(ffprobe_tags(&ffprobe_json(path)?.unwrap()))
}

/// The HandBrakeCLI the real tests run: `BATCH_MOVER_HANDBRAKE` (e.g. the pinned release
/// extracted somewhere), else `HandBrakeCLI` from PATH.
/// `$env:BATCH_MOVER_HANDBRAKE = 'D:\HB\1.11.2\HandBrakeCLI.exe'; cargo test --test pipeline -- --ignored real_handbrake`
fn handbrake() -> PathBuf {
    std::env::var_os("BATCH_MOVER_HANDBRAKE")
        .filter(|v| !v.is_empty())
        .map_or_else(|| "HandBrakeCLI".into(), PathBuf::from)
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

/// File offset of the top-level `moov` box.
fn moov_offset(path: &std::path::Path) -> u64 {
    let bytes = fs::read(path).unwrap();
    let mut at = 0usize;
    while at + 8 <= bytes.len() {
        let size = u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as u64;
        if &bytes[at + 4..at + 8] == b"moov" {
            return at as u64;
        }
        let size = match size {
            0 => (bytes.len() - at) as u64,
            1 => u64::from_be_bytes(bytes[at + 8..at + 16].try_into().unwrap()),
            size => size,
        };
        at += size as usize;
    }
    panic!("no moov in {}", path.display())
}

fn moov_before_mdat(path: &std::path::Path) -> bool {
    let atoms = top_level_atoms(path);
    let index = |name| atoms.iter().position(|a| a == name).unwrap();
    index("moov") < index("mdat")
}

fn count(records: &[serde_json::Value], event: &str) -> usize {
    records.iter().filter(|r| r["event"] == event).count()
}

fn record<'a>(records: &'a [serde_json::Value], event: &str) -> &'a serde_json::Value {
    let found: Vec<_> = records.iter().filter(|r| r["event"] == event).collect();
    assert_eq!(found.len(), 1, "{event}");
    &found[0]["data"]
}

/// The restore patched HandBrake's encode in place: same size, `moov` where HandBrake put it.
fn assert_patched_in_place(output: &Path, records: &[serde_json::Value]) {
    let encoded = record(records, "conversion_encoded");
    assert_eq!(fs::metadata(output).unwrap().len(), encoded["bytes"]);
    let restored = record(records, "metadata_restored");
    assert_eq!(moov_offset(output), restored["moov_offset"]);
    // mvhd, and the tkhd and mdhd of the video and the audio track.
    assert_eq!(restored["boxes"], 5);
}

/// HandBrakeCLI stamps the encode time; the published output must carry the source's.
/// `cargo test --test pipeline -- --ignored real_handbrake`.
#[test]
#[ignore]
fn real_handbrake_pipeline_restores_source_creation_time() {
    const TAKEN: &str = "2021-06-15T08:30:00.000000Z";
    let root = tempfile::tempdir().unwrap();
    let (output, source, records) = encode_clip(root.path(), bundled_preset(), Some(TAKEN), true);
    assert_eq!(dates(&output), (Some(TAKEN.into()), Some(TAKEN.into())));
    assert!(!moov_before_mdat(&output)); // `Optimize: false`: HandBrake writes moov last.
    assert_patched_in_place(&output, &records);
    assert_eq!(dates(&source).0.as_deref(), Some(TAKEN)); // Source untouched.
    assert_eq!(
        fs::metadata(&output).unwrap().modified().unwrap(),
        fs::metadata(&source).unwrap().modified().unwrap()
    );
    assert_eq!(record(&records, "metadata_read")["tag"], "format");
    assert_eq!(
        record(&records, "metadata_restored")["creation_time"],
        TAKEN
    );
    assert_eq!(count(&records, "metadata_restore_failed"), 0);
    // HandBrake's own tags stay: only the dates changed.
    if let Ok(output) = ffprobe()
        .args([
            "-v",
            "error",
            "-show_entries",
            "format_tags=encoder",
            "-of",
            "json",
        ])
        .arg(&output)
        .output()
    {
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let encoder = json["format"]["tags"]["encoder"]
            .as_str()
            .unwrap_or_default();
        assert!(encoder.starts_with("HandBrake"), "{encoder}");
    }
    // Nothing is left next to the source, unlike the legacy `<name>.txt` helper file.
    assert_eq!(fs::read_dir(source.parent().unwrap()).unwrap().count(), 1);
}

/// A web-optimized encode (`moov` before `mdat`) stays web-optimized: the patch never moves
/// `moov` and keeps the size.
#[test]
#[ignore]
fn real_handbrake_pipeline_keeps_a_fast_start_encode_fast_start() {
    const TAKEN: &str = "2021-06-15T08:30:00.000000Z";
    let root = tempfile::tempdir().unwrap();
    let mut preset: serde_json::Value =
        serde_json::from_slice(&fs::read(bundled_preset()).unwrap()).unwrap();
    preset["PresetList"][0]["Optimize"] = serde_json::Value::Bool(true);
    let optimized = root.path().join("optimized.json");
    fs::write(&optimized, serde_json::to_vec_pretty(&preset).unwrap()).unwrap();
    let (output, _, records) = encode_clip(root.path(), optimized, Some(TAKEN), false);
    assert_eq!(dates(&output), (Some(TAKEN.into()), Some(TAKEN.into())));
    assert!(moov_before_mdat(&output), "{:?}", top_level_atoms(&output));
    assert_patched_in_place(&output, &records);
}

/// A source without a tag publishes HandBrake's output as it is, without a restore.
#[test]
#[ignore]
fn real_handbrake_pipeline_without_creation_time_skips_the_restore() {
    let root = tempfile::tempdir().unwrap();
    let (output, source, records) = encode_clip(root.path(), bundled_preset(), None, false);
    assert!(output.is_file());
    assert_eq!(dates(&source), (None, None));
    assert!(record(&records, "metadata_read")["creation_time"].is_null());
    assert_eq!(count(&records, "metadata_restored"), 0);
    assert_eq!(count(&records, "conversion_encoded"), 0);
    // HandBrake's encode time stays.
    assert!(dates(&output).0.is_some());
    assert_ne!(
        fs::metadata(&output).unwrap().modified().unwrap(),
        fs::metadata(&source).unwrap().modified().unwrap()
    );
}

/// Every preset in `config\` (the new NVENC format and the old `NVEC-28/35` files) is
/// imported by the HandBrakeCLI under test and encodes a clip through the real pipeline,
/// including the scan-time check of the tool.
#[test]
#[ignore]
fn real_handbrake_pipeline_imports_every_bundled_preset() {
    let presets: Vec<PathBuf> = fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("config"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.extension().is_some_and(|e| e == "json")
                && !p
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("archive_passwords")
        })
        .collect();
    assert_eq!(presets.len(), 4, "{presets:?}");
    for preset in presets {
        let root = tempfile::tempdir().unwrap();
        let (output, _, records) = encode_clip(root.path(), preset.clone(), None, false);
        assert!(
            fs::metadata(&output).unwrap().len() > 1000,
            "{}",
            preset.display()
        );
        assert_eq!(
            record(&records, "handbrake_tool_checked")["error"],
            serde_json::Value::Null
        );
        println!(
            "{}: {} bytes",
            preset.display(),
            fs::metadata(&output).unwrap().len()
        );
    }
}

/// A scan with videos and no working HandBrakeCLI asks instead of failing; "Continue without
/// videos" plans them as Failed and converts the image. Runs the real check on a path that
/// does not exist, so it needs no HandBrakeCLI.
#[test]
fn a_scan_without_handbrake_asks_and_continues_without_the_videos() {
    let root = tempfile::tempdir().unwrap();
    let input = root.path().join("input");
    fs::create_dir(&input).unwrap();
    fs::write(input.join("clip.mp4"), b"not decoded: the job fails before").unwrap();
    save_image(&input.join("photo.png"), 40, 30, [10, 20, 30]);
    let output = root.path().join("output");
    fs::create_dir(&output).unwrap();
    let mut config = matrix_config(input, output, bundled_preset(), true, false, false);
    config.handbrake = root.path().join("not installed").join("HandBrakeCLI.exe");
    let engine = Engine::spawn(root.path().join("session.json"));
    engine.commands.send(Command::Plan(config)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    let request_id = loop {
        assert!(Instant::now() < deadline, "no question");
        match engine.events.recv_timeout(Duration::from_secs(30)).unwrap() {
            Event::ToolsRequired { request_id, needs } => {
                assert_eq!(needs.len(), 1);
                assert_eq!(needs[0].files, 1);
                break request_id;
            }
            Event::Snapshot(s) => panic!("planned without asking: {:?}", s.state),
            Event::Error(e) => panic!("{e}"),
            _ => {}
        }
    };
    assert!(
        !root
            .path()
            .join("output")
            .join(".batch-mover-temp")
            .exists()
    );
    engine
        .commands
        .send(Command::AnswerTools {
            request_id,
            answer: ToolAnswer::Continue,
        })
        .unwrap();
    let ready = wait_for(&engine, |s| s.state == BatchState::Ready);
    let video = ready.jobs.iter().find(|j| j.kind == Kind::Video).unwrap();
    assert_eq!(video.state, JobState::Failed(HANDBRAKE_NOT_SET_UP.into()));
    engine.commands.send(Command::Resume).unwrap();
    let finished = wait_for(&engine, |s| s.state == BatchState::Finished);
    assert_eq!(finished.completed(), 1);
    assert_eq!(finished.failed(), 1);
}

/// Compares the date reader with ffprobe, called as the engine called it before the reader
/// replaced it, on every video below the folder in `BATCH_MOVER_DATE_PARITY_DIR` (phone
/// videos, for example). Needs ffprobe on PATH or in `FFPROBE`; only reads the files.
/// `$env:BATCH_MOVER_DATE_PARITY_DIR = 'D:\Phone'; cargo test --test pipeline -- --ignored date_reader_matches_ffprobe --nocapture`
#[test]
#[ignore]
fn date_reader_matches_ffprobe() {
    let Some(folder) = std::env::var_os("BATCH_MOVER_DATE_PARITY_DIR") else {
        eprintln!("Set BATCH_MOVER_DATE_PARITY_DIR to a folder of videos to compare.");
        return;
    };
    const VIDEOS: [&str; 9] = [
        "mp4", "mov", "m4v", "3gp", "mkv", "webm", "avi", "ts", "m2ts",
    ];
    let mut files: Vec<PathBuf> = walkdir::WalkDir::new(&folder)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
        .map(|e| e.into_path())
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| VIDEOS.contains(&e.to_ascii_lowercase().as_str()))
        })
        .collect();
    files.sort();
    assert!(
        !files.is_empty(),
        "no videos below {}",
        folder.to_string_lossy()
    );
    let mut different = Vec::new();
    for file in &files {
        let theirs = ffprobe_json(file)
            .expect("ffprobe is not installed (PATH or FFPROBE)")
            .map(|json| ffprobe_tags(&json));
        let ours = metadata::read(file).map(|r| {
            let chosen = r
                .creation_time()
                .map(|(f, tag)| (f.value.clone(), tag.name()));
            let container = r.container;
            (
                r.format.map(|f| f.value),
                r.stream.map(|f| f.value),
                chosen,
                container,
            )
        });
        let same = match (&theirs, &ours) {
            (Ok((format, stream)), Ok((our_format, our_stream, chosen, _))) => {
                // The engine's choice from ffprobe: format first, then the stream; blank = none.
                let pick = |v: &Option<String>| v.clone().filter(|v| !v.trim().is_empty());
                let their_choice = pick(format)
                    .map(|v| (v, "format"))
                    .or_else(|| pick(stream).map(|v| (v, "video_stream")));
                format == our_format && stream == our_stream && &their_choice == chosen
            }
            // Both refuse the file (no moov, say): the job failed before encoding then and now.
            (Err(_), Err(_)) => true,
            // Not a video at all (text named .mp4): ffprobe failed, the reader finds no
            // container and the job goes on to HandBrake, which fails it. Deliberate.
            (Err(_), Ok((None, None, None, metadata::Container::Unknown))) => true,
            _ => false,
        };
        let name = file
            .strip_prefix(&folder)
            .unwrap_or(file)
            .display()
            .to_string();
        println!(
            "{} {name}: ffprobe {theirs:?} / reader {ours:?}",
            if same { "same" } else { "DIFFERENT" }
        );
        if !same {
            different.push(name);
        }
    }
    println!(
        "{}/{} files read alike",
        files.len() - different.len(),
        files.len()
    );
    assert!(different.is_empty(), "differences: {different:?}");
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
        handbrake: handbrake(),
        sevenzip: "7z".into(),
        vault: "unused-vault.json".into(),
        preset: std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("config/NVENC 1080p30 35Q.json"),
        convert: true,
        quality: 85,
        resolution: [2000, 2000],
        auto_extract: false,
        reorganize: false,
        rename: false,
        keep_modified_time: false,
        sound: SoundSettings::silent(),
        shutdown: ShutdownSettings::default(),
        parallel: Parallel::default(),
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
                handbrake: "HandBrakeCLI".into(),
                sevenzip: "7z".into(),
                vault: "unused-vault.json".into(),
                preset,
                convert: true,
                quality: 85,
                resolution: [2000, 2000],
                auto_extract: false,
                reorganize,
                rename,
                keep_modified_time: false,
                sound: SoundSettings::silent(),
                shutdown: ShutdownSettings::default(),
                parallel: Parallel::default(),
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
    // A vault of the test's own; a missing file is an empty vault.
    let vault = output.with_file_name("vault.json");
    Config {
        input,
        output,
        // Copies must not need any of these; conversion plans never run them here.
        handbrake: "missing-handbrake.exe".into(),
        sevenzip: "7z".into(),
        vault,
        preset,
        convert,
        quality: 85,
        resolution: [2000, 2000],
        auto_extract: false,
        reorganize,
        rename,
        keep_modified_time: false,
        sound: SoundSettings::silent(),
        shutdown: ShutdownSettings::default(),
        parallel: Parallel::default(),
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

/// Extracts zip and tar archives with Python's `zipfile`/`tarfile`, as legacy did, so the
/// legacy comparison runs without 7-Zip. The real-tool variant uses `SevenZip`.
struct PythonArchiver;
impl Archiver for PythonArchiver {
    fn check(&mut self, _: &Path, _: &[archive::Format]) -> anyhow::Result<()> {
        Ok(())
    }
    fn list(
        &mut self,
        _: &Path,
        _: &Path,
        _: Option<&archive::Secret>,
    ) -> anyhow::Result<Captured> {
        Ok(Captured {
            code: Some(0),
            stdout: "----------\n".into(),
            stderr: String::new(),
        })
    }
    fn extract(&mut self, _: &Path, extract: &archive::Extract) -> anyhow::Result<Conversion> {
        Conversion::start(
            Process::new("python")
                .args([
                    "-c",
                    "import sys,zipfile,tarfile\na,t=sys.argv[1:3]\nif a.lower().endswith('.zip'): zipfile.ZipFile(a).extractall(t)\nelse: tarfile.open(a).extractall(t,filter='data')",
                ])
                .arg(extract.archive)
                .arg(extract.target)
                .stdin(std::process::Stdio::null()),
        )
    }
}

/// Files inside the archives of the extraction comparison, each holding its own path.
const PHOTOS_ZIP: &[&str] = &[
    "p 10.png",
    "p 2.png",
    "readme.txt",
    "inner.zip", // A nested archive: an ordinary file, in legacy too.
    "Trip/day 1.png",
    "Trip/day 2.mp4",
    "Trip/Night/late.png",
    "女巫/子.png",
];
const MOON_TAR_GZ: &[&str] = &["x.png", "sub/y.txt"];
/// Source files beside the archives. `Nested/deep.zip` is an archive in a subfolder: legacy
/// `copytree(ignore=…)` dropped it, Rust copies it as an ordinary file.
const BESIDE: &[&str] = &[
    "root.png",
    "root notes.txt",
    "Album 2/a.png",
    "Album 2/notes.txt",
    "Album 2/Chapter/b.png",
    "Nested/deep.zip",
];

/// Write `photos.zip` and `月.tar.gz` (built with Python's zipfile/tarfile) and the files
/// beside them.
fn extraction_input(root: &Path) -> PathBuf {
    let input = matrix_input(root, BESIDE, &[]);
    let script = r#"
import sys,zipfile,tarfile,io
root=sys.argv[1]
with zipfile.ZipFile(root+'/photos.zip','w') as z:
    for name in sys.argv[2].split('|'): z.writestr(name,name)
with tarfile.open(root+'/月.tar.gz','w:gz') as t:
    for name in sys.argv[3].split('|'):
        data=name.encode(); info=tarfile.TarInfo(name); info.size=len(data); t.addfile(info,io.BytesIO(data))
"#;
    let status = Process::new("python")
        .args(["-X", "utf8", "-c", script])
        .arg(&input)
        .arg(PHOTOS_ZIP.join("|"))
        .arg(MOON_TAR_GZ.join("|"))
        .status()
        .unwrap();
    assert!(status.success());
    input
}

/// The legacy pipeline with Auto-Extract: the real `auto_extract_archives` into a staging
/// folder, then copy or (stubbed) convert both trees into `reference` as `main.py` did, then
/// the real `reorganize_files` and `rename_files`.
fn legacy_extract(
    input: &Path,
    reference: &Path,
    convert: bool,
    reorganize: bool,
    rename: bool,
) -> std::process::Output {
    let script = r#"
import sys,shutil,os
sys.path.insert(0,sys.argv[1])
from move import reorganize_files
from rename import rename_files
from file_utils import collect_files, prepare_output_path
from convert import IMAGE_EXTENSIONS
from convert_video import VIDEO_EXTENSIONS
from extract import auto_extract_archives, ARCHIVE_EXTENSIONS
source,target=sys.argv[2],sys.argv[3]
convert,reorganize,rename=(a=='true' for a in sys.argv[4:7])
staging=target+'-staging'
result=auto_extract_archives(source,staging,[])
assert not result.failed, result.failed
if convert:
    for base in (source,staging):
        for extensions,ext in ((IMAGE_EXTENSIONS,'.jpg'),(VIDEO_EXTENSIONS,'.mp4')):
            for path in collect_files(base,extensions):
                shutil.copy2(path,prepare_output_path(path,base,target,ext))
else:
    shutil.copytree(source,target,dirs_exist_ok=True,ignore=shutil.ignore_patterns(*[f'*{e}' for e in ARCHIVE_EXTENSIONS]))
    shutil.copytree(staging,target,dirs_exist_ok=True)
if reorganize: reorganize_files(target)
if rename: rename_files(target)
"#;
    Process::new("python")
        .args(["-X", "utf8", "-c", script])
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("src"))
        .arg(input)
        .arg(reference)
        .args([convert, reorganize, rename].map(|v| v.to_string()))
        .env("PYTHONIOENCODING", "utf-8")
        .output()
        .expect("Python with natsort and rich is required for the legacy comparison")
}

/// Auto-extract on, for every Convert × Re-organize × Rename combination, against the legacy
/// modules. Convert On compares the plan made after extraction; Convert Off runs the batch
/// and compares the whole output tree. The one intentional difference: the archive in a
/// subfolder (`Nested/deep.zip`) is copied by Rust and dropped by legacy.
fn extraction_matrix(archiver: fn() -> Box<dyn Archiver>, sevenzip: PathBuf) {
    for convert in [true, false] {
        for reorganize in [false, true] {
            for rename in [false, true] {
                let label = format!("convert={convert} reorganize={reorganize} rename={rename}");
                let root = tempfile::tempdir().unwrap();
                let input = extraction_input(root.path());
                let reference = root.path().join("reference");
                let result = legacy_extract(&input, &reference, convert, reorganize, rename);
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
                let config = Config {
                    auto_extract: true,
                    sevenzip: sevenzip.clone(),
                    ..matrix_config(input, output.clone(), preset, convert, reorganize, rename)
                };
                let engine = Engine::with_archiver(
                    root.path().join("session.json"),
                    Box::new(RecordedPower::default()),
                    Box::new(metadata::Builtin),
                    archiver(),
                );
                engine.commands.send(Command::Plan(config)).unwrap();
                let planned = wait_for(&engine, |s| s.state == BatchState::Ready);
                let archives: Vec<_> = planned.archives().collect();
                assert_eq!(archives.len(), 2, "{label}");
                assert!(
                    archives.iter().all(|j| j.state == JobState::Completed),
                    "{label}: {archives:?}"
                );
                let nested = |path: &String| path.ends_with(".zip") && path.starts_with("Nested");
                if convert {
                    let mut planned_tree = BTreeMap::new();
                    for job in planned.jobs.iter().filter(|j| j.kind != Kind::Archive) {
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
                    assert_eq!(planned_tree, expected, "{label}");
                    continue;
                }
                engine.commands.send(Command::Resume).unwrap();
                let s = wait_for(&engine, |s| s.state == BatchState::Finished);
                assert_eq!(s.failed(), 0, "{label}");
                drop(engine);
                let mut actual = tree(&output);
                let copied: Vec<_> = actual.keys().filter(|p| nested(p)).cloned().collect();
                assert_eq!(copied.len(), 1, "{label}: {copied:?}");
                assert_eq!(actual[&copied[0]].as_deref(), Some("Nested/deep.zip"));
                actual.remove(&copied[0]);
                assert_eq!(actual, expected, "{label}");
                assert!(!batch_mover::workspace::root(&s.config.output, s.id, s.version).exists());
            }
        }
    }
}

#[test]
fn auto_extract_matrix_matches_the_legacy_modules() {
    extraction_matrix(|| Box::new(PythonArchiver), "unused-7z.exe".into());
}

/// The same comparison with the real 7-Zip. `cargo test --test pipeline -- --ignored real_7zip`.
#[test]
#[ignore]
fn real_7zip_auto_extract_matrix_matches_the_legacy_modules() {
    extraction_matrix(|| Box::new(archive::SevenZip), seven_zip());
}

fn seven_zip() -> PathBuf {
    let tool = batch_mover::runtime::sevenzip();
    assert!(tool.is_file(), "7-Zip is required: {}", tool.display());
    tool
}
/// WinRAR's console `Rar.exe`, which creates the RAR fixtures; those are skipped without it.
fn rar_exe() -> Option<PathBuf> {
    let tool = PathBuf::from(r"C:\Program Files\WinRAR\Rar.exe");
    tool.is_file().then_some(tool)
}
/// Pack the contents of `source` into `archive` with `tool` and `args`, from inside `source`.
fn pack(tool: &Path, args: &[&str], archive: &Path, source: &Path) {
    let status = Process::new(tool)
        .args(args)
        .arg(archive)
        .arg(".")
        .current_dir(source)
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "{} {args:?}", archive.display());
}
/// The content every real fixture archive holds: a CJK name and a file big enough to split.
fn archive_content(root: &Path) -> (PathBuf, BTreeMap<String, Vec<u8>>) {
    let source = root.join("content");
    let mut files = BTreeMap::new();
    files.insert("photo.png".to_owned(), b"not really a png".to_vec());
    files.insert("Sub/女巫 1.txt".to_owned(), "女巫".as_bytes().to_vec());
    // xorshift: incompressible enough that 100 KB volumes split it.
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let noise: Vec<u8> = (0..250_000)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 24) as u8
        })
        .collect();
    files.insert("Sub/deep/noise.bin".to_owned(), noise);
    for (relative, bytes) in &files {
        let path = source.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }
    (source, files)
}
/// Never given to the app; it must not show up in any log or checkpoint either.
const FIXTURE_PASSWORD: &str = "Secret-pw-123";

/// Every format with the real 7-Zip through the engine: plain archives, multi-volume sets,
/// encrypted ones (zip, 7z, 7z with encrypted headers, rar, rar with encrypted headers),
/// damaged ones, CJK names, and a loose file beside them; then the Convert Off batch.
#[test]
#[ignore]
fn real_7zip_extracts_every_format_and_reports_failed_archives() {
    let root = tempfile::tempdir().unwrap();
    let tool = seven_zip();
    let (content, files) = archive_content(root.path());
    let input = root.path().join("input");
    fs::create_dir(&input).unwrap();
    fs::write(input.join("loose.txt"), b"loose").unwrap();
    let pw = format!("-p{FIXTURE_PASSWORD}");
    let mut plain = vec![
        "plain", "seven", "tarball", "gz", "bz", "xz", "女巫", "split",
    ];
    for (name, args) in [
        ("plain.zip", vec!["a", "-tzip"]),
        ("seven.7z", vec!["a", "-t7z"]),
        ("tarball.tar", vec!["a", "-ttar"]),
        ("女巫.zip", vec!["a", "-tzip"]),
        ("split.7z", vec!["a", "-t7z", "-v100k"]),
        ("enc-zip.zip", vec!["a", "-tzip", &pw]),
        ("enc-7z.7z", vec!["a", "-t7z", &pw]),
        ("enchead-7z.7z", vec!["a", "-t7z", &pw, "-mhe=on"]),
    ] {
        let mut args = args;
        args.extend(["-bso0", "-bsp0"]);
        pack(&tool, &args, &input.join(name), &content);
    }
    // Compressed tars: a tar, then gzip/bzip2/xz around it.
    let tar = root.path().join("inner.tar");
    pack(&tool, &["a", "-ttar", "-bso0", "-bsp0"], &tar, &content);
    for (name, kind) in [
        ("gz.tar.gz", "gzip"),
        ("bz.tar.bz2", "bzip2"),
        ("xz.tar.xz", "xz"),
    ] {
        let status = Process::new(&tool)
            .args(["a", &format!("-t{kind}"), "-bso0", "-bsp0"])
            .arg(input.join(name))
            .arg(&tar)
            .status()
            .unwrap();
        assert!(status.success(), "{name}");
    }
    // Damaged: a truncated zip and random bytes named .7z.
    let whole = fs::read(input.join("plain.zip")).unwrap();
    fs::write(input.join("truncated.zip"), &whole[..whole.len() / 2]).unwrap();
    fs::write(input.join("garbage.7z"), vec![0x5au8; 300]).unwrap();
    let rar = rar_exe();
    if let Some(rar) = &rar {
        let hp = format!("-hp{FIXTURE_PASSWORD}");
        for (name, args) in [
            ("rar5.rar", vec!["a", "-r", "-idq"]),
            ("vol.rar", vec!["a", "-r", "-idq", "-v100k"]),
            ("enc-rar.rar", vec!["a", "-r", "-idq", &pw]),
            ("enchead-rar.rar", vec!["a", "-r", "-idq", &hp]),
        ] {
            pack(rar, &args, &input.join(name), &content);
        }
        plain.extend(["rar5", "vol"]);
        assert!(input.join("vol.part2.rar").is_file());
    } else {
        eprintln!("Rar.exe not found: RAR fixtures skipped");
    }
    assert!(input.join("split.7z.002").is_file());
    let output = root.path().join("output");
    fs::create_dir(&output).unwrap();
    let config = Config {
        auto_extract: true,
        sevenzip: tool.clone(),
        ..matrix_config(
            input.clone(),
            output.clone(),
            "".into(),
            false,
            false,
            false,
        )
    };
    let checkpoint = root.path().join("session.json");
    let engine = Engine::with_power(checkpoint.clone(), Box::new(RecordedPower::default()));
    let started = Instant::now();
    engine.commands.send(Command::Plan(config)).unwrap();
    let ready = wait_for(&engine, |s| s.state == BatchState::Ready);
    // Encrypted archives fail at once instead of waiting at a password prompt.
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "{:?}",
        started.elapsed()
    );
    let state = |name: &str| {
        let job = ready
            .archives()
            .find(|j| j.input.file_name().unwrap().to_string_lossy() == name)
            .unwrap_or_else(|| panic!("no archive job for {name}"));
        (job.state.clone(), job.failure)
    };
    for name in [
        "plain.zip",
        "seven.7z",
        "tarball.tar",
        "gz.tar.gz",
        "bz.tar.bz2",
        "xz.tar.xz",
        "女巫.zip",
        "split.7z.001",
    ] {
        assert_eq!(state(name), (JobState::Completed, None), "{name}");
    }
    let mut encrypted = vec!["enc-zip.zip", "enc-7z.7z", "enchead-7z.7z"];
    if rar.is_some() {
        assert_eq!(state("rar5.rar"), (JobState::Completed, None));
        assert_eq!(state("vol.part1.rar"), (JobState::Completed, None));
        encrypted.extend(["enc-rar.rar", "enchead-rar.rar"]);
    }
    for name in &encrypted {
        let (job, failure) = state(name);
        assert!(matches!(job, JobState::Failed(_)), "{name}: {job:?}");
        assert_eq!(failure, Some(ArchiveFailure::PasswordRequired), "{name}");
    }
    for name in ["truncated.zip", "garbage.7z"] {
        assert_eq!(state(name).1, Some(ArchiveFailure::Corrupt), "{name}");
    }
    assert_eq!(
        ready.archives().count(),
        plain.len() + encrypted.len() + 2,
        "one job per archive, volumes included"
    );
    engine.commands.send(Command::Resume).unwrap();
    let finished = wait_for(&engine, |s| s.state == BatchState::Finished);
    assert_eq!(finished.failed(), encrypted.len() + 2);
    drop(engine);
    let mut expected = BTreeMap::new();
    expected.insert("loose.txt".to_owned(), Some("loose".to_owned()));
    for name in &plain {
        expected.insert(name.to_string(), None);
        for relative in files.keys() {
            let mut path = PathBuf::from(name);
            for part in Path::new(relative).parent().unwrap().iter() {
                path.push(part);
                expected.insert(path.to_string_lossy().replace('\\', "/"), None);
            }
            expected.insert(format!("{name}/{relative}"), Some(String::new()));
        }
    }
    let actual: BTreeMap<_, _> = walkdir::WalkDir::new(&output)
        .min_depth(1)
        .into_iter()
        .map(Result::unwrap)
        .map(|e| {
            let relative = e.path().strip_prefix(&output).unwrap();
            let relative = relative.to_string_lossy().replace('\\', "/");
            if e.file_type().is_file() {
                let (_, inner) = relative.split_once('/').unwrap_or(("", &relative));
                if let Some(bytes) = files.get(inner) {
                    assert_eq!(&fs::read(e.path()).unwrap(), bytes, "{relative}");
                    return (relative, Some(String::new()));
                }
                (
                    relative,
                    Some(String::from_utf8(fs::read(e.path()).unwrap()).unwrap()),
                )
            } else {
                (relative, None)
            }
        })
        .collect();
    assert_eq!(actual, expected);
    let mut logged = String::new();
    for file in fs::read_dir(root.path().join("logs")).unwrap() {
        logged.push_str(&fs::read_to_string(file.unwrap().path()).unwrap());
    }
    logged.push_str(&fs::read_to_string(&checkpoint).unwrap());
    assert!(!logged.contains(FIXTURE_PASSWORD));
    assert!(logged.contains("archive_extraction_finished"));
    assert!(logged.contains("archive_volume_consumed"));
}

/// The extraction step itself, bypassing the listing that already catches encryption: each
/// encrypted fixture fails with exit code 2 and a password message within seconds, because
/// of the empty `-p`. A password on stdin (the round-2 seam) extracts it.
#[test]
#[ignore]
fn real_7zip_never_waits_for_a_password_and_takes_one_on_stdin() {
    let root = tempfile::tempdir().unwrap();
    let tool = seven_zip();
    let (content, _) = archive_content(root.path());
    let pw = format!("-p{FIXTURE_PASSWORD}");
    let mut fixtures = vec![
        ("enc.zip", archive::Format::Zip),
        ("enc.7z", archive::Format::SevenZip),
        ("enchead.7z", archive::Format::SevenZip),
    ];
    for (name, args) in [
        ("enc.zip", vec!["a", "-tzip", &pw]),
        ("enc.7z", vec!["a", "-t7z", &pw]),
        ("enchead.7z", vec!["a", "-t7z", &pw, "-mhe=on"]),
    ] {
        let mut args = args;
        args.extend(["-bso0", "-bsp0"]);
        pack(&tool, &args, &root.path().join(name), &content);
    }
    if let Some(rar) = rar_exe() {
        let hp = format!("-hp{FIXTURE_PASSWORD}");
        pack(
            &rar,
            &["a", "-r", "-idq", &pw],
            &root.path().join("enc.rar"),
            &content,
        );
        pack(
            &rar,
            &["a", "-r", "-idq", &hp],
            &root.path().join("enchead.rar"),
            &content,
        );
        fixtures.extend([
            ("enc.rar", archive::Format::Rar),
            ("enchead.rar", archive::Format::Rar),
        ]);
    }
    let run = |name: &str, format, password: Option<&archive::Secret>| {
        let target = root
            .path()
            .join("out")
            .join(format!("{name}-{}", password.is_some()));
        let archive_path = root.path().join(name);
        let extract = archive::Extract {
            archive: &archive_path,
            target: &target,
            format,
            password,
        };
        let started = Instant::now();
        let mut process = archive::SevenZip.extract(&tool, &extract).unwrap();
        while !process.done().unwrap() {
            assert!(started.elapsed() < Duration::from_secs(20), "{name} waits");
            std::thread::sleep(Duration::from_millis(20));
        }
        let code = process.exit_code().unwrap();
        (code, process.output(), started.elapsed(), target)
    };
    let secret = archive::Secret::new(FIXTURE_PASSWORD);
    for (name, format) in fixtures {
        let (code, output, elapsed, _) = run(name, format, None);
        assert_eq!(code, Some(2), "{name}: {output}");
        assert!(elapsed < Duration::from_secs(5), "{name}: {elapsed:?}");
        let failure = archive::classify(code, &output);
        assert_eq!(
            failure.class,
            ArchiveFailure::PasswordRequired,
            "{name}: {output}"
        );
        let (code, output, _, target) = run(name, format, Some(&secret));
        assert_eq!(code, Some(0), "{name}: {output}");
        assert_eq!(
            fs::read(target.join("photo.png")).unwrap(),
            b"not really a png"
        );
        assert!(!output.contains(FIXTURE_PASSWORD));
        // The listing takes the password on stdin too, which opens encrypted headers; with
        // a wrong one those fail there already, as Password required.
        let path = root.path().join(name);
        let listed = archive::SevenZip.list(&tool, &path, Some(&secret)).unwrap();
        assert_eq!(archive::read_listing(&listed).unwrap().files, 3, "{name}");
        let wrong = archive::Secret::new("wrong");
        let listed = archive::SevenZip.list(&tool, &path, Some(&wrong)).unwrap();
        if name.starts_with("enchead") {
            let failure = archive::read_listing(&listed).unwrap_err();
            assert_eq!(failure.class, ArchiveFailure::PasswordRequired, "{name}");
        } else {
            assert!(archive::read_listing(&listed).unwrap().encrypted, "{name}");
        }
    }
}

/// Convert On with an archive holding a real PNG beside a loose one: both become JPEG, and
/// the archive's folder is the first-level parent. Needs 7-Zip.
#[test]
#[ignore]
fn real_7zip_convert_on_extracts_then_converts() {
    let root = tempfile::tempdir().unwrap();
    let tool = seven_zip();
    let content = root.path().join("content");
    fs::create_dir_all(content.join("Trip")).unwrap();
    let input = root.path().join("input");
    fs::create_dir(&input).unwrap();
    for path in [
        content.join("Trip/pic 2.png"),
        content.join("cover.png"),
        input.join("root.png"),
    ] {
        save_image(&path, 64, 32, [0, 0, 255]);
    }
    fs::write(content.join("notes.txt"), b"not media").unwrap();
    pack(
        &tool,
        &["a", "-tzip", "-bso0", "-bsp0"],
        &input.join("相册.zip"),
        &content,
    );
    let output = root.path().join("output");
    fs::create_dir(&output).unwrap();
    let config = Config {
        auto_extract: true,
        sevenzip: tool,
        rename: true,
        ..matrix_config(input, output.clone(), "".into(), true, false, false)
    };
    let engine = Engine::with_power(
        root.path().join("session.json"),
        Box::new(RecordedPower::default()),
    );
    engine.commands.send(Command::Plan(config)).unwrap();
    let ready = wait_for(&engine, |s| s.state == BatchState::Ready);
    assert_eq!(
        ready.jobs.iter().filter(|j| j.kind == Kind::Image).count(),
        3
    );
    engine.commands.send(Command::Resume).unwrap();
    let finished = wait_for(&engine, |s| s.state == BatchState::Finished);
    assert_eq!(finished.failed(), 0, "{finished:?}");
    drop(engine);
    for published in ["root.jpg", "相册/相册 1.jpg", "相册/Trip/pic 2.jpg"] {
        assert_jpeg(&output.join(published), (64, 32));
    }
    assert!(!output.join("相册/notes.txt").exists());
    assert!(!output.join("相册.zip").exists());
}

/// A second fixture password with CJK letters and a space: 7-Zip reads it from stdin as
/// UTF-8 (`-sccUTF-8`). 7-Zip cannot create a ZipCrypto or AES zip with it, so only 7z and
/// rar fixtures use it.
const CJK_PASSWORD: &str = "女巫 pw-2";
/// In no vault: an archive with it fails after every attempt.
const UNKNOWN_PASSWORD: &str = "Not-in-vault-9";

/// Every file below `root` except `skip`, read as bytes, must not contain any of `secrets`
/// (as UTF-8 or as JSON-escaped text).
fn assert_never_written(root: &Path, skip: &[&Path], secrets: &[&str]) {
    let holds = |path: &Path| {
        let bytes = fs::read(path).unwrap();
        secrets.iter().any(|secret| {
            let escaped = serde_json::to_string(secret).unwrap();
            [secret.as_bytes(), escaped.trim_matches('"').as_bytes()]
                .iter()
                .any(|needle| bytes.windows(needle.len()).any(|w| w == *needle))
        })
    };
    // The scan finds them where they are meant to be: the vault file.
    assert!(
        skip.iter().any(|s| s.is_file() && holds(s)),
        "the scan finds nothing"
    );
    let mut checked = Vec::new();
    for entry in walkdir::WalkDir::new(root) {
        let entry = entry.unwrap();
        if !entry.file_type().is_file() || skip.iter().any(|s| entry.path().starts_with(s)) {
            continue;
        }
        assert!(
            !holds(entry.path()),
            "a password is in {}",
            entry.path().display()
        );
        checked.push(entry.into_path());
    }
    // Logs, the checkpoint and its lock at least.
    for written in ["logs", "session.json", "session.lock"] {
        assert!(
            checked.iter().any(|p| p.starts_with(root.join(written))),
            "{written} not checked"
        );
    }
}

/// Every entry below `root` with the bytes of each file, for trees with binary files.
fn bytes_tree(root: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
    walkdir::WalkDir::new(root)
        .min_depth(1)
        .into_iter()
        .map(Result::unwrap)
        .map(|e| {
            let relative = e.path().strip_prefix(root).unwrap();
            let content = e.file_type().is_file().then(|| fs::read(e.path()).unwrap());
            (relative.to_string_lossy().replace('\\', "/"), content)
        })
        .collect()
}

/// Encrypted zip (ZipCrypto and AES), 7z, 7z with encrypted headers, rar and rar with
/// encrypted headers, with the right password second in the vault: each is extracted at
/// attempt 3 (none, the wrong one, the right one). A CJK password third works through stdin
/// too, a password the vault lacks fails with the count, and a damaged zip stops after its
/// first attempt. Then the Convert Off batch publishes every extracted file byte for byte,
/// and no password is in any log, the checkpoint or another file the app wrote.
#[test]
#[ignore]
fn real_7zip_tries_the_vault_passwords_in_order() {
    let root = tempfile::tempdir().unwrap();
    let tool = seven_zip();
    let (content, files) = archive_content(root.path());
    let input = root.path().join("input");
    fs::create_dir(&input).unwrap();
    let pw = format!("-p{FIXTURE_PASSWORD}");
    let cjk = format!("-p{CJK_PASSWORD}");
    let unknown = format!("-p{UNKNOWN_PASSWORD}");
    let mut extracted = vec![
        ("enc-zip.zip", 3),
        ("enc-aes.zip", 3),
        ("enc-7z.7z", 3),
        ("enchead-7z.7z", 3),
        ("cjk-7z.7z", 4),
    ];
    for (name, args) in [
        ("enc-zip.zip", vec!["a", "-tzip", &pw]),
        ("enc-aes.zip", vec!["a", "-tzip", "-mem=AES256", &pw]),
        ("enc-7z.7z", vec!["a", "-t7z", &pw]),
        ("enchead-7z.7z", vec!["a", "-t7z", &pw, "-mhe=on"]),
        ("cjk-7z.7z", vec!["a", "-t7z", &cjk, "-mhe=on"]),
        ("unknown.7z", vec!["a", "-t7z", &unknown, "-mhe=on"]),
        ("plain.zip", vec!["a", "-tzip"]),
    ] {
        let mut args = args;
        args.extend(["-sccUTF-8", "-bso0", "-bsp0"]);
        pack(&tool, &args, &input.join(name), &content);
    }
    let whole = fs::read(input.join("plain.zip")).unwrap();
    fs::write(input.join("truncated.zip"), &whole[..whole.len() / 2]).unwrap();
    if let Some(rar) = rar_exe() {
        let hp = format!("-hp{FIXTURE_PASSWORD}");
        let hp_cjk = format!("-hp{CJK_PASSWORD}");
        for (name, args) in [
            ("enc-rar.rar", vec!["a", "-r", "-idq", &pw]),
            ("enchead-rar.rar", vec!["a", "-r", "-idq", &hp]),
            ("cjk-rar.rar", vec!["a", "-r", "-idq", &hp_cjk]),
        ] {
            pack(&rar, &args, &input.join(name), &content);
        }
        extracted.extend([
            ("enc-rar.rar", 3),
            ("enchead-rar.rar", 3),
            ("cjk-rar.rar", 4),
        ]);
    } else {
        eprintln!("Rar.exe not found: RAR fixtures skipped");
    }
    let output = root.path().join("output");
    fs::create_dir(&output).unwrap();
    let config = Config {
        auto_extract: true,
        sevenzip: tool,
        ..matrix_config(
            input.clone(),
            output.clone(),
            "".into(),
            false,
            false,
            false,
        )
    };
    vault::save(
        &config.vault,
        &["Wrong-pw-1", FIXTURE_PASSWORD, CJK_PASSWORD].map(archive::Secret::new),
    )
    .unwrap();
    let vault_file = config.vault.clone();
    let checkpoint = root.path().join("session.json");
    let engine = Engine::with_power(checkpoint.clone(), Box::new(RecordedPower::default()));
    engine.commands.send(Command::Plan(config)).unwrap();
    let ready = wait_for(&engine, |s| s.state == BatchState::Ready);
    let job = |name: &str| {
        ready
            .archives()
            .find(|j| j.input.file_name().unwrap().to_string_lossy() == name)
            .unwrap_or_else(|| panic!("no archive job for {name}"))
            .clone()
    };
    for (name, attempts) in &extracted {
        let job = job(name);
        assert_eq!(
            (&job.state, job.attempts),
            (&JobState::Completed, *attempts as u32),
            "{name}"
        );
    }
    assert_eq!(job("plain.zip").attempts, 1);
    let unknown = job("unknown.7z");
    assert_eq!(unknown.failure, Some(ArchiveFailure::PasswordRequired));
    assert_eq!(unknown.attempts, 4);
    let JobState::Failed(message) = &unknown.state else {
        panic!("unknown.7z: {:?}", unknown.state)
    };
    assert!(
        message.contains("none of 3 vault passwords worked"),
        "{message}"
    );
    let truncated = job("truncated.zip");
    assert_eq!(
        (truncated.failure, truncated.attempts),
        (Some(ArchiveFailure::Corrupt), 1)
    );
    engine.commands.send(Command::Resume).unwrap();
    let finished = wait_for(&engine, |s| s.state == BatchState::Finished);
    assert_eq!(finished.failed(), 2);
    assert!(!format!("{finished:?}").contains(FIXTURE_PASSWORD));
    drop(engine);
    for (name, _) in &extracted {
        let folder = archive::folder_name(name);
        for (relative, bytes) in &files {
            assert_eq!(
                &fs::read(output.join(&folder).join(relative)).unwrap(),
                bytes,
                "{folder}/{relative}"
            );
        }
    }
    let logs = fs::read_dir(root.path().join("logs")).unwrap().count();
    assert!(logs > 0);
    assert_never_written(
        root.path(),
        &[&vault_file, &input, &content],
        &[
            FIXTURE_PASSWORD,
            CJK_PASSWORD,
            UNKNOWN_PASSWORD,
            "Wrong-pw-1",
        ],
    );
    let saved: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&checkpoint).unwrap()).unwrap();
    assert!(
        saved["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|job| job["attempts"] == 3),
        "attempt counts are checkpointed"
    );
}

/// The whole workflow after Start: a batch finishes with an archive that needs a password
/// the vault lacks; adding it retries nothing by itself; Retry failed and Resume extract it
/// and publish its files into the folder reserved for it, while the files published before
/// stay as they were.
#[test]
#[ignore]
fn real_7zip_retry_failed_after_the_batch_finished_extracts_with_a_new_password() {
    let root = tempfile::tempdir().unwrap();
    let tool = seven_zip();
    let (content, files) = archive_content(root.path());
    let input = root.path().join("input");
    fs::create_dir_all(input.join("Album")).unwrap();
    fs::write(input.join("loose.txt"), b"loose").unwrap();
    fs::write(input.join("Album/a 2.txt"), b"a2").unwrap();
    fs::write(input.join("Album/a 10.txt"), b"a10").unwrap();
    let pw = format!("-p{FIXTURE_PASSWORD}");
    pack(
        &tool,
        &["a", "-t7z", &pw, "-mhe=on", "-bso0", "-bsp0"],
        &input.join("locked.7z"),
        &content,
    );
    pack(
        &tool,
        &["a", "-tzip", "-bso0", "-bsp0"],
        &input.join("open.zip"),
        &content,
    );
    let output = root.path().join("output");
    fs::create_dir(&output).unwrap();
    let config = Config {
        auto_extract: true,
        sevenzip: tool,
        rename: true,
        ..matrix_config(
            input.clone(),
            output.clone(),
            "".into(),
            false,
            false,
            false,
        )
    };
    let vault_file = config.vault.clone();
    let checkpoint = root.path().join("session.json");
    let engine = Engine::with_power(checkpoint.clone(), Box::new(RecordedPower::default()));
    engine.commands.send(Command::Plan(config)).unwrap();
    wait_for(&engine, |s| s.state == BatchState::Ready);
    engine.commands.send(Command::Resume).unwrap();
    let finished = wait_for(&engine, |s| s.state == BatchState::Finished);
    assert_eq!(finished.failed(), 1);
    let before = bytes_tree(&output);
    assert!(before.contains_key("Album/Album 1.txt") && before.contains_key("open/open 1.png"));
    assert!(!output.join("locked").exists());
    // Adding the password changes the vault only.
    assert_eq!(
        vault::add(&vault_file, FIXTURE_PASSWORD).unwrap(),
        vault::Added::Added(1)
    );
    std::thread::sleep(Duration::from_millis(500));
    for event in engine.events.try_iter() {
        if let Event::Snapshot(s) = event {
            assert_eq!(s.state, BatchState::Finished);
            assert_eq!(s.failed(), 1);
        }
    }
    engine.commands.send(Command::RetryFailed).unwrap();
    let paused = wait_for(&engine, |s| s.state == BatchState::Paused);
    assert_eq!(paused.jobs.len(), finished.jobs.len());
    engine.commands.send(Command::Resume).unwrap();
    let done = wait_for(&engine, |s| s.state == BatchState::Finished);
    assert_eq!(done.failed(), 0, "{:?}", done.jobs);
    assert_eq!(done.jobs.len(), finished.jobs.len() + files.len());
    let locked = done
        .archives()
        .find(|j| j.input.ends_with("locked.7z"))
        .unwrap();
    assert_eq!(locked.attempts, 2);
    drop(engine);
    // The earlier outputs are untouched; the new ones fill locked/, renamed per parent.
    let after = bytes_tree(&output);
    for (path, value) in &before {
        assert_eq!(after.get(path), Some(value), "{path}");
    }
    for (relative, bytes) in &files {
        let published = match relative.as_str() {
            "photo.png" => "locked 1.png".to_owned(),
            other => other.to_owned(),
        };
        assert_eq!(
            &fs::read(output.join("locked").join(&published)).unwrap(),
            bytes,
            "{published}"
        );
    }
    assert_never_written(
        root.path(),
        &[&vault_file, &input, &content],
        &[FIXTURE_PASSWORD],
    );
}
