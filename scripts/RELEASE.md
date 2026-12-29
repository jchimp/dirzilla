# Releasing

How to cut a release of dirzilla. The release script is `scripts/release.ps1`,
its settings are `scripts/release.settings.psd1`, and build details are in
`scripts/BUILD.md`.

| | |
|---|---|
| Windows artifact | `release/dirzilla-<version>-x86_64-pc-windows-msvc.zip` (`dirzilla.exe`, `install.cmd`, `install.ps1`, `README.md`, `LICENSE`) and a `.sha256` |
| Linux artifact | `release/dirzilla-<version>-x86_64-unknown-linux-musl.tar.gz` (`dirzilla`, `install.sh`, `README.md`, `LICENSE`) and a `.sha256` |
| Targets | `x86_64-pc-windows-msvc`, `x86_64-unknown-linux-musl` (static) |
| Notes | The newest version section of `CHANGELOG.md` |
| GitHub | `jchimp/dirzilla`, tag `v<version>` |
| NAS copy | Only with `-Ship '<share>'` on the command line |

Run every command below in PowerShell on the Windows workstation, from the
repo root.

## Once per machine

```powershell
gh auth login
rustup target add x86_64-unknown-linux-musl     # the Linux build
winget install zig.zig                           # then open a new terminal
cargo install --locked cargo-zigbuild
```

## Cutting a release

```powershell
# As you work: add notes under "## Unreleased" in CHANGELOG.md.

git switch -c release-0.2.0
.\scripts\release.ps1 -Version 0.2.0 -Apply     # 1. write the version, roll the CHANGELOG
git commit -am "Release 0.2.0."                  # 2. commit, push, open a PR, merge it
git push -u origin HEAD
gh pr create --fill

git switch main                                  # after the PR is merged
git pull
.\scripts\release.ps1 -Publish                   # 3. rehearse
.\scripts\release.ps1 -Publish -Apply            # 4. do it
```

`-Version` writes and `-Publish` reads, never in the same run. `-Version` prints
the next commands, so there is nothing to remember past step 1.

Releases are cut from `main`, and nothing is committed straight to `main`, so
steps 1 and 2 go through a PR. The script needs no change for this.

Step 3 is not optional theatre. It runs every check the real thing runs -
authentication, branch, remote sync, tag availability, payload completeness -
and reports *all* the failures rather than stopping at the first, so one
rehearsal tells you everything standing between you and a release.

**Nothing is written, tagged or pushed without `-Apply`.** That is the whole
safety model: any command you can type is harmless until you add one switch.

## The nine steps

Every `release.ps1` runs these in this order:

| # | Step | What it does |
|---|------|--------------|
| 1 | Version | Reads the version from `Cargo.toml` |
| 2 | Preflight | `gh` auth, correct branch, level with `origin`, tag free, payload resolves, CHANGELOG matches the version |
| 3 | Tests | `cargo test --workspace --locked`. `-SkipTests` to skip, which you should not |
| 4 | Build | `cargo build --release --locked --bin dirzilla` for `x86_64-pc-windows-msvc` (static CRT, `--version` check), then `cargo zigbuild` with the same flags for `x86_64-unknown-linux-musl`. The Linux binary cannot run on Windows, so its `--version` is not checked |
| 5 | Stage | Per target: the binary, the `ExtraPayload` files, and `ExtraPayloadWindows` or `ExtraPayloadUnix`, into a temp tree |
| 6 | Package | Per target: a `.zip` (Windows) or a `.tar.gz` (Linux) in `release/`, plus a `.sha256` sidecar |
| 7 | Tag | Annotated `v<version>`, clean tree required |
| 8 | Publish | `git push origin <tag>`, then `gh release create` with every asset and the CHANGELOG section as notes |
| 9 | Done | Path, size, hash, and what to do next |

`-Version` is not one of the nine. It writes, prints the next commands and stops.

## Doing less than a full release

