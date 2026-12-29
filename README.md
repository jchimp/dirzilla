# dirzilla

Terminal disk usage browser, in the spirit of WinDirStat and ncdu. It scans a drive or folder and
lists folders and files sorted largest first. Toggle the measure between **size on disk**,
**apparent size**, and **file count**. Export an SVG screenshot or a self-contained HTML report
with a treemap. You can also select items and delete them, to the Recycle Bin or permanently.

![dirzilla showing the contents of a folder, largest first](docs/screenshot.svg)

One binary, written in Rust, with no runtime to install. It does not use the network and does
not collect data.

| System | State |
|---|---|
| Windows | Ready-made download. Built and tested on every change. |
| Linux | Ready-made download for x86_64. Built and tested on every change. |
| macOS | Build from source. Compile-checked only; not tested on a Mac. |

Versions up to 0.1.2 were named rdirstat.

## Install

**Windows, no Rust needed:** download `dirzilla-<version>-x86_64-pc-windows-msvc.zip` from the
[releases page](https://github.com/jchimp/dirzilla/releases), unzip it, and double-click
`install.cmd`. It copies `dirzilla.exe` to `%LOCALAPPDATA%\Programs\dirzilla` and adds that
folder to your PATH (no admin rights). `install.cmd -Uninstall` removes it.

The program is not code-signed, so Windows SmartScreen can show a warning the first time. Each
release has a `.sha256` file next to each download. To check the zip, compare that file with the
output of this PowerShell command:

```powershell
(Get-FileHash dirzilla-<version>-x86_64-pc-windows-msvc.zip -Algorithm SHA256).Hash.ToLower()
```

**Linux x86_64, no Rust needed:** download `dirzilla-<version>-x86_64-unknown-linux-musl.tar.gz`
and its `.sha256` file from the same page. The binary is static, so it runs on any distro.

```sh
sha256sum -c dirzilla-<version>-x86_64-unknown-linux-musl.tar.gz.sha256
mkdir dirzilla && tar -xzf dirzilla-<version>-x86_64-unknown-linux-musl.tar.gz -C dirzilla
cd dirzilla && ./install.sh
```

`install.sh` copies `dirzilla` to `~/.local/bin` (no root rights). If that folder is not on your
PATH, it prints the line to add. `./install.sh --uninstall` removes it, and `--dry-run` shows
what would be done.

**Linux, macOS, or Windows from source:** needs a Rust toolchain ([rustup](https://rustup.rs/)), 1.88 or later.

```sh
cargo install --git https://github.com/jchimp/dirzilla   # from GitHub
```

From a local clone:

```sh
git clone https://github.com/jchimp/dirzilla
cd dirzilla
cargo install --path .
```

## Use

```sh
dirzilla                      # scan the current folder
dirzilla C:\                  # scan a drive
dirzilla ~/projects --out-dir ~/reports      # where s / e exports go
dirzilla D:\data --export data.html          # no TUI: scan and write the HTML report
dirzilla D:\data --export data.html --max-nodes 200000
dirzilla E:\ --threads 1                     # read one folder at a time (spinning disk)
dirzilla / -x                                # Linux/macOS: skip mounted disks and /proc
```

`--threads N` sets how many folders are read at the same time. The default is the CPU count,
at most 8. The result is the same for every value; only the speed changes.

| Key | Action |
|---|---|
| ↑ ↓ PgUp PgDn Home End | move |
| Enter / → | open folder |
| Backspace / ← | go up |
| m | cycle size on disk → apparent size → file count |
| s | save SVG screenshot of the current view |
| e | export HTML report (whole scan, not just the current folder) and open it |
| r | rescan, stays in the same folder (not while a delete runs) |
| Space | select or unselect the row, then move down |
| v | show the selection: Space unselects, `c` clears all, Del deletes all, Esc closes |
| Del | move to the Recycle Bin: the selection if anything is selected, else the row (asks first; `y` confirms) |
| Shift+Del | delete permanently, same rule (asks first; `Shift+Y` confirms) |
| ? | help |
| q / Ctrl+C | quit |

The selection works across folders. A selected folder covers everything inside it, so an item
inside it is not deleted or counted twice. A rescan keeps the selection by path and unselects
items that are gone. Items that fail to delete stay selected.

After a delete the totals update in place; no rescan is needed. Off Windows there is no Recycle
Bin, so Del also deletes permanently and asks for `Shift+Y`. Links and junctions are not deleted.
If an item cannot go to the Recycle Bin (too big, network drive), Windows asks before it deletes
it permanently.

If you quit during a delete, dirzilla waits until it is finished and then prints any errors.

Esc cancels a running scan. Exports are named `dirzilla-YYYYMMDD-HHMMSS.svg` / `.html`.

Exit codes: 0 for success or a cancelled scan, 1 if the scan or the `--export` file failed, 2 for
wrong arguments.

## HTML report

One `.html` file, no CDN or network access, so it opens the same way offline and years later.
It has a metric toggle, a breadcrumb, a zoomable treemap (files colored by extension), and a
collapsible tree table.

To keep the file small, the report keeps the `--max-nodes` largest items (default 50,000, by size
on disk). The rest of each folder folds into one `<N smaller items>` entry. Totals stay exact.

## What "size on disk" means

- **Linux/macOS:** allocated blocks (`st_blocks * 512`).
- **Windows:** apparent size rounded up to the volume cluster size. Compressed and sparse files
  ask the OS for the real allocation (`GetCompressedFileSizeW`). Cloud placeholders
  (OneDrive/Dropbox "online only") count as 0. Very small files stored inside the NTFS MFT still
  count as one cluster, so the total can be slightly high.

Units are 1024-based with Explorer-style names (1 KB = 1024 bytes).

## Behavior and limits

- Symlinks and junctions are listed with size 0 and never followed (no loops, no double counting).
  On Windows this covers every link-type reparse point, including WSL-style symlinks
  (`IO_REPARSE_TAG_LX_SYMLINK`).
- Names that are not valid Unicode show with `�` in place of the bad parts. dirzilla keeps the
  real name, so the item is scanned and deleted correctly.
- On Windows, an item whose name ends in a dot or space, or is not valid Unicode, cannot go to
  the Recycle Bin, and neither can an item inside such a folder: Windows could pick a different
  item. Shift+Del deletes it permanently.
- On Linux and macOS a scan enters every mounted file system below the start folder, including
  `/proc` and network mounts. `/proc/kcore` alone can add 128 TB of apparent size. `-x`
  (`--one-file-system`) stays on the file system of the start folder. Skipped folders show in
  red with `!` and 0 bytes, and cannot be deleted from that scan. On some systems the home
  folder is a separate file system (Btrfs subvolumes, macOS), and `-x` on `/` skips it too. On
  Windows `-x` changes nothing: mounted volumes are links and are never followed.
- Hard links are counted once per link, so a file with 3 links counts 3 times.
- Folders that cannot be read show in red with `!`; their totals are partial. Run elevated for
  full system-drive totals.
- The scan reads several folders at the same time (`--threads`). Each folder is read whole by
  one thread, so the order of entries in a folder is the OS order. Esc takes effect between
  folders.
- On a spinning hard disk (HDD), parallel reads make the disk head seek back and forth, so
  `--threads 1` may be faster there. SSDs and the OS file cache gain the most from more threads.

## Develop

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
cargo run -- .
```

Build and release details: [scripts/BUILD.md](scripts/BUILD.md) and
[scripts/RELEASE.md](scripts/RELEASE.md). Changes per version: [CHANGELOG.md](CHANGELOG.md).

Bug reports and pull requests are welcome on the
[issues page](https://github.com/jchimp/dirzilla/issues). For a bug, give the operating system,
the dirzilla version (`dirzilla --version`), and the steps that show it.

## License

MIT. See [LICENSE](LICENSE).
