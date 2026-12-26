# Release QA status

The release candidate was tested against synthetic Windows folders using a separate
state directory and Preview Mode. The 3-hour Downloads cooldown, locked-file
retry, no-overwrite moves and undo passed isolated functional checks. No user
files were moved during the verification of Preview Mode.

The Windows notification-area icon, menu, first-run notification balloon and
confirmation dialog have not been independently visually verified. The real
Windows Startup registry toggle was intentionally not exercised on the live
host; its state transitions are covered by isolated mocks.

The side-by-side identity hardening adds a separate state directory, environment variable, mutex and Startup value. First-run sandboxes resolve default folders to synthetic siblings; actual Windows tray visuals and live Startup remain unverified.

This is a source-only release candidate, not a published release.