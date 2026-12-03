# Installer

`scripts\build-installer.ps1` packages Batch Mover for Windows x64 using
`installer\BatchMover.iss` and Inno Setup 6. It builds a per-user installer and
a portable ZIP containing the app, presets, and 7-Zip. Installation requires
no administrator rights.

## Build

Requirements on the build machine:

- Rust with the MSVC toolchain (as for `start-rust.bat --build`).
- Inno Setup 6 (tested with 6.7.3; the per-user install in `%LOCALAPPDATA%\Programs\Inno Setup 6`
  is found, as are Program Files and PATH).
- 7-Zip x64 (tested with 26.06), by default from `C:\Program Files\7-Zip`.

```powershell
pwsh -NoProfile -File scripts\build-installer.ps1
# options: -SevenZipDir <folder>  -Iscc <path to ISCC.exe>  -SkipBuild  -NoPortable
```

The script:

1. Checks its inputs first and stops with a clear message when ISCC, `7z.exe`, `7z.dll` or
   7-Zip's `License.txt` is missing, or when `7z.exe`/`7z.dll` is not x64.
2. Reads the version from `Cargo.toml` through `cargo metadata` (the only place the version is
   written) and runs `cargo build --release --locked --bin batch-mover`. It does not touch the
   root `Batch Mover.exe` that `start-rust.bat --build` writes.
3. Recreates `target\installer\stage\` with exactly the shipped files (below). Every preset must
   parse as JSON, the default preset must be there, and the build fails if any
   `archive_passwords*` file reaches the stage folder.
4. Draws `target\installer\wizard-image.png` (the welcome/finished panel: the app icon on its
   tile colour `#2E3135`) from `assets\logo\icon\png\batch-mover-256.png`.
5. Runs ISCC with the version, stage folder, icon and images as `/D` defines, then zips the stage
   folder, and prints each output's path, size and SHA-256.

