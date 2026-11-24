//! Restores the source `creation_time` on encoded videos. HandBrakeCLI 1.8.1 has no metadata
//! passthrough and stamps the encode time at format and stream level, so the engine reads
//! the tag from the untouched source with ffprobe and remuxes the staged encode with ffmpeg.
use crate::worker::Conversion;
use anyhow::{Context, Result, ensure};
use std::{
    ffi::OsString,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

/// The external side of metadata restoration. One seam so engine tests never need the real
/// tools and can make each call succeed or fail deterministically.
pub trait Media: Send {
    /// Confirm that `tool` runs and identifies itself as `name` (`ffprobe` or `ffmpeg`).
    fn check(&mut self, tool: &Path, name: &str) -> Result<()>;
    /// ffprobe's JSON for the `creation_time` tags of `path`: format and first video stream.
    fn probe(&mut self, ffprobe: &Path, path: &Path) -> Result<String>;
    /// Start ffmpeg with `remux.args()`.
    fn remux(&mut self, ffmpeg: &Path, remux: &Remux) -> Result<Conversion>;
}

/// One metadata remux: copy the streams of `encoded` into `target` with `creation_time` set.
pub struct Remux<'a> {
    pub encoded: &'a Path,
    pub target: &'a Path,
    pub creation_time: &'a str,
    /// Put the index (`moov`) before the media data, as the preset's web optimization does.
    pub faststart: bool,
}
impl Remux<'_> {
    pub fn args(&self) -> Vec<OsString> {
        // `-map 0` keeps every audio and video track. Data tracks are left out: HandBrake
        // writes chapters as a text track, and the MP4 muxer rebuilds it from the chapter
        // list, so copying it as well would duplicate it. Other metadata is copied by
        // default (`-map_metadata 0`). `-n` refuses to overwrite.
        let mut args: Vec<OsString> =
            ["-hide_banner", "-nostdin", "-loglevel", "error", "-n", "-i"]
                .map(OsString::from)
                .into();
        args.push(self.encoded.into());
        args.extend(["-map", "0", "-map", "-0:d?", "-c", "copy", "-metadata"].map(OsString::from));
        args.push(format!("creation_time={}", self.creation_time).into());
        // Without it the muxer writes `moov` last, undoing a web-optimized encode.
        if self.faststart {
            args.extend(["-movflags", "+faststart"].map(OsString::from));
        }
        args.push(self.target.into());
        args
    }
}

/// Whether the preset asks for a web-optimized MP4: `Optimize` in `PresetList[0]`, or
/// `Mp4HttpOptimize`, its name in presets exported by older HandBrake versions.
pub fn faststart(preset: &Path) -> Result<bool> {
    let json: serde_json::Value = serde_json::from_slice(
        &std::fs::read(preset)
            .with_context(|| format!("Cannot read the preset {}", preset.display()))?,
    )
    .context("Unreadable preset JSON")?;
    let first = &json["PresetList"][0];
    Ok(["Optimize", "Mp4HttpOptimize"]
        .iter()
        .any(|key| first[key].as_bool() == Some(true)))
}

/// Where a `creation_time` was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tag {
    Format,
    VideoStream,
}
impl Tag {
    pub fn name(self) -> &'static str {
        match self {
            Self::Format => "format",
            Self::VideoStream => "video_stream",
        }
    }
}

/// The `creation_time` in ffprobe JSON: the format tag first, then the first video stream.
/// The value is returned exactly as ffprobe printed it. A missing or blank tag is `None`.
pub fn creation_time(probe: &str) -> Result<Option<(String, Tag)>> {
    let json: serde_json::Value =
        serde_json::from_str(probe).context("Unreadable ffprobe output")?;
    let tag = |tags: &serde_json::Value| {
        tags.as_object()?
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case("creation_time"))
            .and_then(|(_, value)| value.as_str())
            .filter(|value| !value.trim().is_empty())
            .map(str::to_owned)
    };
    Ok(tag(&json["format"]["tags"])
        .map(|value| (value, Tag::Format))
        .or_else(|| tag(&json["streams"][0]["tags"]).map(|value| (value, Tag::VideoStream))))
}

