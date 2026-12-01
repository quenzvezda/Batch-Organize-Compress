//! Windows system fonts as fallbacks for scripts egui's bundled fonts lack. Without them,
//! Chinese, Japanese and Korean filenames render as boxes. No font file is bundled.
use anyhow::{Result, anyhow};
use eframe::egui::{self, FontData, FontDefinitions, FontFamily};
use serde_json::{Value, json};
use std::{
    env, fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

/// One face in a font file. A `.ttc` collection holds several, so the index is explicit.
pub struct Face {
    pub name: &'static str,
    pub file: &'static str,
    pub index: u32,
}

/// Alternatives for one set of scripts; only the first face that loads is used, so each
/// script costs one file read (these files are 10–20 MB each).
pub struct Fallback {
    pub scripts: &'static str,
    pub faces: &'static [Face],
}

/// Appended in this order after egui's defaults, so the earlier font wins where scripts
/// overlap (Han). Microsoft YaHei UI covers kana, all of CJK Unified Ideographs and
/// Extension A, so Chinese and Japanese names each render in one font; some kanji take
/// their Chinese glyph variants. Yu Gothic would draw Japanese natively but lacks most
/// simplified characters, splitting Chinese names across two fonts; it is the alternative
/// when YaHei is missing. Malgun Gothic only adds Hangul.
pub const FALLBACKS: &[Fallback] = &[
    Fallback {
        scripts: "Han and kana",
        faces: &[
            Face {
                name: "Microsoft YaHei UI",
                file: "msyh.ttc",
                index: 1,
            },
            Face {
                name: "Yu Gothic UI",
                file: "YuGothM.ttc",
                index: 1,
            },
            Face {
                name: "MS PGothic",
                file: "msgothic.ttc",
                index: 2,
            },
        ],
    },
    Fallback {
        scripts: "Hangul",
        faces: &[Face {
            name: "Malgun Gothic",
            file: "malgun.ttf",
            index: 0,
        }],
    },
];

/// What [`definitions`] loaded and skipped, for one diagnostic record.
pub struct Report {
    folder: Option<PathBuf>,
    loaded: Vec<Value>,
    skipped: Vec<Value>,
    read_ms: u128,
}
impl Report {
    pub fn level(&self) -> &'static str {
        if self.skipped.is_empty() && self.folder.is_some() {
            "INFO"
        } else {
            "WARN"
        }
    }
    pub fn data(&self) -> Value {
        json!({"folder":self.folder,"loaded":self.loaded,"skipped":self.skipped,"read_ms":self.read_ms})
    }
}

/// `%SystemRoot%\Fonts`, else `%WINDIR%\Fonts`; `None` outside Windows.
pub fn system_folder() -> Option<PathBuf> {
    env::var_os("SystemRoot")
        .or_else(|| env::var_os("WINDIR"))
        .map(|root| PathBuf::from(root).join("Fonts"))
}

/// Install the system fallbacks. A missing or unreadable font is skipped and only reported.
pub fn install(ctx: &egui::Context) -> Report {
    let (fonts, report) = definitions(system_folder().as_deref(), FALLBACKS);
    ctx.set_fonts(fonts);
    report
}

/// egui's default fonts with the first loadable face of each fallback appended to both
/// families. Text keeps its current font; only glyphs it lacks fall through.
pub fn definitions(folder: Option<&Path>, fallbacks: &[Fallback]) -> (FontDefinitions, Report) {
    let started = Instant::now();
    let mut fonts = FontDefinitions::default();
    let mut report = Report {
        folder: folder.map(Path::to_path_buf),
        loaded: Vec::new(),
        skipped: Vec::new(),
        read_ms: 0,
    };
    let Some(folder) = folder else {
        return (fonts, report);
    };
    for fallback in fallbacks {
        for face in fallback.faces {
            let path = folder.join(face.file);
            match read(&path, face.index) {
                Ok(bytes) => {
                    let loaded = json!({"name":face.name,"file":face.file,"index":face.index,
                        "bytes":bytes.len(),"scripts":fallback.scripts});
                    report.loaded.push(loaded);
                    // egui keeps fonts for the whole run and copies owned bytes whenever it
                    // rebuilds its glyph atlas; a leaked 'static slice is never copied.
                    let bytes: &'static [u8] = Box::leak(bytes.into_boxed_slice());
                    fonts.font_data.insert(
                        face.name.to_owned(),
                        Arc::new(FontData {
                            index: face.index,
                            ..FontData::from_static(bytes)
                        }),
                    );
                    for family in [FontFamily::Proportional, FontFamily::Monospace] {
                        fonts
                            .families
                            .entry(family)
                            .or_default()
                            .push(face.name.to_owned());
                    }
                    break;
                }
                Err(error) => report
                    .skipped
                    .push(json!({"file":path,"error":format!("{error:#}")})),
            }
        }
    }
    report.read_ms = started.elapsed().as_millis();
    (fonts, report)
}

