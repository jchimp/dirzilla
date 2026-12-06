# Releasing

How to cut a release of rdirstat. The release script is `scripts/release.ps1`,
its settings are `scripts/release.settings.psd1`, and build details are in
`scripts/BUILD.md`.

| | |
|---|---|
| Artifact | `release/rdirstat-<version>.zip` (`rdirstat.exe`, `install.cmd`, `install.ps1`, `README.md`, `LICENSE`) and a `.sha256` |
| Target | `x86_64-pc-windows-msvc` only |
| Notes | The newest version section of `CHANGELOG.md` |
| GitHub | `jchimp/rust-dirstat`, tag `v<version>` |
| NAS copy | Off (`NasRoot = ''`) |

Run every command below in PowerShell on the Windows workstation, from the
repo root.

## Once per machine

```powershell
gh auth login
```

## First release (0.1.0)

`Cargo.toml` is already at `0.1.0` and `CHANGELOG.md` already has a `0.1.0`
section, so there is no version to write. `-Version 0.1.0` would refuse,
because the manifest is already at that number. Merge the PR that adds the
changelog, then:

```powershell
git switch main
git pull
.\scripts\release.ps1 -Publish                   # rehearse
.\scripts\release.ps1 -Publish -Apply            # do it
```

If the release day is not the date on the `0.1.0` heading in `CHANGELOG.md`,
change the date before you merge.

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
| 4 | Build | `cargo build --release --locked --bin rdirstat` for `x86_64-pc-windows-msvc`, static CRT, `--version` check |
| 5 | Stage | `rdirstat.exe` plus the `ExtraPayload` files into a temp tree |
| 6 | Package | `release/rdirstat-<version>.zip` plus a `.sha256` sidecar |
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

`-Ship` (copy to a NAS share) is off for this repo: `NasRoot` is empty. To turn
it on, set `NasRoot` to a UNC path in `release.settings.psd1`. Files then land
in `<NasRoot>\rdirstat\<version>\`.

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
| `rdirstat-1.2.0.zip already exists` | Bump the version. Two artifacts with one name and different hashes is the exact thing a version number exists to prevent. `-Force` overrides |
| `Required path is missing: X` | An `ExtraPayload` entry does not exist. Fix the path in `release.settings.psd1` |
| `-Version cannot be combined with -Tag or -Publish` | Run `-Version` alone, commit and push, then `-Publish` |
| `Cargo.toml is already at X` | `-Version` needs a higher number than the current one |
| `CHANGELOG.md newest version is X, but Cargo.toml says Y` | Update one so they match |
| `CHANGELOG.md has no version section` | `.\scripts\release.ps1 -Version <version> -Apply` |
| `The 1.2.0 section in CHANGELOG.md is empty` | Add the release notes |
| `The Unreleased section in CHANGELOG.md is empty` | Add the release notes before `-Version` |
| `CHANGELOG.md is missing` | Create it with a `## Unreleased` section, or set `ChangelogFile = ''` |
| `-Ship needs a NAS share` | Set `NasRoot` in `release.settings.psd1`, for example `'\\nas\releases'` |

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
finish by hand - the artifact is already built and the tag is already pushed,
so nothing needs redoing:

```powershell
gh release create v1.2.0 release\rdirstat-1.2.0.zip release\rdirstat-1.2.0.zip.sha256 --title v1.2.0 --notes-file <path it prints>
```

The notes file stays in your temp directory until a publish succeeds.

## Verifying a published release

```powershell
gh release download v1.2.0 --repo jchimp/rust-dirstat --dir .\verify
cd .\verify
(Get-FileHash rdirstat-1.2.0.zip -Algorithm SHA256).Hash.ToLower()
Get-Content rdirstat-1.2.0.zip.sha256
```

The two strings should match.