/// Whether the remuxed file carries `expected`. MP4 stores whole seconds, so values that
/// parse as RFC 3339 are compared to the second; any other value only has to be present.
pub fn carries(probe: &str, expected: &str) -> Result<()> {
    let found = creation_time(probe)?
        .map(|(value, _)| value)
        .context("The remuxed video has no creation_time")?;
    let second = |value: &str| {
        chrono::DateTime::parse_from_rfc3339(value.trim())
            .ok()
            .map(|time| time.timestamp())
    };
    if let Some(expected_second) = second(expected) {
        ensure!(
            second(&found) == Some(expected_second),
            "The remuxed video has creation_time {found} instead of {expected}"
        );
    }
    Ok(())
}

/// The second staging file the remux writes, beside the encode in the batch workspace.
pub fn remux_path(staging: &Path) -> PathBuf {
    staging.with_extension("remux.mp4")
}

/// Short helper runs (version check, probe) must not hang the engine thread.
const TOOL_TIMEOUT: Duration = Duration::from_secs(60);

/// The real ffprobe and ffmpeg executables.
pub struct Ffmpeg;

impl Media for Ffmpeg {
    fn check(&mut self, tool: &Path, name: &str) -> Result<()> {
        let output = run(Command::new(tool).arg("-version"))?;
        ensure!(
            output.starts_with(&format!("{name} version")),
            "{} does not report an {name} version",
            tool.display()
        );
        Ok(())
    }
    fn probe(&mut self, ffprobe: &Path, path: &Path) -> Result<String> {
        run(Command::new(ffprobe)
            .args(["-v", "error", "-select_streams", "v:0", "-show_entries"])
            .arg("format_tags=creation_time:stream_tags=creation_time")
            .args(["-of", "json"])
            .arg(path))
    }
    fn remux(&mut self, ffmpeg: &Path, remux: &Remux) -> Result<Conversion> {
        Conversion::start(Command::new(ffmpeg).args(remux.args()).stdin(Stdio::null()))
            .with_context(|| format!("Cannot launch {}", ffmpeg.display()))
    }
}