/// Read once and check that the face parses: egui panics on a font it cannot parse.
fn read(path: &Path, index: u32) -> Result<Vec<u8>> {
    let bytes = fs::read(path)?;
    ab_glyph::FontRef::try_from_slice_and_index(&bytes, index)
        .map_err(|error| anyhow!("face {index}: {error}"))?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn family(fonts: &FontDefinitions, family: FontFamily) -> Vec<String> {
        fonts.families[&family].clone()
    }

    #[test]
    fn fallbacks_follow_the_defaults_and_missing_or_broken_files_are_skipped() {
        let folder = tempfile::tempdir().unwrap();
        let defaults = FontDefinitions::default();
        // Any parseable font works; the bundled Latin font stands in for a system font.
        let valid = defaults.font_data["Ubuntu-Light"].font.to_vec();
        fs::write(folder.path().join("second.ttf"), &valid).unwrap();
        fs::write(folder.path().join("hangul.ttf"), &valid).unwrap();
        fs::write(folder.path().join("broken.ttf"), b"not a font").unwrap();
        const fn face(name: &'static str, file: &'static str) -> Face {
            Face {
                name,
                file,
                index: 0,
            }
        }
        const FIXTURE: [Fallback; 3] = [
            Fallback {
                scripts: "Han",
                faces: &[face("Missing", "missing.ttc"), face("Second", "second.ttf")],
            },
            Fallback {
                scripts: "Broken",
                faces: &[face("Broken", "broken.ttf")],
            },
            Fallback {
                scripts: "Hangul",
                faces: &[face("Hangul", "hangul.ttf")],
            },
        ];
        let (fonts, report) = definitions(Some(folder.path()), &FIXTURE);
        for name in [FontFamily::Proportional, FontFamily::Monospace] {
            let mut expected = family(&defaults, name.clone());
            expected.extend(["Second".to_owned(), "Hangul".to_owned()]);
            assert_eq!(family(&fonts, name), expected);
        }
        assert!(!fonts.font_data.contains_key("Missing"));
        assert!(!fonts.font_data.contains_key("Broken"));
        assert_eq!(fonts.font_data["Second"].index, 0);
        assert_eq!(report.level(), "WARN");
        let data = report.data();
        let skipped: Vec<_> = data["skipped"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["file"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(skipped.len(), 2);
        assert!(skipped[0].ends_with("missing.ttc") && skipped[1].ends_with("broken.ttf"));
        assert_eq!(data["loaded"][0]["name"], "Second");
    }

    #[test]
    fn no_font_folder_keeps_the_defaults() {
        let (fonts, report) = definitions(None, FALLBACKS);
        assert_eq!(fonts, FontDefinitions::default());
        assert_eq!(report.level(), "WARN");
    }

    /// Guards the face indexes against the real files. Skips fonts this machine lacks.
    #[test]
    fn installed_system_fallbacks_parse() {
        let Some(folder) = system_folder().filter(|f| f.is_dir()) else {
            return;
        };
        for face in FALLBACKS.iter().flat_map(|f| f.faces) {
            let path = folder.join(face.file);
            if path.is_file() {
                read(&path, face.index).unwrap();
            }
        }
    }
}
