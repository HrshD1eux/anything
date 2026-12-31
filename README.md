# Anything

[![Listed on Rustyard](https://rustyard.store/badge.svg)](https://rustyard.store/apps/anything/) [![UI Languages: 17 Bundled](https://img.shields.io/badge/UI_Languages-17_Bundled-16a34a)](#translations) [![Translate UI](https://img.shields.io/badge/Translate_UI-Web_Editor-2563eb)](https://hrshd1eux.github.io/anything/translate.html) [![Translation status](https://hosted.weblate.org/widget/anything/desktop-ui/svg-badge.svg)](https://hosted.weblate.org/engage/anything/)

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
| **Cold NTFS `$MFT` scan** | **Parallel `$MFT` chunk parsing** (`rayon` + 4 MB sequential reads; earlier single-thread baseline was 19.7 s for 6.0M objects) | ~5–12 s on equivalent drives | Multi-core USA fixup & UTF-16 decoding cut CPU bottleneck; remaining floor is physical NVMe/AHCI read throughput |
| **Memory footprint (~6M items)** | **~345 MB at 6M NTFS objects** (`60.27 B/entry` measured on 50k items after `shrink_to_fit()` with paged `FrnTable`, 32-bit clamped sizes/timestamps + sparse >4 GiB overrides) | ~250–350 MB RAM | Eliminates per-entry 64-bit size/timestamp bloat and heavyweight hash-map buckets while retaining parent/sibling trees for O(1) Disk Usage drill-down |
| **Incremental live updates** | Windows USN + `ReadDirectoryChangesW`; **macOS `FSEvents` + Linux `inotify` (`notify`)**; **`O(depth)` incremental Disk Usage deltas**; **scoped trigram content index** | Windows USN Journal | Network SMB/NFS shares still require manual/periodic resyncs; OS kernel watches cover local filesystems cleanly |
| **Built-in analysis & TUI tools** | GUI + **`anything-cli --du` terminal TUI + `ncdu` JSON v1 `-o`/`-f`** (`ncdu` replacement), **perceptual `dHash` image similarity** + **`Audio Tags` (`ID3v2`/`FLAC`/`Ogg`/`MP4`)** + **`Fuzzy Name`** + `BLAKE3` dupes (**All / Unlimited**), lock-free UTF-8/UTF-16 `content:` + scoped trigram index, `width:`/`height:`, **ETP/FTP & HTTP servers**, **`.efu` File List viewer (`Ctrl+O`)**, Multi-Tab search (`Ctrl+T`/`Ctrl+W`), Batch Rename + `Ctrl+Z` undo | Focuses primarily on indexed search | Replaces desktop search, GUI/terminal disk-usage analyzers (`ncdu`), and duplicate/media finders (`dupeGuru`) in one workspace |
| **Packaging & SmartScreen** | Open-source **GNU GPLv3** builds + Inno Setup `.exe` / `.dmg` / `.pkg` / `.deb`, Scoop, Homebrew | Signed proprietary installers | Release binaries use a self-issued code signing cert until replaced with a commercial EV / Apple Developer ID cert |

---

## Features

- **Raw `$MFT` + Multi-OS Live Watchers**: Parallelized NTFS `$MFT` parser (512e/4Kn sector alignment, `$ATTRIBUTE_LIST` extension records, WOF compression) + USN Change Journal on Windows, `ReadDirectoryChangesW` for `--include`, and **`notify` (`FSEvents` on macOS, `inotify` on Linux)** live filesystem watchers.
- **Expressive Query Language**:
  - Boolean logic: space (`AND`), `|` (`OR`), `!` (`NOT`), parentheses `(...)`
  - Filters: `ext:`, `size:`, `dm:`, `path:`, **lock-free UTF-8/UTF-16 `content:`**, **image dimensions `width:` / `height:`**, **`empty:`**, **`childcount:`**, **`depth:`**, **`attrib:`**, `fuzzy:` (`nucleo-matcher`), `regex:`, `*` / `?` wildcards
  - Mode pills & shortcuts: `Case` (`Ctrl+I`), `Path` (`Ctrl+U`), `Word` (`Ctrl+B`), `Regex` (`Ctrl+R`), `Fuzzy`
- **Quick & Custom Filters**:
  - Built-in categories (`All`, `Folders`, `Files`, `Documents`, `Images`, `Audio`, `Video`, `Archives`, `Code`)
  - Customizable extension/query pills (`Excel`, `Word`, `PDF`, `Corel`, `+ Custom`)
- **Exclude Rules**: Pre-configured noise exclusions (`!*`, `~$*`, `*.tmp`, `*~1*`, `.git`, `.cargo`, `node_modules`, `target`) plus editable user rules.
- **O(depth) Disk Usage Analyzer (GUI + Terminal TUI + `ncdu` JSON)**: Shows OS-exact **Total Space**, **Used Space (%)**, **Free Space**, **Item counts**, and folder trees with incremental ancestor delta updates — plus **`anything-cli --du [PATH]`** (`ncdu` replacement) supporting interactive delete, sort modes, and **`ncdu` JSON v1 export/import (`-o <file.json>`, `-f <file.json>`, `w` in TUI)**.
- **Multi-Mode Duplicate, Audio Tag & Perceptual Image Finder**: Groups exact `(size, name)`, `Size Only`, **`Fuzzy Name`**, **perceptual 64-bit `dHash` `Similar Images`**, **`Audio Tags`** (zero-dep `ID3v1`/`ID3v2`/`FLAC`/`Ogg`/`MP4` artist + title matching), or full **`BLAKE3`** byte-exact verification while skipping cloud placeholders (with `200`, `500`, `1000`, or **All / Unlimited** groups).
- **Built-in HTTP/JSON, ETP/FTP & Scoped Content Index**: Opt-in local HTTP/JSON web search (`--http 127.0.0.1:8088`), **ETP/FTP search server** (`--etp 127.0.0.1:2121`), and user-scoped **in-memory 3-byte trigram `content:` index** (`--content-index <DIR>` or **Options**) that prunes non-matching text files before opening disk handles.
- **Desktop UX (`anything`)**:
  - **Multi-tab search (`Ctrl+T` / `Ctrl+W`)**, virtualized results table, **toggleable columns (`Ext`, `Attributes`, `Path Len`, `Size`, `Date Modified`)** via header right-click, and multi-row selection (`Ctrl+Click` / `Shift+Click`)
  - **Portable Mode & Explorer Context Menu**: Auto-detects `anything.portable` / local `config.ini` next to the binary (shipped in the portable zip) and includes an optional no-UAC Windows Explorer `"Search with Anything"` folder menu toggle (`Options`)
  - **Open `.efu` File Lists (`Ctrl+O`)** & client-side streaming **Export (`Ctrl+S`)** across all matches (CSV, EFU, TXT, M3U8, JSON)
  - **Batch Multi-Rename (`F2` on multi-selection)** with find/replace, regex, `{n}` numbering, case modes, and **Rename Undo (`Ctrl+Z`)**
  - Context actions including `Open Terminal Here`, native `CF_HDROP` copy/drag-out, `Copy Name`, and Recycle Bin delete
  - File-type badge icons (`pdf`, `xlsx`, `docx`, `cdr`, `psd`, `ai`, code, archives, media, executables), themes (`Light`, `Dark`, `Classic`), configurable global hotkey (`Alt+Space`), bookmarks (`Ctrl+D`), and Help (`F1`).

---

## Installation & Free CLI Installers

Use the **in-page OS download selector** on **[hrshd1eux.github.io/anything](https://hrshd1eux.github.io/anything/)** (select Windows, macOS, or Linux for direct downloads without redirection), or install from your terminal:

### Package Managers & Verified Installs

- **Rustyard (Windows, macOS, Linux):** `rustyard install anything` (after registry listing merges)
- **Windows (Scoop — free bucket hosted directly in this repo):**
  ```powershell
  scoop bucket add anything https://github.com/HrshD1eux/anything
  scoop install anything
  ```
- **macOS (Homebrew Cask — free tap hosted directly in this repo):**
  ```bash
  brew tap hrshd1eux/anything https://github.com/HrshD1eux/anything
  brew install --cask anything
  ```
- **Cargo (Build from Git on any OS):**
  ```bash
  cargo install --git https://github.com/HrshD1eux/anything anything-ui anything-service anything-cli
  ```
- **Winget (`microsoft/winget-pkgs`):** Ready-to-submit manifests live under `packaging/winget/HrshD1eux.Anything/` (`HrshD1eux.Anything`). Locally you can run `winget install -m packaging/winget/HrshD1eux.Anything/` when local manifests are enabled.

### Manual Packages & Verification

| Platform | Installer / Package | Portable Archive |
|---|---|---|
| **Windows (x64)** | `Anything-<ver>-win64-setup.exe` | `Anything-<ver>-win64-portable.zip` |
| **macOS** | `Anything-<ver>-macos-<arch>.dmg` / `.pkg` | `Anything-<ver>-macos-<arch>-portable.tar.gz` / `.zip` |
| **Linux** | `anything_<ver>_amd64.deb` | `anything-<ver>-linux-x86_64.tar.gz` |

> **Linux `.deb` systemd user service note:** The `.deb` package places an optional user unit at `/usr/lib/systemd/user/com.hrshd1eux.anything.service` (`anything-service --console`). It is **disabled by default** on install and never starts automatically unless you explicitly opt in with `systemctl --user enable --now com.hrshd1eux.anything.service`.
>
> **HTTP server security note:** The optional built-in `--http` search server removes cross-origin `*` CORS headers, blocks `Sec-Fetch-Site: cross-site` / external `Origin` requests, validates loopback `Host` headers against DNS rebinding, and restricts GUI toggling in **Options** to loopback (`127.0.0.1`).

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
./target/release/anything-cli --walk /path/to/folder "ext:rs anything-query"
```

---

## Translations

Anything ships with **16 complete built-in UI languages** (`292 / 292` keys) plus **Estonian (`et`, community translation in progress)** under [`crates/anything-ui/locales/`](crates/anything-ui/locales) and uses **[Hosted Weblate](https://hosted.weblate.org/engage/anything/)** alongside our zero-signup **[web translation editor](https://hrshd1eux.github.io/anything/translate.html)** for ongoing updates and new languages:

| Language | Native Name | Locale Code | Status |
|---|---|---|---|
| **English** | English | `en` | Source (292 / 292) |
| **Arabic** | العربية | `ar` | 100% (292 / 292) |
| **Chinese (Simplified)** | 简体中文 | `zh-CN` | 100% (292 / 292) |
| **Chinese (Traditional)** | 繁體中文 | `zh-TW` | 100% (292 / 292) |
| **Estonian** | eesti keel | `et` | In progress (61 / 292 via Weblate) |
| **French** | Français | `fr` | 100% (292 / 292) |
| **German** | Deutsch | `de` | 100% (292 / 292) |
| **Hindi** | हिन्दी | `hi` | 100% (292 / 292) |
| **Indonesian** | Bahasa Indonesia | `id` | 100% (292 / 292) |
| **Italian** | Italiano | `it` | 100% (292 / 292) |
| **Japanese** | 日本語 | `ja` | 100% (292 / 292) |
| **Korean** | 한국어 | `ko` | 100% (292 / 292) |
| **Portuguese (Brazil)** | Português (Brasil) | `pt-BR` | 100% (292 / 292) |
| **Russian** | Русский | `ru` | 100% (292 / 292) |
| **Spanish** | Español | `es` | 100% (292 / 292) |
| **Turkish** | Türkçe | `tr` | 100% (292 / 292) |
| **Vietnamese** | Tiếng Việt | `vi` | 100% (292 / 292) |

[![Translation status](https://hosted.weblate.org/widget/anything/desktop-ui/multi-auto.svg)](https://hosted.weblate.org/engage/anything/)

---

## Contributors & Thanks

Thank you to everyone contributing code, bug reports, hardware benchmarks, and translations to **Anything**. Human contributors are ranked below by merged PRs, direct repository commits, and community engineering impact:

| Rank | Contributor | Role | Verified Contributions | Highlights |
|---|---|---|---|---|
| **#1** | <img src="https://avatars.githubusercontent.com/u/157795651?s=64&v=4" width="36" height="36" align="absmiddle" alt="HrshD1eux"/> **[@HrshD1eux](https://github.com/HrshD1eux)** | Lead Maintainer & Author | 30+ direct commits (plus release automation) | Core `$MFT` / USN / `FSEvents` / `inotify` engine, query/analysis/CLI/UI, packaging, docs, and initial 15 community locales |
| **#2** | <img src="https://avatars.githubusercontent.com/u/24770174?s=64&v=4" width="36" height="36" align="absmiddle" alt="sch401"/> **[@sch401](https://github.com/sch401)** (Chao Song) | Top Community Contributor | 1 merged PR ([#4](https://github.com/HrshD1eux/anything/pull/4)), 3 issues ([#1](https://github.com/HrshD1eux/anything/issues/1), [#2](https://github.com/HrshD1eux/anything/issues/2), [#3](https://github.com/HrshD1eux/anything/issues/3)) | Compact search toolbar & end-preserving long paths ([PR #4](https://github.com/HrshD1eux/anything/pull/4)); CJK UTF-8 crash report ([#1](https://github.com/HrshD1eux/anything/issues/1)); real-drive latency benchmarks driving `CachedExcludeMask`, `empty_query_cache`, parallel top-K sorting & prefix narrowing ([#2](https://github.com/HrshD1eux/anything/issues/2)) |
| **#3** | **Priit Jõerüüt** ([@jrthwlate](https://hosted.weblate.org/user/jrthwlate/)) | Community Translator | 1 merged PR ([#6](https://github.com/HrshD1eux/anything/pull/6), 11 Weblate commits) | Added Estonian (`et` · *eesti keel*) desktop UI translation via Hosted Weblate ([PR #6](https://github.com/HrshD1eux/anything/pull/6)) |

Want to join this list? Open a pull request, share hardware benchmarks/bug reports, or help refine translations on [Hosted Weblate](https://hosted.weblate.org/engage/anything/) / [translate.html](https://hrshd1eux.github.io/anything/translate.html) (see [CONTRIBUTING.md](CONTRIBUTING.md)).

---

## Contributing, Legal & License

Contributions are welcome — see [CONTRIBUTING.md](CONTRIBUTING.md) for engineering invariants, testing commands, and release conventions.

- **License:** [GNU General Public License v3.0 (GPL-3.0)](LICENSE)
- **Copyright:** Copyright © 2026 HrshD1eux. All rights reserved.
- **Privacy Policy & Terms:** [Privacy Policy](https://hrshd1eux.github.io/anything/privacy.html) · [Terms of Use](https://hrshd1eux.github.io/anything/terms.html) · [Legal & Signing Notices](https://hrshd1eux.github.io/anything/legal.html)
- **Contact:** [hrshd1eux@proton.me](mailto:hrshd1eux@proton.me)
