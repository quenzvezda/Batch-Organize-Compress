# Batch Rename and Converter

## Rust migration branch

Open `Batch Mover.exe` directly to launch the native Rust GUI and job engine.
Rebuild after source changes with `start-rust.bat --build`; normal launches do not compile.
See [Rust engine setup, behavior and current scope](docs/rust-engine.md).
`scripts\build-installer.ps1` builds the per-user Windows installer
`target\installer\BatchMover-Setup-<version>.exe` (Inno Setup 6, bundles 7-Zip); see
[Installer](docs/installer.md).
The Python GUI below remains the legacy application while migration continues.

An application for batch organizing, renaming, and converting image and video files.

## ✨ Features

- **File organization** — Group files into a cleaner folder structure
- **File renaming** — Batch rename files following a specific pattern
- **File conversion** — Convert images & videos with adjustable quality and resolution
- **Archive extraction** – Scan Input to list files and archive sets. Use Extract archives to add the extracted folders to Input and move the original volumes to Archived originals. Start the batch manually or enable Start batch after extraction. Encrypted archives can use the password vault.
- **Audio notification** — Play a sound when processing is complete (optional)
- **Auto shutdown** — Automatically shut down the computer after processing (optional)

## 📋 Requirements

- Python 3.12 or higher

## 🚀 Setup

Run the unified setup script **once** — it installs everything:

```batch
install.bat
```

This script will:
1. ✅ Install Python packages (`py7zr`, `rarfile`, `pillow`, etc.)
2. ✅ Copy UnRAR binary (used directly for `.rar` archive extraction)
3. ✅ Download & install HandBrakeCLI (for video encoding)
4. ✅ Download & install FFmpeg (for video processing)
5. ✅ Create the password vault runtime file automatically from `config/archive_passwords.example.json`

**Idempotent:** If you run it multiple times, it will skip already-installed dependencies — safe to re-run.

**No admin rights required.** After running, you may need to **restart your terminal** or the application for PATH changes to take effect.

## 📖 How to Use

1. Launch the application by running `start.bat`
   If startup fails, a copyable error dialog opens and the details are also saved under `logs/`.
2. Select the **Input** (source) and **Output** (destination) folders
3. Set the desired **Quality** and **Resolution** for conversion
4. Check the operations you want to perform: **Re-organize**, **Rename**, **Convert**
5. Click **Start Processing**

### Additional Options

| Option | Description |
|---|---|
| Play Sound When Finish | Play a notification sound after completion |
| Shutdown When Finish | Automatically shut down the PC after completion (configurable delay) |

## 🔧 Troubleshooting

### Verify Setup

If you encounter issues, run the diagnostic verification tool:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass .\verify-setup.ps1
```

This script checks:
- Python installation
- UnRAR binary validity
- PATH environment variables
- Python subprocess detection of tools
- rarfile and optional tools (ffmpeg, HandBrakeCLI)

### Common Issues

| Issue | Solution |
|---|---|
| Dependencies not found after `install.bat` | Restart your terminal or the application |
| `unrar not found - RAR disabled` in app | Run `verify-setup.ps1` to diagnose PATH issues; the app also checks `bin\UnRAR.exe` |
| Startup error dialog appears | Copy the traceback from the dialog and check `logs/startup_error.log` |
| `archive_passwords.json` missing | Start the app once; it auto-creates the runtime vault from `config/archive_passwords.example.json` |
| Python module import error | Run `install.bat` again |
| `HandBrakeCLI` not found | Restart terminal and run `install.bat` again; check internet connection |
| `ffmpeg` / `ffprobe` not found | Same as HandBrakeCLI |
| App closes instantly when starting | Run `verify-setup.ps1` to diagnose environment issues |
| Video conversion fails | Check that the preset JSON file in `config/` is valid |

## 🤝 Contributing

Contributions are always welcome! See [CONTRIBUTING.md](CONTRIBUTING.md) for technical details about the project.