| Command | Stops after |
|---|---|
| `.\scripts\release.ps1 -Apply` | Step 6. An artifact on disk, nothing touched remotely |
| `.\scripts\release.ps1 -Tag -Apply` | Step 7. Tagged locally, not pushed |
| `.\scripts\release.ps1 -Publish -Apply` | Step 8. Live on GitHub |

`-Ship '\\nas\releases'` also copies the release files to
`<share>\dirzilla\<version>\` and checks each copy's hash. The share is given
on the command line, not in `release.settings.psd1`, so no host name is
committed to this public repo. Without `-Tag` or `-Publish`, `-Ship` copies a
build that already exists for the version and does not rebuild.

## When it refuses

| Message | Fix |
|---|---|
| `-Publish needs an authenticated gh` | `gh auth login` |
| `On branch 'x', but releases are cut from 'main'` | `git switch main`, or pass `-ReleaseBranch x` |
| `N commit(s) not pushed` | Get them onto `origin/main` through a PR. The release is cut from the tagged commit, not your working tree |
| `N commit(s) behind origin/main` | `git pull`. You would otherwise ship stale code |
| `HEAD and origin/main have diverged` | Reconcile before releasing. There is no safe automatic answer |
| `-Tag requires a clean working tree` | Commit or stash. A tag has to mean something |
| `Tag v1.2.0 already exists locally and on the remote` | Pick the next version, or delete both (see below) |
| `Tag v1.2.0 exists locally but not on the remote` | You deleted the release on GitHub. `git tag -d v1.2.0` |
| `dirzilla-1.2.0-<target>.zip already exists` | Bump the version. Two artifacts with one name and different hashes is the exact thing a version number exists to prevent. `-Force` overrides |
| `Required path is missing: X` | An `ExtraPayload` entry does not exist. Fix the path in `release.settings.psd1` |
| `-Version cannot be combined with -Tag or -Publish` | Run `-Version` alone, commit and push, then `-Publish` |
| `Cargo.toml is already at X` | `-Version` needs a higher number than the current one |
| `CHANGELOG.md newest version is X, but Cargo.toml says Y` | Update one so they match |
| `CHANGELOG.md has no version section` | `.\scripts\release.ps1 -Version <version> -Apply` |
| `The 1.2.0 section in CHANGELOG.md is empty` | Add the release notes |
| `The Unreleased section in CHANGELOG.md is empty` | Add the release notes before `-Version` |
| `CHANGELOG.md is missing` | Create it with a `## Unreleased` section, or set `ChangelogFile = ''` |
| `-Ship needs the NAS share as its value` | Give the share: `-Ship '\\nas\releases'` |
| `needs zig on PATH` | `winget install zig.zig`, then open a new terminal |
| `Rust target x86_64-unknown-linux-musl is not installed` | `rustup target add x86_64-unknown-linux-musl` |
| `install.sh is a script ... with CRLF line ends` | Save `scripts/install.sh` with LF line ends |

## Undoing a release

```powershell
gh release delete v1.2.0 --cleanup-tag --yes   # release and remote tag
git tag -d v1.2.0                              # local tag
```

Both halves matter. `--cleanup-tag` removes the remote tag but leaves your
local copy, which then blocks the next attempt at the same number.

## If it dies halfway

The one non-atomic moment is between pushing the tag and creating the release.
If `gh release create` fails there, the script prints the exact command to
finish by hand - the artifacts are already built and the tag is already
pushed, so nothing needs redoing. It lists all four files (two archives, two
`.sha256`):

```powershell
gh release create v1.2.0 <the four files it prints> --title v1.2.0 --notes-file <path it prints>
```

The notes file stays in your temp directory until a publish succeeds.

## Verifying a published release

```powershell
gh release download v1.2.0 --repo jchimp/dirzilla --dir .\verify
cd .\verify
foreach ($f in Get-ChildItem dirzilla-1.2.0-* -Exclude *.sha256) {
    (Get-FileHash $f -Algorithm SHA256).Hash.ToLower()
    Get-Content "$f.sha256"
}
```

For each of the two archives, the two strings should match.
