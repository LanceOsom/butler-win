# Butler

A lightweight, crash-safe, event-driven file organizer for the Windows system tray. Written in Rust. Reacts to filesystem events instead of polling, runs locally with zero telemetry, and starts safely in **Preview Mode**.

![ButlerWin creates a Preview Mode config, prints a sorting preview, and undoes moves](assets/butler-win-demo.gif)

*Illustration. Output follows the format in the source; files and paths are examples.*

## Download and quick start

ButlerWin is a portable app for 64-bit Windows. No installer or admin
access is required.

1. Once a release is available, download the Windows x64 portable ZIP from
   the [official GitHub releases](https://github.com/LanceOsom/butler-win/releases).
   Extract the entire archive into its own folder (not an existing Butler
   installation). Keep the license and checksum files.
2. Verify `butler.exe` against its entry in `SHA256SUMS` before running it:

   ```powershell
   Get-FileHash -Algorithm SHA256 .\butler.exe
   ```

   The hash must match exactly, ignoring letter case. The executable is
   unsigned unless a release explicitly states otherwise. If Windows
   displays a security warning or the hash differs, stop and verify the
   download against the official release; do not bypass system protections.
3. Start `butler.exe` and use the ButlerWin tray menu. The first run is
   Preview Mode: nothing moves. Choose **Preview Sorting Plan** to inspect
   proposed sorting and countdowns, then enable Live Sorting only if the
   plan meets your needs. Do not enable live sorting against a folder
   another organizer manages.
4. Windows Startup is off by default. To uninstall, turn off **Start with
   Windows** if enabled, quit ButlerWin from its tray, then remove the
   portable program folder. Keep `%APPDATA%\ButlerWin` if you want to
   preserve rules and undo history.

Builds retained by the CI workflow are candidates, not automatically
published releases. See [release QA](docs/RELEASE_QA.md) for verification
status.

## Safety Guarantees

- **Safe first-run Preview Mode (`dry_run = true`).** On first launch, Butler generates `%APPDATA%\ButlerWin\rules.toml` in Preview Mode and moves **nothing** until you explicitly opt in (via the tray menu **Enable Live Sorting...** confirmation dialog or by setting `dry_run = false`).
- **3-hour Downloads cooldown.** Downloads wait 3 hours after creation or last modification (`grace_hours = 3`). Modifying a file resets its timer. Manual Desktop sweeps never bypass Downloads' cooldown.
- **In-flight & locked-file protection.** Partial downloads (`.crdownload`, `.part`, `.tmp`, `.temp`, `.opdownload`, `.download`, `.partial`, `.filepart`, `.aria2`, `.bc!`, `.ut!`, `.!qb`), browser staging prefixes (`Unconfirmed `, `~$`, `~wrl`, `.~`, `.com.google.chrome.`, `.org.chromium.`), Windows shortcuts (`.lnk`, `.url`), reparse points/symlinks, and temporary-attributed files are always ignored **before** any user rule. Files open in another app (including shared-write handles) wait and retry with bounded exponential backoff.
- **Never overwrites.** Name collisions become `file (1).ext`, `file (2).ext`, and so on via `MoveFileExW` without `MOVEFILE_REPLACE_EXISTING`. Cross-drive moves stage to `.butler.part`, verify size, preserve timestamps and read-only flags, flush to disk, rename atomically, and only then remove the original.
- **Crash-safe undo.** Every move's intent is flushed to `%APPDATA%\ButlerWin\journal.jsonl` *before* moving the file. Undo reverses batches LIFO without overwriting reused source names, and marks restored files as left-alone until modified.
- **System & non-recursive boundaries.** Butler never watches subfolders (`recursive = false`), never moves directories (`ignore_dirs = true`), refuses bare drive roots (`C:\`), Windows system directories (`WINDIR`, `ProgramFiles`, `ProgramFiles(x86)`, `ProgramData`), its own state directory, and any user-defined `protected_roots`.
- **100% local & zero telemetry.** No network requests, no cloud services, no analytics, no auto-enabled Windows Startup entry.

## Default Opt-In Setup

| Folder | Default Enabled | Timing | Behavior |
|---|---|---|---|
| Downloads | `true` | `grace` (3 hours) | Sorts after 3h cooldown once unlocked and stable |
| Desktop | `false` (opt-in) | `grace` (24 hours) | Moves loose files to `{DOCUMENTS}/Desktop Sweep`; shortcuts and folders ignored |
| Documents | `false` (opt-in) | `instant` | Strict extension `allowlist` only; non-recursive |

Temp-folder rescue (`rescue_temp = false`) is also off by default. When opted in, it moves only finished, unlocked, non-executable web downloads (`ZoneId=3`, >1 hour old) out of `%TEMP%` into Downloads.

## General-Purpose Sorting

Edit `%APPDATA%\ButlerWin\rules.toml` (Butler hot-reloads valid changes on save and safely keeps the previous config if a save has a syntax error). See [docs/CONFIGURATION.md](docs/CONFIGURATION.md) for the complete schema and recipes.

- **Portable path tokens:** `{HOME}`, `{DOWNLOADS}`, `{DESKTOP}`, `{DOCUMENTS}`.
- **Custom rules (`[[rules]]`):** Whole-word, case-insensitive keyword and optional extension matching. First match wins (after all safety shields and allowlists).
- **Focus Profiles (`[[profiles]]`):** Optional temporary destination profiles switchable from the tray (**Focus Profile**).
- **Date subfolders:** Optional `date_subfolders = "none" | "year" | "year-month"` per folder.

## System Tray

- **Icon color:** Blue = Preview Mode | Teal = Live Sorting | Amber = Watched folder missing | Grey = Paused
- **Enable Live Sorting... / Switch to Preview Mode (Dry Run):** Persists `dry_run` atomically without erasing your comments.
- **Preview Sorting Plan:** Generates and opens a read-only report showing ready moves, remaining cooldowns, and locked files.
- **Recent Moves:** Click any move or batch to undo it.
- **Not Sorted / Preview:** Shows previewed moves or files left in place with their reason.
- **Sweep Desktop Now:** Enabled only when Desktop sorting is opted in. Never touches Downloads.
- **Start with Windows:** Strictly opt-in toggle for `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\ButlerWin` (disabled automatically when `BUTLER_WIN_HOME` is set).

## CLI Commands

```powershell
butler.exe                              # Start the system tray app
butler.exe --help                       # Show help
butler.exe --version                    # Show version
butler.exe --init --preset standard     # Create starter rules.toml (never overwrites)
                                        # Presets: minimal, standard, organized
butler.exe --check-config               # Validate rules.toml without moving files
butler.exe --preview                    # Print a read-only sorting preview
butler.exe --undo                       # Undo the most recent batch of moves
```

Set `BUTLER_WIN_HOME` to isolate configuration, journal, logs, preview output, and the single-instance mutex inside a test directory.

**Side-by-side installations:** ButlerWin uses its own state directory, named mutex and Windows Startup entry. It never imports legacy Butler settings or journals; the legacy environment override is ignored. The public state starts safely in Preview Mode. Never enable live sorting in both against overlapping folders.

Sandbox path tokens resolve to a sibling state-directory.fixtures tree, not personal Windows folders. Create synthetic Downloads/Desktop/Documents directories there as needed.

## Building & Testing

Requires Rust (supports both `x86_64-pc-windows-msvc` and `x86_64-pc-windows-gnu` with WinLibs MinGW binutils).

```powershell
.\build.ps1 clippy    # Lint all targets with -D warnings
.\build.ps1 test      # Run all synthetic Windows tests (strictly inside %TEMP%)
.\build.ps1 release   # Build target\release\butler.exe with remapped build paths
.\build.ps1 audit     # Run repository privacy leakage check
```

## License

MIT License — see [LICENSE](LICENSE). Third-party dependency licenses are listed in [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md).
