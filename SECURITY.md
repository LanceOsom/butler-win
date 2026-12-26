# Security & Safety Policy

Butler organizes local files automatically, so filesystem safety is its highest priority.

## Design Guarantees

- **Zero network access:** Butler contains no HTTP clients, telemetry, update checkers, or remote endpoints.
- **Zero overwrites:** Forward moves and undo restores use `MoveFileExW` without `MOVEFILE_REPLACE_EXISTING`. Name collisions increment safely (`file (1).ext`, `file (2).ext`, ...).
- **Hard-coded safety shields:** Partial-download extensions, browser staging prefixes, Windows shortcuts (`.lnk`, `.url`), hidden/system files, reparse points (symlinks/junctions), temporary-attributed files, directories, bare drive roots, Windows system directories, and Butler's own state directory are blocked **before** user rules are evaluated.
- **Non-recursive watching:** `recursive = true` and `ignore_dirs = false` are rejected during config validation.
- **Safe first-run defaults:** `dry_run = true`, `rescue_temp = false`, Desktop disabled, Documents disabled, Downloads 3-hour cooldown.
- **Crash-safe journaling:** Move intent is flushed to `journal.jsonl` with `sync_data()` before every rename or cross-volume copy.
- **Sandboxed testing:** Setting `BUTLER_HOME` isolates config, journal, logs, temp rescue path, and the single-instance mutex, and disables Windows Startup registry edits.

## Reporting a Vulnerability

Please report any safety bug (unexpected move, overwrite, symlink escape, or lock bypass) privately via a security advisory or issue tracker on the public repository once published. Include:

1. Butler version (`butler --version`)
2. Windows version and filesystem (NTFS / exFAT / network share)
3. Minimal sanitized `rules.toml` reproducing the issue
4. Expected vs. actual behavior

Please do **not** attach personal file names or sensitive documents to bug reports.