/// Run a short tool invocation and return its stdout. Fails on a non-zero exit, with the
/// stderr text, or when it runs longer than `TOOL_TIMEOUT`.
fn run(command: &mut Command) -> Result<String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // No extra console window.
    }
    let program = command.get_program().to_string_lossy().into_owned();
    let mut child = command
        .spawn()
        .with_context(|| format!("Cannot run {program}"))?;
    let read = |stream: Option<Box<dyn Read + Send>>| {
        thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut stream) = stream {
                let _ = stream.read_to_end(&mut bytes);
            }
            String::from_utf8_lossy(&bytes).into_owned()
        })
    };
    let stdout = read(child.stdout.take().map(|s| Box::new(s) as _));
    let stderr = read(child.stderr.take().map(|s| Box::new(s) as _));
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() > TOOL_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!(
                "{program} did not finish within {}s",
                TOOL_TIMEOUT.as_secs()
            );
        }
        thread::sleep(Duration::from_millis(10));
    };
    let stdout = stdout.join().unwrap_or_default();
    let stderr = stderr.join().unwrap_or_default();
    ensure!(
        status.success(),
        "{program} exited with {status}: {}",
        stderr.trim()
    );
    Ok(stdout)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn format_tag_wins_and_the_video_stream_is_the_fallback() {
        let both = r#"{"streams":[{"tags":{"creation_time":"2020-01-01T00:00:00.000000Z"}}],
            "format":{"tags":{"creation_time":"2021-06-15T08:30:00.000000Z"}}}"#;
        assert_eq!(
            creation_time(both).unwrap(),
            Some(("2021-06-15T08:30:00.000000Z".into(), Tag::Format))
        );
        let stream =
            r#"{"streams":[{"tags":{"CREATION_TIME":"2019-02-03T04:05:06Z"}}],"format":{}}"#;
        assert_eq!(
            creation_time(stream).unwrap(),
            Some(("2019-02-03T04:05:06Z".into(), Tag::VideoStream))
        );
        // Passed through as printed: no reformatting and no time zone conversion.
        let offset = r#"{"format":{"tags":{"creation_time":"2021-06-15 15:30:00+0700"}}}"#;
        assert_eq!(
            creation_time(offset).unwrap().unwrap().0,
            "2021-06-15 15:30:00+0700"
        );
    }
    #[test]
    fn missing_or_blank_tags_are_none_and_bad_json_is_an_error() {
        for probe in [
            r#"{"programs":[],"streams":[],"format":{}}"#,
            r#"{"streams":[{}],"format":{"tags":{"title":"x"}}}"#,
            r#"{"streams":[{"tags":{"creation_time":" "}}],"format":{"tags":{"creation_time":""}}}"#,
            "{}",
        ] {
            assert_eq!(creation_time(probe).unwrap(), None, "{probe}");
        }
        assert!(creation_time("not json").is_err());
    }
    #[test]
    fn remux_check_compares_to_the_second() {
        let probe =
            |value: &str| format!(r#"{{"format":{{"tags":{{"creation_time":"{value}"}}}}}}"#);
        let expected = "2021-06-15T08:30:00.500000Z";
        assert!(carries(&probe("2021-06-15T08:30:00.000000Z"), expected).is_ok());
        assert!(carries(&probe("2026-11-24T12:00:00.000000Z"), expected).is_err());
        assert!(carries("{}", expected).is_err());
        // A value that is not RFC 3339 only has to be present.
        assert!(carries(&probe("2021-06-15T08:30:00.000000Z"), "15 June 2021").is_ok());
    }
    #[test]
    fn faststart_follows_the_preset() {
        let root = tempfile::tempdir().unwrap();
        let preset = root.path().join("preset.json");
        for (json, expected) in [
            (r#"{"PresetList":[{"Optimize":true}]}"#, true),
            (r#"{"PresetList":[{"Mp4HttpOptimize":true}]}"#, true),
            (r#"{"PresetList":[{"Optimize":false}]}"#, false),
            (r#"{"PresetList":[{"PresetName":"x"}]}"#, false),
        ] {
            std::fs::write(&preset, json).unwrap();
            assert_eq!(faststart(&preset).unwrap(), expected, "{json}");
        }
        for bundled in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/config")).unwrap() {
            let path = bundled.unwrap().path();
            if path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .ends_with(".example.json")
                || path.extension().is_none_or(|e| e != "json")
            {
                continue;
            }
            assert!(!faststart(&path).unwrap(), "{}", path.display());
        }
        assert!(faststart(&root.path().join("missing.json")).is_err());
    }
    #[test]
    fn faststart_adds_movflags_only_when_asked() {
        let remux = |faststart| {
            Remux {
                encoded: Path::new("C:/temp/job.mp4"),
                target: Path::new("C:/temp/job.remux.mp4"),
                creation_time: "2021-06-15T08:30:00.000000Z",
                faststart,
            }
            .args()
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
        };
        let on = remux(true);
        let at = on.iter().position(|a| a == "-movflags").unwrap();
        assert_eq!(on[at + 1], "+faststart");
        assert_eq!(on.last().unwrap(), "C:/temp/job.remux.mp4"); // Options precede the output.
        let off = remux(false);
        assert!(
            !off.iter()
                .any(|a| a.contains("movflags") || a.contains("faststart"))
        );
        assert!(off.contains(&"creation_time=2021-06-15T08:30:00.000000Z".to_owned()));
        assert_eq!(off.last().unwrap(), "C:/temp/job.remux.mp4");
    }
    #[test]
    fn remux_target_is_beside_the_encode() {
        assert_eq!(
            remux_path(Path::new("C:/temp/converted/job.mp4")),
            Path::new("C:/temp/converted/job.remux.mp4")
        );
    }
}