Outputs, all under the ignored `target\`:

| File | What |
| --- | --- |
| `target\installer\BatchMover-Setup-<version>.exe` | the installer |
| `target\installer\BatchMover-<version>-portable.zip` | the same files without an installer (`-NoPortable` skips it) |
| `target\installer\stage\` | the staged files |

`installer\` holds the installer sources: the Inno script and `THIRD-PARTY-NOTICES.txt`. They are
kept apart from `scripts\`, which holds runnable PowerShell helpers, so the script that builds
and the definition of what is built stay separate.

## What is shipped

| Installed file | Source |
| --- | --- |
| `Batch Mover.exe` | `target\release\batch-mover.exe` (icon, product name and version embedded by `build.rs`) |
| `config\*.json` | the presets in `config\` (today `NVEC-28`, `NVEC-35`, `NVENC 1080p30 35Q` — the default — and `NVEnc-720p30-35`); `archive_passwords*.json` is excluded |
| `bin\7z.exe`, `bin\7z.dll` | the 7-Zip x64 folder given by `-SevenZipDir`; found by the app before a system 7-Zip (source "bundled") |
| `bin\7-Zip-License.txt` | 7-Zip's `License.txt` (GNU LGPL, BSD 3-clause and 2-clause texts, unRAR restriction) |
| `LICENSE.txt` | Batch Mover's [Apache 2.0 license](../LICENSE), also shown in the setup wizard |
| `THIRD-PARTY-NOTICES.txt` | `installer\THIRD-PARTY-NOTICES.txt`: 7-Zip (licenses, source location, the unRAR restriction quoted) and HandBrakeCLI (GPL, downloaded at first run, not bundled) |
| `unins000.exe`, `unins000.dat` | written by Inno Setup |

The first-run setup downloads HandBrakeCLI into `%LOCALAPPDATA%\BatchMover\tools`
when requested. The completion sound and empty vault template are embedded.
The build excludes all external vault files.

Settings, checkpoints, logs, the default vault, and downloaded tools are stored
in `%LOCALAPPDATA%\BatchMover`. See
[rust-engine.md](rust-engine.md#data-locations).

## Installer settings

| Setting | Value |
| --- | --- |
| `AppId` | `{F30A3D93-D446-41A7-8589-B9C70111610B}` — **never change it**. Windows and later installers find the installed copy by it (upgrade in place, the uninstall entry); a new id would install a second copy beside the first. |
| Name, publisher | `Batch Mover`, `Rama`; publisher and support URL: the GitHub repository |
| Version | from `Cargo.toml`; the numeric part (without `-beta…`) also goes into the setup's version resource |
| Privileges | `PrivilegesRequired=lowest`: per-user, no UAC prompt |
| Folder | `{autopf}\Batch Mover`, i.e. `%LOCALAPPDATA%\Programs\Batch Mover`; the folder page shows on a first install and is skipped on an upgrade, which reuses the previous folder |
| Shortcuts | Start menu `Batch Mover` (always; no Start menu folder page); desktop shortcut as an optional task, unchecked by default |
| Architecture | `ArchitecturesAllowed=x64compatible`, `ArchitecturesInstallIn64BitMode=x64compatible` (x64 and Windows 11 on Arm through emulation); Windows 10 or later |
| Wizard | `WizardStyle=modern`, welcome page on, the app icon as setup icon, page header image and welcome panel; finished page with **Launch Batch Mover** (checked) |
| Uninstall entry | display name `Batch Mover`, the app exe as its icon |
| Compression | LZMA2 max, solid |

**Running app.** Setup and uninstall first ask a running Batch Mover from this install folder to
close: they find its window (winit class `Window Class`, title `Batch Mover`), check that the
process runs `{app}\Batch Mover.exe`, post `WM_CLOSE` and wait up to 20 s. The app treats that
like its close button: settings are flushed and the engine shuts down with the queue
checkpointed (a scheduled shutdown still asks first). Copies started from elsewhere, such as a
development build, are left alone. If the app is still running, Setup falls back to the Restart
Manager (`CloseApplications=yes`): the wizard lists the app and lets the user close it; a silent
install stops with exit code 5 instead of replacing files in use. Uninstall shows "Batch Mover is
still running. Close it, then uninstall again." and stops (this path was not exercised in the tests). The Restart Manager alone cannot close
the app (tested: its end-session messages do not end it), and `force` is not used, so a running
batch is never killed.

**Upgrade.** Installing a newer (or the same) version over an existing install replaces the files
in place in the same folder and keeps `%LOCALAPPDATA%\BatchMover` as it is. Files the user added to
the install folder, for example an extra preset in `config\`, are kept.

## Uninstall

The uninstaller removes the installed files, the shortcuts and the uninstall entry. The data
folder `%LOCALAPPDATA%\BatchMover` (settings, the queue checkpoint, logs, the default password
vault, the downloaded HandBrakeCLI) is kept by default:

- Interactive uninstall asks "Also delete your settings, password vault, logs and downloaded
  tools?" with the folder path; **No** is the default button.
- A silent uninstall (`/SILENT`, `/VERYSILENT`) keeps the folder.
- `/DELETEDATA` on the uninstaller's command line deletes it without asking (also when silent):
  `unins000.exe /VERYSILENT /DELETEDATA`.

The folder is resolved like the app does it, from the `LOCALAPPDATA` environment variable (the
shell's Local AppData folder only if that is empty). Only that folder is deleted. Output folders,
a vault chosen elsewhere under Advanced, and any `.batch-mover-temp` workspace next to a
destination are never touched.

## Command line

The standard Inno Setup switches apply, for example a silent per-user install:

```powershell
BatchMover-Setup-0.1.0.exe /VERYSILENT /SUPPRESSMSGBOXES /NORESTART
```

`/DIR="<folder>"` chooses the folder, `/NOICONS` skips the Start menu shortcut (`AllowNoIcons=yes`
makes Inno honour it although the Start menu page is hidden), `/MERGETASKS="desktopicon"` adds the
desktop shortcut, `/LOG="<file>"` writes a setup log. A silent install does not launch the app.

**Sandboxed test install** (what the verification below used; nothing lands in the real profile
except the uninstall entry while installed):

```powershell
$env:LOCALAPPDATA = "<temp>\localappdata"; $env:APPDATA = "<temp>\appdata"
.\BatchMover-Setup-0.1.0.exe /CURRENTUSER /VERYSILENT /SUPPRESSMSGBOXES /NOICONS /NORESTART `
    /MERGETASKS="!desktopicon" /DIR="<temp>\app" /LOG="<temp>\install.log"
& "<temp>\app\Batch Mover.exe"      # data goes to <temp>\localappdata\BatchMover
& "<temp>\app\unins000.exe" /VERYSILENT /SUPPRESSMSGBOXES /NORESTART [/DELETEDATA]
```

