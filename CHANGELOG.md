# Changelog

All notable changes to Butler Public Edition are documented here.

## [0.2.0] — 2026-12-26 (Public Edition)

Initial general-public Windows release preparation built in a clean, isolated workspace.

### Added
- Dedicated public-edition state (%APPDATA%\ButlerWin), startup name and named mutex; no legacy configuration or journal migration. Sandboxed path tokens use synthetic sibling folders.
- **Safe first-run Preview Mode (`dry_run = true`):** Zero files move until the user explicitly opts in via tray confirmation or `rules.toml`.
- **Opt-in folder defaults:** Downloads enabled with 3-hour cooldown; Desktop and Documents disabled by default (`enabled = false`); temp download rescue off by default (`rescue_temp = false`).
- **Portable path tokens:** `{HOME}`, `{DOWNLOADS}`, `{DESKTOP}`, `{DOCUMENTS}` resolved automatically at load time.
- **General-purpose `[[rules]]`:** Whole-word, case-insensitive keyword and optional extension rules with custom destinations.
- **Optional Focus Profiles (`[[profiles]]`):** Temporary destination routing selectable from the tray menu.
- **Optional `date_subfolders`:** Organize sorted files into `YYYY` or `YYYY-MM` subfolders (`"none"`, `"year"`, `"year-month"`).
- **Read-only CLI & preview mode:** `--help`, `--version`, `--init --preset minimal|standard|organized`, `--check-config`, `--preview`, and `--undo`.
- **Opt-in Windows Startup toggle:** Manual `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\ButlerWin` tray item (disabled automatically in `BUTLER_WIN_HOME` sandbox mode).
- **Sandboxed mutex isolation:** `BUTLER_WIN_HOME` derives an isolated named mutex so tests and sandboxes never collide with an active desktop instance.
- **Dynamic OS safety boundaries:** Protects Windows system directories, bare drive roots, Butler's own state directory, and user-configured `protected_roots`.
- **Hardened release builds:** `build.ps1 release` strips local filesystem path prefixes with `--remap-path-prefix`.

### Preserved
- 3-hour Downloads cooldown (`max(created, modified) + grace_hours`) with timer reset on modification and isolation from Desktop sweeps.
- Hard in-flight/partial-download shields (plus `.aria2`, `.bc!`, `.ut!`, `.!qb`), stability snapshot verification, exclusive lock probing (including shared-write handles), and bounded exponential retry backoff.
- Zero-overwrite `MoveFileExW` collision numbering and atomic cross-volume `.butler.part` copy/sync/metadata-preserve moves.
- Crash-safe write-ahead `journal.jsonl` with recovery, corrupt-tail handling, legacy `undo.jsonl` import, 30-day compaction, LIFO/batch undo, and `LeaveAlone` restoration guards.
- Non-recursive watching (`recursive = false`) and directory preservation (`ignore_dirs = true`).
