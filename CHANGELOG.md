# Changelog

Notes for each release. `scripts/release.ps1` uses the newest version section as the GitHub
release notes. Add new notes under `## Unreleased`.

## Unreleased

## 0.2.1 (2026-12-28)

- New: a ready-made Linux download, `dirzilla-<version>-x86_64-unknown-linux-musl.tar.gz`. The
  binary is static and runs on any x86_64 distro. `install.sh` in the archive copies it to
  `~/.local/bin`; `./install.sh --uninstall` removes it.
- The Windows download is now named `dirzilla-<version>-x86_64-pc-windows-msvc.zip`. Its
  contents are the same.

## 0.2.0 (2026-12-20)

- Renamed from rdirstat to dirzilla. The command is now `dirzilla`, exports are named
  `dirzilla-YYYYMMDD-HHMMSS`, and the install folder is `%LOCALAPPDATA%\Programs\dirzilla`. To
  move an install, run `install.cmd -Uninstall` from the old release folder first.
- Fix: on Windows, a folder whose name ends in a dot (`foo.`) showed the contents of the folder
  without the dot (`foo`). It now shows its own contents.
- Items whose name ends in a dot or space (Windows), or is not valid Unicode, can now be deleted
  permanently with Shift+Del. Version 0.1.2 refused every delete of them. On Windows the
  Recycle Bin still refuses them.
- New: `-x` (`--one-file-system`) for Linux and macOS. The scan does not enter mounted disks,
  network mounts or `/proc`. Skipped folders are listed with 0 bytes and cannot be deleted.
- Fix: a rescan during a delete could leave the deleted items in the list and in the totals. `r`
  is now refused until the delete is finished.
- Fix: quitting during a delete waited without a message and lost any errors. dirzilla now says
  that it is waiting, and prints the errors when the delete ends.
- Fix: a rescan that failed, for example because the disk was unplugged, closed dirzilla. It now
  shows the error and keeps the previous results.
- Fix: dirzilla returned exit code 0 when the first scan failed. It now returns 1.
- Fix: a crash in a background scan, export or delete broke the screen while dirzilla kept
  running. It now shows the crash as an error and the screen stays intact.
- `--export` checks that its folder exists before the scan starts, not after.
- Fix: `--max-nodes` had no effect on the report from the `e` key.
- Fix: the HTML report was blank if a file name contained `<!--<script`. Windows does not allow
  such names.

## 0.1.2 (2026-12-15)

- Fix: delete could remove a different item than the one shown, when the name ends in a dot or
  space (Windows) or is not valid Unicode. For example, deleting `data.` removed `data`. rdirstat
  now refuses to delete such items, and items inside such folders.

## 0.1.1 (2026-12-12)

- Selection: Space selects files and folders across folders, `v` lists them, and Del or
  Shift+Del deletes the whole selection after one confirm. A rescan keeps the selection by path.

- Delete the file or folder under the cursor: Del moves it to the Recycle Bin, Shift+Del deletes
  it permanently. Both ask first. Totals update in place without a rescan.

## 0.1.0 (2026-12-06)

First release. A Rust port of the Python `dirstat` tool.

- Terminal UI that lists folders and files largest first. Press `m` to change the measure: size
  on disk, apparent size, or file count.
- Size on disk on Windows uses the cluster size, and asks the OS for compressed and sparse files.
  Cloud placeholders count as 0.
- `s` saves an SVG screenshot of the current view.
- `e`, or `--export FILE.html`, writes a self-contained HTML report with a treemap and a tree
  table. `--max-nodes` limits its size.
- `--threads N` scans several folders at the same time.
- Symlinks and junctions are listed with size 0 and never followed.
- `install.cmd` in the release zip installs `rdirstat.exe` for the current user and adds it to
  PATH.