`/CURRENTUSER` is accepted but has no effect here: the installer is per-user only. Inno writes
the uninstall entry `HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\{F30A3D93-D446-41A7-8589-B9C70111610B}_is1`
(values `DisplayName`, `DisplayVersion`, `Publisher`, `DisplayIcon`, `InstallLocation`,
`UninstallString`, `QuietUninstallString`, `URLInfoAbout`, `HelpLink`, `EstimatedSize`,
`InstallDate`, version numbers and `Inno Setup: …` bookkeeping such as the app path, the user and
the deselected tasks). It is the only registry key the installer creates; the uninstaller
removes it. `/DIR` does not isolate it.

## Portable zip

`BatchMover-<version>-portable.zip` holds the stage folder: unzip anywhere and run
`Batch Mover.exe`. It is not fully portable: like the installed app it keeps settings, logs, the
vault and the downloaded HandBrakeCLI in `%LOCALAPPDATA%\BatchMover`, never beside itself. It has
no shortcuts, no uninstall entry and no running-app handling.

## Releasing

**Bump the version.** Change `version` in `Cargo.toml` (the only place), build once so
`Cargo.lock` follows, and run the build script. The exe's version resource (from `build.rs`), the
installer's `AppVersion`, the file names and the uninstall entry all take it from there. Keep the
`AppId`.

**Bump the bundled 7-Zip.** Install the new 7-Zip x64 (or unpack it somewhere and pass
`-SevenZipDir`), rebuild, and check that `THIRD-PARTY-NOTICES.txt` still matches the license list at
the top of the new `License.txt`. Use **Extract archives** with a disposable fixture to verify
the bundled tool.

**Bump the pinned HandBrakeCLI.** HandBrakeCLI is not in the installer; the pin lives in
`src/tools.rs` (`HANDBRAKE_X64`, `HANDBRAKE_ARM64`). Take the newest stable release from
`gh api repos/HandBrake/HandBrake/releases/latest`, copy each asset's SHA-256 from
<https://handbrake.fr/checksums.php> and compare it with GitHub's asset digest, set `version`,
`file`, `url`, `sha256` and `size`, then run the real-HandBrakeCLI tests. The full procedure is in
[migration notes](history/porting-milestones.md). Rebuild the installer
to compile the updated pin into the executable.

