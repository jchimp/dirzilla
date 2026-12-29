# Building

## Prerequisites

| | |
|---|---|
| Rust | 1.88 or later (`rust-version` in `Cargo.toml`, edition 2024). Check with `rustc --version` |
| MSVC build tools | The "Desktop development with C++" workload, for the linker and the Windows SDK |

Install Rust with rustup, not a package manager: the release script uses
`rustup target list` to check that every target is installed.

No `rust-toolchain.toml`: any stable toolchain at 1.88 or later builds it.
1.88 is the highest `rust-version` among the dependencies, not a limit of
dirzilla's own code. A dependency update can raise it.

The release builds two targets on the Windows workstation:
`x86_64-pc-windows-msvc` with `cargo build`, and a static Linux binary,
`x86_64-unknown-linux-musl`, with `cargo zigbuild`. The Linux build needs these
tools, installed once per machine:

```powershell
rustup target add x86_64-unknown-linux-musl
winget install zig.zig
cargo install --locked cargo-zigbuild
```

Open a new terminal after `winget install zig.zig`, so that `zig` is on PATH.
The release script checks for all three before it builds.

## Dev loop

```powershell
cargo build
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
cargo run -- .                   # opens the TUI on the current folder
cargo run -- D:\data --export data.html     # no TUI: scan and write the report
```

GitHub Actions runs the format, clippy and test commands on Windows and Linux for
every pull request, and a type check for macOS (`.github/workflows/ci.yml`).
`audit.yml` checks `Cargo.lock` for security advisories when it changes, and
weekly.

Quit the TUI with `q` or `Ctrl+C`. If it crashes and leaves the terminal in
raw mode, run `reset` on Linux or macOS; on Windows, close the tab.

The HTML report template (`assets/report_template.html`) is compiled into the
binary, so the release archives need no data files.

## Where the version lives

`version` in `Cargo.toml`. **It is the source of truth.**

Three things read it at build time, so none of them needs a separate edit:

- `dirzilla --version`, through clap's `#[command(version)]` in `src/main.rs`.
- The Windows version resource. `build.rs` uses the `winresource` crate to
  write the version, product name, description and copyright into
  `dirzilla.exe`. Explorer shows them under Properties > Details. The
  copyright and description strings are in `[package.metadata.winresource]`
  in `Cargo.toml`. On a non-Windows target `build.rs` does nothing.
- The release file names, `dirzilla-<version>-<target>.zip` and `.tar.gz`.

`-Version` also refreshes `Cargo.lock` with `cargo update --workspace`. The lock
records the crate's own version, so a bump without it leaves the lock stale and
every `--locked` build refuses to run. Only the workspace's own entries change;
dependencies stay where they were. Commit both files together.

The release script edits the one version line rather than parsing and
re-writing the TOML, so comments and formatting survive.

To check the version resource of a build:

```powershell
(Get-Item target\release\dirzilla.exe).VersionInfo | Format-List FileVersion, ProductVersion, LegalCopyright
```

## Releasing

See `RELEASE.md`. Short version:

```powershell
.\scripts\release.ps1 -Version 0.2.0 -Apply     # write the version, refresh Cargo.lock, roll the CHANGELOG
git commit -am "Release 0.2.0."
git push origin HEAD
.\scripts\release.ps1 -Publish                   # rehearse
.\scripts\release.ps1 -Publish -Apply            # do it
```

Every cargo command runs with `--locked`. Without it cargo would rewrite a
stale `Cargo.lock`, the tree would be dirty, and `-Tag` would refuse to tag
after the whole build had run.

`BuildDir` (`dist/`) is wiped before each build. The binaries are copied there
from cargo's target directory, which is never wiped, so nothing from an earlier
build can ship. `dist/` and `release/` are both gitignored, and the script
creates them when it needs them.

## Package

Two targets, `PackageMode = 'archives'`: one archive per target, each with a
`.sha256` file next to it.

```
release/dirzilla-0.3.0-x86_64-pc-windows-msvc.zip
    dirzilla.exe, install.cmd, install.ps1, README.md, LICENSE
release/dirzilla-0.3.0-x86_64-unknown-linux-musl.tar.gz
    dirzilla, install.sh, README.md, LICENSE
```

