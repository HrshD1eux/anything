# Anything

Fast, lightweight Windows file search, disk-usage analyzer, and duplicate finder written in Rust — inspired by classic instant NTFS desktop search utilities while adding modern content search, fuzzy matching, folder size analysis, and duplicate verification.

Anything indexes local NTFS volumes directly from the raw `$MFT` and tracks live filesystem changes through the NTFS USN Change Journal, with a `ReadDirectoryChangesW` directory-walk fallback for non-NTFS or user-included folders.

## Features

- **Raw `$MFT` + USN Journal indexing**: Streams NTFS `$MFT` records (supporting 512e/4Kn sector alignment and `$ATTRIBUTE_LIST` extension records) into a compact Structure-of-Arrays (SoA) arena (`sf-core` / `sf-ntfs`) and applies live updates without periodic disk rescans.
- **Query language (`sf-query`)**:
  - Boolean operators: space (`AND`), `|` (`OR`), `!` (`NOT`), and grouping parentheses `(...)`
  - Filters: `ext:`, `size:`, `dm:`, `path:`, `content:`, `fuzzy:` (`nucleo-matcher`), `regex:`, and `*` / `?` wildcards
  - Search toggles: `Case` (`Ctrl+I`), `Path` (`Ctrl+U`), `Word` (`Ctrl+B`), `Regex` (`Ctrl+R`), and `Fuzzy`
- **Built-in & Custom Quick Filters**:
  - Built-in categories (`All`, `Folders`, `Files`, `Documents`, `Images`, `Audio`, `Video`, `Archives`, `Code`)
  - Customizable filter pills (`Excel`, `Word`, `PDF`, `Corel`, plus `+ Custom` to define your own extension or query presets)
- **Built-in Exclude Filters**: Ships with default exclusions for noisy/temporary entries (`!*`, `~$*`, `*.tmp`, `*~1*`, `.git`, `.cargo`, `node_modules`, `target`) plus editable user rules.
- **Accurate Disk Usage Analyzer**:
  - All-Volumes dashboard showing OS-exact **Total Space**, **Used Space (%)**, **Free Space**, **Item counts**, and MFT-indexed file totals across drives
  - Instant drill-down into folder trees without walking directories on disk
- **Two-Stage Duplicate Finder**: Groups candidates by size or `(size, name)` in memory first, and optionally verifies byte-identical content using `BLAKE3` while skipping offline/cloud placeholder files.
- **Responsive Desktop UI (`anything.exe`)**:
  - Virtualized results table (`egui` / `eframe`) capped at top 50,000 hits for instant scrolling, with multi-row selection (`Ctrl+Click` / `Shift+Click`)
  - File-type icons (folders, documents, spreadsheets, presentations, PDF, CorelDRAW `.cdr`, Adobe `.psd`/`.ai`, CAD `.dwg`/`.dxf`, images, audio, video, archives, code, executables)
  - Options (`Ctrl+P`) to configure UI themes (`Light`, `Dark`, `Classic`), global toggle hotkey (`Alt+Space` / `Ctrl+Alt+F` / `Win+Alt+Space`), and custom `--include` folders
  - Export results (`Ctrl+S`) to CSV, EFU, or TXT; Bookmarks (`Ctrl+D`); Keyboard shortcuts help (`F1`); right-click Shell actions / Properties / Delete / Rename / `CF_HDROP` copy & drag-out

## Workspace Crates & Binaries

| Crate | Binary | Role |
|---|---|---|
| `crates/sf-core` | — | SoA `IndexArena` storage, `FileId`, path/name reconstruction, snapshot persistence, OS volume space queries |
| `crates/sf-ntfs` | — | Raw `$MFT` reader, NTFS USN Journal watcher, `ReadDirectoryChangesW` folder watcher |
| `crates/sf-query` | — | Query parser and evaluator (booleans, wildcards, regex, fuzzy, content, disk usage, duplicates) |
| `crates/sf-ipc` | — | Versioned Windows Named Pipe protocol (`\\.\pipe\anything`) with overlapped accept |
| `crates/sf-service` | `anything-service.exe` | Elevated indexing daemon / Windows Service (`AnythingService`) |
| `crates/sf-cli` | `anything-cli.exe` | Command-line search client |
| `crates/sf-ui` | `anything.exe` | Native desktop application |

## Build

Requires a Windows Rust toolchain (`rustup` / `cargo`):

```powershell
cargo build --release --workspace
```

Run the test suite:

```powershell
cargo test --workspace
```

Create platform setup bundles locally:

```powershell
# Windows (portable .zip + Inno Setup .exe installer when ISCC.exe is installed)
.\scripts\package-windows.ps1
```

```bash
# macOS (.app + .dmg + .pkg)
./scripts/package-macos.sh

# Linux (.deb + .tar.gz with install.sh)
./scripts/package-linux.sh
```

## CI/CD & Automatic Versioning

- **Continuous Integration** (`.github/workflows/ci.yml`): Validates builds and workspace tests across `windows-latest`, `macos-latest`, and `ubuntu-latest`.
- **Automated Releases** (`.github/workflows/release.yml`): Automatically bumps the workspace SemVer (`patch`, `minor` for `feat:` commits, or `major` for `BREAKING CHANGE` / `!:` commits) via `scripts/bump-version.py`, tags `vX.Y.Z`, builds native Windows (`.exe` setup & `.zip`), macOS (`.dmg` & `.pkg`), and Linux (`.deb` & `.tar.gz`) setup packages, generates `SHA256SUMS.txt`, and publishes a GitHub Release.

## Running

1. Start the indexing service as Administrator (for raw `$MFT` + USN access):

```powershell
.\target\release\anything-service.exe --console
```

Or install and start it as a Windows Service (`AnythingService`):

```powershell
.\target\release\anything-service.exe --install
```

2. Launch the desktop application:

```powershell
.\target\release\anything.exe
```

For unprivileged folder-walk mode without the service:

```powershell
.\target\release\anything.exe --walk "C:\Path\To\Folder"
```

3. Query from the CLI:

```powershell
.\target\release\anything-cli.exe "ext:rs sf-query"
```

## Configuration & Data Paths

- **UI config** (bookmarks, excludes, custom filters, hotkey, theme): `%LOCALAPPDATA%\Anything\config.ini`
- **Index snapshot**: `%LOCALAPPDATA%\Anything\index.bin` (or `C:\ProgramData\Anything\index.bin` when running under LocalSystem)
- **Named Pipe**: `\\.\pipe\anything`