Tag the verified source as `v<version>` and push the tag: GitHub builds and publishes the
release, see [Release on GitHub](#release-on-github). The dependency notices described under
[Open points](#open-points) are still incomplete for the binaries it attaches.

## Release on GitHub

`.github/workflows/release.yml` (**Release**) turns a pushed tag `vX.Y.Z` into a GitHub release
with the installer, the portable ZIP and their checksums.

1. **Bump commit.** One commit, `chore: bump version to X.Y.Z`, sets `version` in `Cargo.toml`
   and the matching `Cargo.lock` entry, renames `## Unreleased` in `CHANGELOG.md` to
   `## [X.Y.Z](https://github.com/quenzvezda/Batch-Organize-Compress/releases/tag/vX.Y.Z) — <date>`,
   and moves the shipped items out of `docs/roadmap.md`.
2. **Tag and push.** Tag that commit and push the tag: `git tag vX.Y.Z` then
   `git push origin vX.Y.Z`.

The workflow runs on `windows-2025`, which ships Inno Setup 6 (ISCC on `PATH`) and 7-Zip x64 in
`C:\Program Files\7-Zip`, so `build-installer.ps1` runs with its defaults. In order, it:

1. checks that the tag is `v` plus the `Cargo.toml` version (`scripts\release-assets.ps1 -Action check`);
2. takes the release notes from `CHANGELOG.md`: the body of the section whose heading starts with
   `## [X.Y.Z]`, up to the next `## ` heading (`-Action notes`, written to
   `target\installer\notes.md`). The run fails if that section is missing or empty, so the
   heading must exist for the version before the tag is pushed;
3. runs the same checks as CI: `cargo fmt`, clippy, the Rust tests and the script tests;
4. runs `scripts\build-installer.ps1` (release build, installer, portable ZIP);
5. writes `target\installer\SHA256SUMS.txt` in `sha256sum` format (`<hash>  <file>`,
   `-Action sums`);
6. publishes the release *Batch Mover vX.Y.Z* with those notes and three files:
   `BatchMover-Setup-X.Y.Z.exe`, `BatchMover-X.Y.Z-portable.zip` and `SHA256SUMS.txt`. A version
   with a suffix such as `-beta.1` is marked as a pre-release.

A user can check a download with `Get-FileHash <file> -Algorithm SHA256` or `sha256sum -c
SHA256SUMS.txt`.

**Re-run for an existing tag.** Run **Release** from the Actions tab (*Run workflow*, on `main`)
with the tag, for example `v0.2.4`. It checks out that tag and builds it the same way; the release
helper comes from the branch the workflow runs from, so a tag that predates it works too. If the
release already exists, its notes are kept and the three files are uploaded again
(`gh release upload --clobber`). Runs for the same tag wait for each other.

The release job alone gets `contents: write`; it uses the workflow's `GITHUB_TOKEN`. The scripts
run locally too, after a build:

```powershell
pwsh -NoProfile -File scripts\release-assets.ps1 -Tag v0.2.4 -Action check   # or notes, sums
```

## SmartScreen and code signing

Neither the exe nor the installer is signed. Windows therefore shows "Windows protected your PC"
(SmartScreen, for a downloaded file without reputation) with **More info → Run anyway**, and the
publisher appears as "Unknown publisher". The per-user install shows no UAC prompt, so that
dialog is the only warning.

To sign later:

1. Get a code-signing certificate: an OV or EV certificate from a CA (on a hardware token or a
   cloud HSM), or Azure Trusted Signing. An EV certificate, or a certificate that has built up
   reputation, removes the SmartScreen warning; a new OV certificate removes only "Unknown
   publisher" at first.
2. Sign `target\release\batch-mover.exe` before it is staged (`signtool sign /fd SHA256 /tr
   <timestamp URL> /td SHA256 …`), so the installed app and the portable zip are signed.
3. Let Inno sign the setup and its uninstaller: define a sign tool in Inno (`ISCC
   "/Ssigntool=signtool.exe sign /fd SHA256 /tr <timestamp URL> /td SHA256 $f"`) and add
   `SignTool=signtool` to `[Setup]`; `SignedUninstaller` defaults to yes.
4. Always timestamp, so signatures stay valid after the certificate expires.

## Open points

- **arm64.** The app and installer are x64 only; Windows 11 on Arm runs them under emulation. A
  native build needs an `aarch64-pc-windows-msvc` exe, the arm64 7-Zip, `arm64` in
  `ArchitecturesAllowed`/`ArchitecturesInstallIn64BitMode` (or a second installer), and the
  ARM64 HandBrakeCLI pin, which exists but is untested.
- **Auto-update.** None: a new version is installed by running its installer over the old one.
- **Rust crate licenses.** The exe statically links open-source crates (MIT, Apache-2.0 and similar)
  and egui's bundled fonts; `THIRD-PARTY-NOTICES.txt` does not list them yet. A generated list
  (for example with `cargo about`) should be added before a public release.

## Verification (2026-11-29, Inno Setup 6.7.3, 7-Zip 26.06)

All installs went to a temporary folder with `/DIR`, `/NOICONS` and `/MERGETASKS="!desktopicon"`,
with `LOCALAPPDATA` and `APPDATA` pointing to temporary folders:

- Silent install: exit 0, the files in the table above, no shortcuts, one new registry key (the
  uninstall entry).
- The installed exe started twice from its folder with a deny-write ACL on it (write data, append,
  attributes, delete): first-run setup opened, 7-Zip 26.06 was **Ready · bundled with Batch Mover**
  from `<app>\bin\7z.exe` (log `tool_status` source `bundled`), `app_locations` reported
  `development: false`, the folder fields started empty, and the install folder's snapshot (sizes,
  times, SHA-256) was identical afterwards. The data folder held `settings.json`, the lock and the
  logs.
- Installing again while the app ran: the app closed through `WM_CLOSE` (exit 0, `shutdown` in its
  log), the files were replaced in place, the data folder was kept.
- Uninstall: silent without `/DELETEDATA` and interactive answering No kept the data folder; silent
  with `/DELETEDATA` and interactive answering Yes deleted it. Each removed the install folder and
  the uninstall entry; the uninstall registry keys and the top-level `HKCU\Software` keys matched the
  state before the first install.
- The wizard was opened, its pages captured up to **Ready to Install**, and cancelled: nothing was
  installed.
