# Contributing to Anything

Anything prioritizes correctness, deterministic memory usage, and responsive UI rendering over feature bloat. Please read these engineering invariants before opening a pull request.

## Workspace Layout

| Crate | Responsibility |
|---|---|
| `crates/anything-core` | Compact SoA `SearchIndex`, metadata storage, path reconstruction, `FolderDeltaLog`, binary snapshots (`ANYIDX05`), OS volume capacity queries |
| `crates/anything-fs` | Windows parallelized raw `$MFT` parser + USN Change Journal + `ReadDirectoryChangesW`, plus cross-platform walking & `notify` (`FSEvents`/`inotify`) live watchers |
| `crates/anything-query` | Query parser/evaluator (`ext:`, `size:`, `dm:`, `path:`, `width:`, `height:`, `empty:`, `childcount:`, `depth:`, `attrib:`, UTF-8/UTF-16 `content:`, `fuzzy:`, `regex:`), `O(depth)` disk-usage totals, two-stage duplicate finder |
| `crates/anything-ipc` | Versioned (`ANY2`) Windows Named Pipes and Unix Domain Socket IPC framing |
| `crates/anything-service` | Background indexing daemon (`anything-service`), `--http` LAN web/JSON server, full streaming exports, and Windows Service host |
| `crates/anything-cli` | Command-line client (`anything-cli`) |
| `crates/anything-ui` | `egui` / `eframe` desktop GUI (`anything`) |

## Engineering Invariants

1. **Zero UI-thread disk I/O**: All filesystem scanning, `$MFT` parsing, content search, disk-usage traversal, and `BLAKE3` hashing must stay in `anything-service` or dedicated background worker threads.
2. **Lock hygiene**: Never hold the `RwLock<SearchIndex>` write or read guard across disk reads (`content:`, `BLAKE3`, file preview) or network paths. Collect target IDs/paths under the lock, release it, then perform I/O.
3. **Cloud placeholder safety**: Avoid hydrating OneDrive / iCloud / offline placeholders (`FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS`) during automated previews, content scans, or duplicate verification.
4. **Honest benchmarks**: Performance numbers added to docs or PRs must come from reproducible runs on real data (`--console` / `anything-cli`) with exact scope and caveats stated.

## Commit & Release Conventions

Automated releases on `main` use Conventional Commits in `scripts/bump-version.py` and `scripts/release-notes.py`:

- `fix: ...` -> **patch** release (`0.x.Y`), categorized under **Fixed**
- `feat: ...` -> **minor** release (`0.X.0`), categorized under **Added**
- `BREAKING CHANGE` or `feat!: ...` -> **major** release (`X.0.0`)
- Other prefixes (`docs:`, `chore:`, `perf:`, `refactor:`) -> **patch** release, categorized under **Changed**

## Local Verification

Before submitting changes:

```powershell
cargo check --workspace --all-targets
cargo test --workspace
cargo build --release --workspace
```

On Windows, if modifying `anything-ipc`, stop any active `AnythingService` / `anything-service.exe` instance before rebuilding or launching `anything.exe`.