`ExtraPayload` goes into every archive. `ExtraPayloadWindows` goes into the
`.zip` only, and `ExtraPayloadUnix` into the `.tar.gz` only. Entries land at
the archive root by file name, so `scripts/install.ps1` is `install.ps1` in
the zip.

The Linux archive is a `.tar.gz` because a zip made on Windows cannot hold the
execute bit. The script writes the tar itself and marks the binary, and any
file that starts with `#!`, as mode 755. So `dirzilla` and `install.sh` run
directly after `tar -xzf`, with no `chmod`.

`install.sh` copies every Linux program (ELF file) next to it to
`~/.local/bin`. It takes `--uninstall` and `--dry-run`. It does not edit shell
startup files: if `~/.local/bin` is not on PATH, it prints the line to add. It
is POSIX `sh`, not bash, so it also runs on Alpine. It must keep LF line
endings; `.gitattributes` makes sure of that, and the release stops before the
build if it has CRLF.

`install.ps1` copies every `.exe` next to it to `%LOCALAPPDATA%\Programs\dirzilla`,
removes the download mark, and adds that folder to the user PATH.
`install.cmd` runs it with `-ExecutionPolicy Bypass`, because Windows refuses a
downloaded `.ps1` by default. Both take `-Uninstall` and `-WhatIf`. Neither
has anything dirzilla-specific in it, so both can be copied to other tools.
`install.cmd` must keep CRLF line endings; `.gitattributes` makes sure of that.

To try it without a release, put a built `dirzilla.exe` next to copies of both
files and run `.\install.ps1 -WhatIf`. It will not run from `scripts/`, which
has no `.exe`.

## Build settings, and the ones left out

- **`StaticCrt`** - Windows binaries link the C runtime statically, so they
  start on a machine without the Visual C++ redistributable. The build checks
  the `.exe` for a `VCRUNTIME140` import and stops if it finds one. `RUSTFLAGS`
  in the shell replaces the flag, which is the usual cause.
- **`VersionCheck`** - runs `dirzilla --version` and checks that it prints the
  release version. clap's `#[command(version)]` in `src/main.rs` takes it from
  `CARGO_PKG_VERSION`, so this needs no extra code.

Not set, on purpose:

- **`[profile.release]` tuning** (`lto`, `codegen-units = 1`, `strip`,
  `panic = "abort"`) - none is set. The defaults are used. If size or speed
  becomes a problem, add it to `Cargo.toml`, not the release script, so a
  local `cargo build --release` gives the same binary.
- **`cargo publish`** - not published to crates.io. Users install from the
  GitHub release or with `cargo install --git`.
- **Lint gate** (`cargo fmt --check`, `cargo clippy -- -D warnings`) - belongs
  in the dev loop. A new clippy lint on release day is noise.

## Troubleshooting

| Symptom | Cause | Fix |
|---|---|---|
| `link.exe not found` | MSVC build tools missing | Install the C++ workload, or the "Build Tools for Visual Studio" |
| `could not embed the Windows version resource` | `rc.exe` not found: the Windows SDK is missing | Add a Windows SDK in the Visual Studio Installer (part of the C++ workload) |
| `the lock file needs to be updated but --locked was passed` | `Cargo.toml` changed without `Cargo.lock` | `cargo update --workspace`, commit `Cargo.lock` |
| `links the Visual C++ runtime dynamically` | `RUSTFLAGS` set, or `build.rustflags` in `.cargo/config.toml` | Clear `RUSTFLAGS`, or move the flags to `[target.<triple>]` |
| `--version printed ... which does not contain` | The binary hard-codes a version | Use clap's `#[command(version)]` |
| `more than one binary` | `BinName` cleared and a second binary added | Set `BinName = 'dirzilla'` |
| `needs zig on PATH` | zig is not installed, or the terminal is older than the install | `winget install zig.zig`, then open a new terminal |
| `Rust target ... is not installed` | The Linux target was never added on this machine | `rustup target add x86_64-unknown-linux-musl` |
| `is a script ... with CRLF line ends` | `install.sh` was saved with Windows line ends | Save it with LF. `.gitattributes` has `*.sh text eol=lf` |
| Packaging retries then fails | Antivirus or Dropbox holding the exe open | Exclude `target/`, `dist/` and `release/` from Dropbox sync |

`symlink_not_followed` prints `skipped: cannot create a symlink here` and
passes when Windows refuses to make a symlink (no Developer Mode, not
elevated). That is expected; the junction test still covers reparse points.
