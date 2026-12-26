# Configuration Reference (`rules.toml`)

Butler stores its configuration at `%APPDATA%\ButlerWin\rules.toml` (or `%BUTLER_WIN_HOME%\rules.toml` when `BUTLER_WIN_HOME` is set). Valid edits reload automatically on save. Unknown keys are rejected loudly so typos cannot silently alter safety rules.

The public edition never imports another installation's configuration or journal. In a BUTLER_WIN_HOME sandbox, portable path tokens resolve beneath a sibling state-directory.fixtures tree instead of real user folders. Use synthetic directories for testing.

## Portable Path Tokens

These tokens are expanded in `protected_roots`, `folders[].path`, `folders[].dest_root`, `rules[].dest`, and `profiles[].root`:

- `{HOME}` — current user profile directory
- `{DOWNLOADS}` — Windows Downloads known folder
- `{DESKTOP}` — Windows Desktop known folder
- `{DOCUMENTS}` — Windows Documents known folder

## `[general]`

| Key | Type | Default | Description |
|---|---|---|---|
| `debounce_ms` | integer | `1000` | Quiet period (ms) before inspecting a changed file |
| `dry_run` | bool | `true` | Preview Mode: when `true`, no files are moved |
| `ignore_extensions` | string[] | partial download exts | Extensions always skipped in every folder |
| `ignore_names` | string[] | `["desktop.ini", "thumbs.db"]` | Exact file names (case-insensitive) always skipped |
| `ignore_prefixes` | string[] | `["~$", "."]` | Prefixes always skipped |
| `ignore_hidden` | bool | `true` | Skip Hidden and System files |
| `rescue_temp` | bool | `false` | Opt-in: move finished `ZoneId=3` (>1h) non-executable files from `%TEMP%` to Downloads |
| `protected_roots` | path[] | `[]` | Extra destination-only folders Butler will never watch or move files out of |

> Hard-coded safety shields (partial downloads, browser staging prefixes, `.lnk`/`.url`, reparse points, temporary-attributed files, directories, bare drive roots, Windows system directories, and Butler's own state directory) remain active even if removed from `ignore_extensions`.

## `[[folders]]`

| Key | Type | Default | Description |
|---|---|---|---|
| `name` | string | required | Unique folder label |
| `path` | path | required | Directory to watch (direct children only) |
| `enabled` | bool | `true` | Opt-in toggle (`false` disables watching & sorting) |
| `mode` | `"grace"` \| `"instant"` | required | Cooldown mode |
| `grace_hours` | float | `0` | Hours after `max(created, modified)` before moving (`grace` mode) |
| `recursive` | bool | `false` | Must remain `false` |
| `ignore_dirs` | bool | `true` | Must remain `true` |
| `dest_root` | path? | `path` | Base destination directory for route subfolders |
| `allowlist` | string[] | `[]` | If non-empty, **only** these extensions can move |
| `ignore_extensions` | string[] | `[]` | Extra per-folder ignored extensions |
| `custom_rules` | bool | `false` | Apply `[[rules]]` to this folder |
| `focus_profile` | bool | `false` | Apply active `[[profiles]]` entry to this folder |
| `date_subfolders` | `"none"` \| `"year"` \| `"year-month"` | `"none"` | Append `YYYY` or `YYYY-MM` subfolder under category/profile routes |
| `routes` | table | `{}` | `SubfolderName = ["ext1", "ext2"]` |

## `[[rules]]` (Optional)

Whole-word, case-insensitive rules evaluated **after** all safety shields and allowlists, **before** Focus Profiles and folder `routes`. First match wins.

```toml
[[rules]]
name = "Invoices"
folders = ["Downloads"]            # optional; omit for all custom_rules folders
keywords = ["invoice", "receipt"]
extensions = ["pdf"]               # optional; omit for any extension
dest = "{DOCUMENTS}/Finance/Invoices"
```

## `[[profiles]]` (Optional)

Temporary destination profiles selectable from the tray menu (**Focus Profile**):

```toml
[[profiles]]
name = "Research"
root = "{DOCUMENTS}/Research"

[profiles.routes]
Papers = ["pdf"]
Data   = ["csv", "xlsx"]
Notes  = ["md", "txt"]
```

## Starter Presets

Generate a starter configuration without overwriting an existing file:

```powershell
butler.exe --init --preset minimal     # Downloads only, 3h cooldown, Preview Mode
butler.exe --init --preset standard    # Downloads + opt-in Desktop/Documents, Preview Mode
butler.exe --init --preset organized   # Standard + year-month Downloads subfolders + sample invoice rule
```
