# Anything

Fast, open-source desktop file search, disk-usage analyzer, and duplicate finder written in Rust — inspired by classic instant NTFS desktop search utilities while adding integrated folder size analysis, content search, fuzzy matching, and `BLAKE3` duplicate verification.

**[Website & Direct Downloads](https://hrshd1eux.github.io/anything/)** · **[Privacy Policy](https://hrshd1eux.github.io/anything/privacy.html)** · **[Terms](https://hrshd1eux.github.io/anything/terms.html)** · **[Contributing](CONTRIBUTING.md)** · **[GPLv3 License](LICENSE)** · **Contact: [hrshd1eux@proton.me](mailto:hrshd1eux@proton.me)**

---

## Screenshots

### Instant Search & Details Preview (Light Theme)
![Anything Search Light Theme](docs/assets/search-light.png)

### Disk Usage Analyzer
![Anything Disk Usage Analyzer](docs/assets/disk-usage.png)

### Two-Stage Duplicate Finder
![Anything Duplicate Finder](docs/assets/duplicates.png)

### Dark Theme & Live Text/Code Inspection
![Anything Search Dark Theme](docs/assets/search-dark.png)

---

## Measured Speed & Honest Comparison

All timings below were directly measured on Windows 11 hardware (`A:`, `C:`, `F:`, `H:` — **6,019,032 total indexed filesystem objects**; and a **28,385-entry** benchmark directory in `C:\Windows\System32`):

### 1. Indexing & Query Measurements

| Workload | Scope | Measured Result | Notes |
|---|---|---|---|
| **Raw `$MFT` cold index (NTFS)** | 4 NTFS drives (`6,019,032` objects) | **19.74 s total** | `A:` 15.6k (62 ms), `F:` 10.6k (49 ms), `H:` 1.93M (4,022 ms), `C:` 4.06M (15,606 ms) |
| **Broad 4.3M-hit daemon query** | `6,021,094` indexed objects | **190.87 ms** | Returning top 50,000 sorted rows over IPC (`ANY2`) |
| **Selective directory walk + index** | `28,385` files (`System32`) | **1,817 ms** scan (`2.2 MB` RAM) | One-time cold `stat` walk in standalone `--walk` mode |
| **In-memory queries after index** | `28,385` objects | **0.73 – 5.01 ms** | `size:>10mb`: `0.73 ms`, `notepad`: `1.16 ms`, `ext:exe;dll`: `2.74 ms`, multi-term UI: `5.01 ms` |
| **PowerShell `Get-ChildItem -Recurse`** | `28,385` files (`System32`, warm FS cache) | **580.8 ms** | Unindexed traversal per query (must re-walk disk every run) |
| **Duplicate grouping (28k items)** | `Size + Name` mode | **6.56 ms** (`500` groups) | In-memory grouping; optional `BLAKE3` pass hashes only size-matched files |

### 2. Ruthless Engineering Trade-Offs (No Sugarcoating)

| Area | Anything (Rust) | Classic C/Win32 NTFS Utilities | Practical Caveat |
|---|---|---|---|
| **Cold NTFS `$MFT` scan** | ~19.7 s for 6.0M objects | ~5–12 s on equivalent drives | Single-pass streaming `$MFT` in Rust is fast, though slightly behind hand-tuned C assembly/Win32 buffers |
| **Memory footprint (~6M items)** | **~550–750 MB RAM** | ~250–350 MB RAM | SoA arena keeps original UTF-8 + lowercased names + adjacency tables for fast queries and Disk Usage |
| **Incremental live updates** | Windows USN Journal + `ReadDirectoryChangesW` | Windows USN Journal | macOS and Linux builds currently perform directory walks without `FSEvents` / `fanotify` live watchers yet |
| **Built-in analysis tools** | Disk Usage (OS `Total/Used/Free` + folder tree), `BLAKE3` dupes, `content:` | Focuses purely on name/property indexing | Built to replace external tree-size and dupe tools inside one desktop binary |
| **Packaging & SmartScreen** | Open-source MIT builds + Inno Setup `.exe` / `.dmg` / `.pkg` / `.deb` | Signed proprietary installers | Release binaries are currently unsigned (Windows SmartScreen / macOS Gatekeeper prompts apply until signed) |

---

## Features

- **Raw `$MFT` + USN Journal indexing (Windows)**: Streams NTFS `$MFT` records (supporting 512e/4Kn sector alignment, `$ATTRIBUTE_LIST` extension records, and WOF compression) into a Structure-of-Arrays (SoA) arena (`sf-core` / `sf-ntfs`) and applies live journal deltas without periodic rescans.
- **Expressive Query Language**:
  - Boolean logic: space (`AND`), `|` (`OR`), `!` (`NOT`), parentheses `(...)`
  - Filters: `ext:`, `size:`, `dm:`, `path:`, `content:`, `fuzzy:` (`nucleo-matcher`), `regex:`, `*` / `?` wildcards
  - Mode pills & shortcuts: `Case` (`Ctrl+I`), `Path` (`Ctrl+U`), `Word` (`Ctrl+B`), `Regex` (`Ctrl+R`), `Fuzzy`
- **Quick & Custom Filters**:
  - Built-in categories (`All`, `Folders`, `Files`, `Documents`, `Images`, `Audio`, `Video`, `Archives`, `Code`)
  - Customizable extension/query pills (`Excel`, `Word`, `PDF`, `Corel`, `+ Custom`)
- **Exclude Rules**: Pre-configured noise exclusions (`!*`, `~$*`, `*.tmp`, `*~1*`, `.git`, `.cargo`, `node_modules`, `target`) plus editable user rules.
- **Accurate Disk Usage Analyzer**: Shows OS-exact **Total Space**, **Used Space (%)**, **Free Space**, **Item counts**, and indexed folder sizes with instant drill-down.
- **Two-Stage Duplicate Finder**: Groups candidates by size or `(size, name)` in memory first, then optionally verifies byte identity with `BLAKE3` while skipping cloud placeholders.
- **Desktop UX (`anything`)**:
  - Virtualized results table (top 50,000 sorted matches) with multi-row selection (`Ctrl+Click` / `Shift+Click`)
  - File-type badge icons (`pdf`, `xlsx`, `docx`, `cdr`, `psd`, `ai`, code, archives, media, executables)
  - Themes (`Light`, `Dark`, `Classic`), configurable global hotkey (`Alt+Space`), bookmarks (`Ctrl+D`), export (`CSV` / `EFU` / `TXT`), and keyboard shortcuts reference (`F1`).

---

## Installation & Free CLI Installers

Use the **in-page OS download selector** on **[hrshd1eux.github.io/anything](https://hrshd1eux.github.io/anything/)** (select Windows, macOS, or Linux for direct downloads without redirection), or install from your terminal:

### Free Direct CLI Installers (Work Immediately)

- **Windows (PowerShell — downloads portable release, verifies SHA-256, adds to user `PATH`):**
  ```powershell
  irm https://hrshd1eux.github.io/anything/install.ps1 | iex
  ```
- **Windows (Scoop — free bucket hosted directly in this repo):**
  ```powershell
  scoop bucket add anything https://github.com/HrshD1eux/anything
  scoop install anything
  ```
- **macOS & Linux (`curl | bash` — verifies SHA-256 and installs to `~/.local/bin`):**
  ```bash
  curl -fsSL https://hrshd1eux.github.io/anything/install.sh | bash
  ```
- **macOS (Homebrew Cask — free tap hosted directly in this repo):**
  ```bash
  brew tap hrshd1eux/anything https://github.com/HrshD1eux/anything
  brew install --cask anything
  ```
- **Cargo (Build from Git on any OS):**
  ```bash
  cargo install --git https://github.com/HrshD1eux/anything sf-ui sf-service sf-cli
  ```
- **Winget (`microsoft/winget-pkgs`):** Ready-to-submit manifests live under `packaging/winget/HrshD1eux.Anything/` (`HrshD1eux.Anything`). `winget install HrshD1eux.Anything` becomes live once submitted via PR (`wingetcreate submit packaging/winget/HrshD1eux.Anything/`); locally you can run `winget install -m packaging/winget/HrshD1eux.Anything/` when local manifests are enabled.

### Manual Packages & Verification

| Platform | Installer / Package | Portable Archive |
|---|---|---|
| **Windows (x64)** | `Anything-<ver>-win64-setup.exe` | `Anything-<ver>-win64-portable.zip` |
| **macOS** | `Anything-<ver>-macos-<arch>.dmg` / `.pkg` | `Anything-<ver>-macos-<arch>-portable.tar.gz` / `.zip` |
| **Linux** | `anything_<ver>_amd64.deb` | `anything-<ver>-linux-x86_64.tar.gz` |

Verify release checksums using the attached signature and repository public key (`packaging/signing-pub.pem`):

```bash
sha256sum -c SHA256SUMS.txt
openssl dgst -sha256 -verify signing-pub.pem -signature SHA256SUMS.txt.sig SHA256SUMS.txt
```

> **App ID:** `com.hrshd1eux.anything`. Windows releases and release manifests are signed via repository CI secrets (`WINDOWS_CERT_PFX_BASE64`, `RELEASE_SIGNING_KEY_PEM`). Because the Windows code-signing certificate is self-issued (not yet CA-backed OV/EV), Windows SmartScreen and macOS Gatekeeper may still warn until a commercial CA / Apple Developer ID certificate is substituted into those secrets.

### Building from Source

```powershell
cargo test --workspace
cargo build --release --workspace
```

**Windows (Service + UI for raw `$MFT` indexing):**

```powershell
# Run as Administrator:
.\target\release\anything-service.exe --install
# Launch UI (as regular user):
.\target\release\anything.exe
```

**Standalone / Unprivileged Directory Walk (Windows, macOS, Linux):**

```bash
./target/release/anything --walk /path/to/folder
./target/release/anything-cli --walk /path/to/folder "ext:rs sf-query"
```

---

## Contributing, Legal & License

Contributions are welcome — see [CONTRIBUTING.md](CONTRIBUTING.md) for engineering invariants, testing commands, and release conventions.

- **License:** [GNU General Public License v3.0 (GPL-3.0)](LICENSE)
- **Copyright:** Copyright © 2026 HrshD1eux. All rights reserved.
- **Privacy Policy & Terms:** [Privacy Policy](https://hrshd1eux.github.io/anything/privacy.html) · [Terms of Use](https://hrshd1eux.github.io/anything/terms.html) · [Legal & Signing Notices](https://hrshd1eux.github.io/anything/legal.html)
- **Contact:** [hrshd1eux@proton.me](mailto:hrshd1eux@proton.me)
