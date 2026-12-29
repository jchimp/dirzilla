#Requires -Version 5.1
<#
.SYNOPSIS
    Builds, tags and publishes a versioned release of this Rust project.

.DESCRIPTION
    One command, nine steps, in this order: version, preflight, tests, build,
    stage, package, tag, publish, done. Every release.ps1 in every one of my
    repos runs those same nine steps - only the build seam differs.

    Nothing happens without -Apply. Run any command without it to see exactly
    what a release would do; add -Apply once the report looks right.

    Cargo.toml is the source of truth for the version: [workspace.package]
    when it has one, otherwise [package]. -Version writes it, refreshes
    Cargo.lock and rolls the CHANGELOG. Commit that, then -Publish reads it.

    This runs cargo test, then builds the binary in release mode for each
    target in $Targets, all with --locked. A *-windows-msvc target builds
    with cargo build and the C runtime linked statically; any other target
    builds with cargo zigbuild. Each binary is run with --version where this
    machine can run it, to check that it carries the release version.

    $PackageMode 'zip' zips the binary of the one target with $ExtraPayload.
    'archives' makes one archive per target, a .zip for Windows and a .tar.gz
    for anything else, each with the binary, $ExtraPayload and the extra
    payload of its own kind ($ExtraPayloadWindows or $ExtraPayloadUnix).
    'artifacts' uploads each target's binary unzipped, named
    <ProjectName>-<version>-<target>. Publishing to crates.io is a separate
    decision and deliberately not done here - see BUILD.md.

.PARAMETER Version
    Prepare a release. Writes the version to Cargo.toml, refreshes Cargo.lock,
    rolls Unreleased in the CHANGELOG, prints the next commands and stops.
    Does not build. Cannot be combined with -Tag or -Publish.
    Prints the current version next to the new one. A value that is not
    x.y.z or x.y.z-prerelease always stops. A version that is not higher than
    the current one or the newest v* tag, or that is already tagged, stops
    unless -Force.

.PARAMETER Tag
    After a successful build, create the annotated git tag v<version>. Requires
    a clean working tree. Does not push.

.PARAMETER Publish
    Build, tag, push the tag, create the GitHub release, and upload the release
    files and their checksums as assets. Implies -Tag. Needs gh, authenticated.

.PARAMETER Ship
    Copy the release files and their .sha256 sidecars to
    <share>\<ProjectName>\<version>\ and check each copy's hash. The value is
    the NAS share, such as -Ship '\\nas\releases'. It is given here, not in
    release.settings.psd1, so no host name is committed. Without -Tag or -Publish, a
    build that already exists for this version is copied as it is, with no
    rebuild. -Force replaces a version folder already on the NAS.

.PARAMETER Apply
    Actually do the work. Without it the script writes, tags and publishes
    nothing.

.PARAMETER DryRun
    Accepted but redundant - a dry run is already the default.

.PARAMETER SkipTests
    Skip the test run. For iterating on this script, not for real releases.

.PARAMETER Force
    Replace an artifact that already exists for this version.
    With -Version, allows a version that is lower than or equal to the
    current one, or that git has already tagged.

.PARAMETER OutDir
    Where the zip or the archives land. Defaults to release/ at the repo root.

.PARAMETER ReleaseBranch
    Branch releases are cut from. Defaults to the remote's default branch.

.EXAMPLE
    .\scripts\release.ps1
    Rehearse a build at the current Cargo.toml version.

.EXAMPLE
    .\scripts\release.ps1 -Apply
    Build and package locally. Nothing is tagged or pushed.

.EXAMPLE
    .\scripts\release.ps1 -Version 1.2.0 -Apply
    Prepare 1.2.0: write the version, refresh Cargo.lock and roll the
    CHANGELOG. Commit and push next.

.EXAMPLE
    .\scripts\release.ps1 -Publish
    Rehearse the full release and print every step it would take.

.EXAMPLE
    .\scripts\release.ps1 -Publish -Apply
    Release the version that is already committed.

.EXAMPLE
    .\scripts\release.ps1 -Ship '\\nas\releases' -Apply
    Copy this version's build to the NAS. Builds it first only if needed.

.EXAMPLE
    .\scripts\release.ps1 -Publish -Ship '\\nas\releases' -Apply
    Release on GitHub, then copy the same files to the NAS.
#>
[CmdletBinding()]
param(
    # Prepare a release: write this version to the project's version file, roll
    # the CHANGELOG, then stop so the result can be committed. It never builds,
    # tags or publishes, and it cannot be combined with -Tag or -Publish.
    # Checked in the script body, not with ValidatePattern, so a bad value gets
    # a readable message instead of a parameter binding error.
    [string] $Version,

    # After a successful build, create the annotated git tag v<version>.
    [switch] $Tag,

    # Build, tag, push the tag, create the GitHub release, upload the assets.
    # Implies -Tag. Needs the gh CLI, authenticated.
    [switch] $Publish,

    # Copy the release assets to <Ship>\<ProjectName>\<version>\, where the
    # value is the NAS share, such as -Ship '\\nas\releases'. The share is
    # given here and not in release.settings.psd1, so an internal host name is
    # never committed to a repo that may be public. Combines with -Publish.
    # Alone, it ships the artifacts already built for this version and only
    # builds when there are none.
    [string] $Ship,

    # Actually do the work. Without it this is a rehearsal that writes nothing.
    [switch] $Apply,

    # Redundant: a dry run is already the default. Accepted so typing it still works.
    [switch] $DryRun,

    # Skip the test run. For iterating on this script, not for real releases.
    [switch] $SkipTests,

    # Allow overwriting an artifact that already exists for this version.
    [switch] $Force,

    # Directory the release zip is written to. Defaults to release/ at the repo
    # root - deliberately not dist/, which is where build output lives in most
    # ecosystems: an artifact directory that the build also wipes would delete
    # the previous release, and one the build fills would fold last release's
    # zip into this one.
    [string] $OutDir,

    # Branch releases are cut from. Defaults to the remote's default branch,
    # falling back to main. Only consulted with -Publish.
    [string] $ReleaseBranch
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# Safe by default: this script only writes, tags or publishes with -Apply.
# $DryRun adds nothing, since its behaviour is already the default. Everything
# below branches on $isDryRun, never on the raw parameters.
$isDryRun = -not $Apply

# Resolved here rather than as a param default: $PSScriptRoot is not reliably
# populated while param defaults are being evaluated under `powershell -File`.
$here     = Split-Path -Parent $MyInvocation.MyCommand.Path
$RepoRoot = (Resolve-Path (Join-Path $here '..')).Path
if (-not $OutDir) { $OutDir = Join-Path $RepoRoot 'release' }

# ---- SETTINGS SCHEMA ------------------------------------------------------
# A repo does not edit this. Its settings live in release.settings.psd1 next
# to this script, and this list says which keys that file may hold.
#
# A key with no Default is required. A key with a Default is optional and
# falls back to it when the settings file leaves it out. Keys added after
# settings files were already deployed must be optional, or every existing
# repo breaks on its next template update.
#
# ChangelogFile defaults to off here, while a new settings file sets it to
# CHANGELOG.md: a repo that never had the setting should not start failing
# -Publish because it has no CHANGELOG.
$SettingsSchema = @(
    @{ Name = 'ProjectName';      Type = 'string' }
    @{ Name = 'VersionFile';      Type = 'string' }
    @{ Name = 'ChangelogFile';    Type = 'string';   Default = '' }
    @{ Name = 'BinName';          Type = 'string';   Default = '' }
    @{ Name = 'Targets';          Type = 'string[]' }
    @{ Name = 'CargoArgs';        Type = 'string[]'; Default = @() }
    @{ Name = 'StaticCrt';        Type = 'bool';     Default = $true }
    @{ Name = 'VersionCheck';     Type = 'bool';     Default = $true }
    @{ Name = 'BuildDir';         Type = 'string' }
    @{ Name = 'ExtraPayload';     Type = 'string[]' }
    @{ Name = 'ExtraPayloadWindows'; Type = 'string[]'; Default = @() }
    @{ Name = 'ExtraPayloadUnix';    Type = 'string[]'; Default = @() }
    @{ Name = 'PackageMode';      Type = 'string' }
)
# ---------------------------------------------------------------------------

# ---------------------------------------------------------------------------
# Project settings
#
# Everything a repo changes lives in release.settings.psd1 next to this
# script. This script stays byte-identical to its template, so updating a repo
# is a plain file copy and audit.ps1 is a plain hash compare.
#
# Import-PowerShellDataFile accepts literal values only (strings, $true,
# $false, @() lists) and runs no code, so a settings file cannot do anything a
# settings file should not.
# ---------------------------------------------------------------------------

$SettingsFile = Join-Path $here 'release.settings.psd1'

function Import-ReleaseSettings {
    <#
        Reads the settings file and checks it against $SettingsSchema. Every
        problem is collected and reported together, the same way a rehearsal
        reports everything at once.

        A misspelled key is an error, not a silently ignored extra: with inline
        variables, a misspelled name made an unused variable and the option
        it meant to set quietly kept its default.
    #>
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][object[]]$Schema
    )

    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw ("No settings file at $Path. Copy release.settings.psd1 from the template " +
               "directory into the same folder as release.ps1 and fill it in.")
    }

    try { $data = Import-PowerShellDataFile -LiteralPath $Path }
    catch { throw "$Path is not a valid settings file: $($_.Exception.Message)" }

    $known = @{}
    foreach ($s in $Schema) { $known[$s.Name] = $s }

    # Keys that were settings once. Each gets its own message, so a repo that
    # takes a template update learns what to do instead of seeing "unknown".
    $removed = @{
        NasRoot = ("NasRoot is no longer a setting: a share name in a committed file " +
                   "leaks an internal host name. Delete it from this file and give the " +
                   "share on the command line instead: -Ship '\\nas\releases'.")
    }

    $problems = New-Object System.Collections.Generic.List[string]
    foreach ($key in $data.Keys) {
        if ($removed.ContainsKey($key)) {
            $problems.Add($removed[$key])
        }
        elseif (-not $known.ContainsKey($key)) {
            $problems.Add("Unknown setting '$key'. Check the spelling. This template accepts: " +
                          (($Schema | ForEach-Object { $_.Name }) -join ', ') + '.')
        }
    }

    $values = @{}
    foreach ($s in $Schema) {
        if (-not $data.ContainsKey($s.Name)) {
            # Optional keys are the ones added after settings files already
            # existed in repos. The default keeps those files working.
            if ($s.ContainsKey('Default')) { $values[$s.Name] = $s.Default }
            else { $problems.Add("Missing setting '$($s.Name)'. It is required.") }
            continue
        }

        $value = $data[$s.Name]
        switch ($s.Type) {
            'string' {
                if ($value -isnot [string]) {
                    $problems.Add("$($s.Name) must be a string in single quotes, such as '...'.")
                }
            }
            'bool' {
                if ($value -isnot [bool]) {
                    $problems.Add("$($s.Name) must be `$true or `$false.")
                }
            }
            'string[]' {
                # A bare string where a list was expected is unambiguous, so it
                # becomes a one-item list rather than an error.
                $items = @($value)
                if (@($items | Where-Object { $_ -isnot [string] }).Count -gt 0) {
                    $problems.Add("$($s.Name) must be a list of strings, such as @('a', 'b').")
                }
                else { $value = [string[]]$items }
            }
            default { throw "Schema error: $($s.Name) has unknown type '$($s.Type)'." }
        }
        $values[$s.Name] = $value
    }

    if ($problems.Count -gt 0) {
        throw ("Problems in ${Path}:`n  - " + ($problems -join "`n  - "))
    }
    return $values
}

$settings = Import-ReleaseSettings -Path $SettingsFile -Schema $SettingsSchema
foreach ($name in $settings.Keys) {
    # The rest of the script reads plain variables ($ProjectName, $BuildDir),
    # exactly as it did when the settings were assigned inline.
    Set-Variable -Name $name -Value $settings[$name]
}

# ---------------------------------------------------------------------------
# Shared helpers. Identical in every release.ps1 template - if you fix a bug
# here, fix it in templates/_src/shared/30-helpers.part and re-assemble.
# ---------------------------------------------------------------------------

function Write-Step { param([string]$Message) Write-Host "==> $Message" -ForegroundColor Cyan }
function Write-Note { param([string]$Message) Write-Host "    $Message" -ForegroundColor DarkGray }
function Write-Warn { param([string]$Message) Write-Host "  ! $Message" -ForegroundColor Yellow }

function Get-RepoPath {
    <# Resolves a repo-relative path and fails loudly if it is missing. #>
    param([Parameter(Mandatory)][string]$RelativePath)

    $full = Join-Path $RepoRoot $RelativePath
    if (-not (Test-Path -LiteralPath $full)) {
        throw "Required path is missing: $RelativePath"
    }
    return $full
}

function Invoke-Native {
    <#
        Runs a native command and checks its exit code.

        $ErrorActionPreference = 'Stop' turns anything a native command writes
        to stderr into a terminating error, and git, gh, npm and dotnet all
        write ordinary progress there on success. So drop to Continue for the
        call itself and judge the result by exit code, which is the only
        reliable signal.
    #>
    param(
        [Parameter(Mandatory)][scriptblock]$Command,
        [Parameter(Mandatory)][string]$What,
        [switch]$AllowFailure
    )

    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        # Send whatever the command prints straight to the console. Letting it
        # fall into this function's output stream would concatenate it with the
        # exit code returned below, so a caller comparing the result to 0 would
        # be comparing an array - and a successful command would look failed.
        & $Command | Out-Host
    }
    finally { $ErrorActionPreference = $previous }

    $code = if ($null -eq $LASTEXITCODE) { 0 } else { [int]$LASTEXITCODE }

    if (-not $AllowFailure -and $code -ne 0) {
        throw "$What failed with exit code $code."
    }
    return $code
}

function Get-GitOutput {
    <#
        Runs git and returns its trimmed stdout, or $null if the command
        failed. Never throws.

        Needed because plenty of legitimate git queries fail by design - a ref
        that does not exist, a repo with no origin/HEAD - and under
        $ErrorActionPreference = 'Stop' their stderr becomes a terminating
        error even with 2>$null. Asking a question should not be fatal.
    #>
    param([Parameter(Mandatory)][string[]]$Arguments)

    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        # Merge stderr into the pipeline and drop it. "2>$null" alone still
        # surfaces a NativeCommandError in Windows PowerShell; folding stderr
        # into objects and filtering them out is what actually silences it.
        $out = & git -C $RepoRoot @Arguments 2>&1 |
               Where-Object { $_ -isnot [System.Management.Automation.ErrorRecord] }

        if ($LASTEXITCODE -ne 0 -or $null -eq $out) { return $null }
        return ($out | Out-String).Trim()
    }
    finally { $ErrorActionPreference = $previous }
}

function Resolve-ReleaseBranch {
    <#
        Ask the remote what its default branch is rather than assuming 'main'.
        Many clones have no origin/HEAD, so fall back rather than fail.
    #>
    if ($script:ReleaseBranch) { return }

    $originHead = Get-GitOutput @('symbolic-ref', '--short', 'refs/remotes/origin/HEAD')
    $script:ReleaseBranch = if ($originHead) { $originHead -replace '^origin/', '' } else { 'main' }
}

function ConvertTo-RepoRelativePath {
    <# Strips the repo root off an absolute path. Anything else is returned as-is. #>
    param([Parameter(Mandatory)][string]$Path)

    if ([System.IO.Path]::IsPathRooted($Path) -and
        $Path.StartsWith($RepoRoot, [System.StringComparison]::OrdinalIgnoreCase)) {
        return $Path.Substring($RepoRoot.Length).TrimStart('\', '/')
    }
    return $Path
}

function Get-GhAssetArguments {
    <#
        Turns asset paths into arguments gh will actually accept.

        gh release create reads each asset as "path#label": everything after the
        first '#' is a display label for the upload, and there is no escape for
        a '#' that is part of the filename. So an artifact under a path like
        C:\Users\me\Source\C#\myapp is silently cut down to C:\Users\me\Source\C
        and gh reports it cannot find that file - after the tag is already
        pushed, which is the worst possible moment.

        gh runs with the repo root as its working directory, so passing
        repo-relative paths keeps any '#' in the parent directories out of the
        argument altogether.
    #>
    param([Parameter(Mandatory)][AllowEmptyCollection()][string[]]$Assets)

    $ghArgs = [System.Collections.Generic.List[string]]::new()

    foreach ($asset in $Assets) {
        $arg = ConvertTo-RepoRelativePath $asset

        if ($arg.Contains('#')) {
            throw ("Cannot upload $(Split-Path -Leaf $asset): the path gh would receive " +
                   "('$arg') contains a '#', which gh reads as the start of an asset " +
                   "display label rather than as part of the filename, and it has no " +
                   "escape for that. Put the artifact directory somewhere without a '#' " +
                   "in the name - -OutDir moves it.")
        }

        $ghArgs.Add($arg)
    }

    return $ghArgs.ToArray()
}

function Format-CommandArguments {
    <# Quotes arguments containing spaces, so a printed command is paste-able. #>
    param([Parameter(Mandatory)][AllowEmptyCollection()][string[]]$Arguments)

    return (($Arguments | ForEach-Object { if ($_ -match '\s') { "`"$_`"" } else { $_ } }) -join ' ')
}

function Assert-ArtifactDirIgnored {
    <#
        The directory artifacts are written to has to be gitignored, or the
        release dirties its own working tree: the zip lands there, git reports
        it as untracked, and the clean-tree check in the tagging step then
        refuses to tag - after the entire build has already run.

        Enforced only when a tag is actually being created, since that is the
        step it breaks. Otherwise it is a warning: building into a visible
        directory is untidy, not wrong.
    #>
    param(
        [Parameter(Mandatory)][AllowEmptyCollection()][string[]]$Paths,
        [Parameter(Mandatory)][bool]$Soft
    )

    # Not a repo, so there is no .gitignore for anything to be missing from.
    if (-not (Get-GitOutput @('rev-parse', '--git-dir'))) { return }

    foreach ($path in $Paths) {
        if (-not $path) { continue }

        # check-ignore wants a repo-relative path.
        $rel = ConvertTo-RepoRelativePath $path
        if (-not $rel) { continue }

        # Exit 0 and echoes the path when ignored; exit 1 and silent when not,
        # which Get-GitOutput reports as $null. The trailing slash matters: on
        # a first release the directory does not exist yet, git then treats a
        # bare 'dist' as a file, and the usual 'dist/' pattern does not match.
        if (Get-GitOutput @('check-ignore', "$rel/")) { continue }

        $msg = ("$rel is not gitignored. The release writes artifacts there, which makes " +
                "the working tree dirty, and -Tag then refuses to tag it - after the whole " +
                "build has run. Add it:`n" +
                "    Add-Content .gitignore '$rel/'")
        if ($Soft) { Write-Warn "would fail: $msg" } else { throw $msg }
    }
}

function Assert-ExtraPayload {
    <#
        Every entry in $ExtraPayload has to exist, checked before anything is
        built. A typo here would otherwise produce a quietly thinner zip that
        still looks like a successful release.

        $Entries is $ExtraPayload unless the caller has more than one list,
        as 'archives' mode does.
    #>
    param([string[]]$Entries = $ExtraPayload)

    foreach ($entry in $Entries) {
        $rel = $entry.TrimEnd('/', '\')
        if (-not $rel) { throw "Empty entry in the ExtraPayload list." }
        Get-RepoPath $rel | Out-Null
    }
    if (@($Entries).Count -gt 0) {
        Write-Note "$(@($Entries).Count) extra payload entries resolved"
    }
}

function Test-StartsWithShebang {
    <# True if the file starts with #!, which is how Linux knows it is a script. #>
    param([Parameter(Mandatory)][string]$Path)

    $stream = [System.IO.File]::Open($Path, [System.IO.FileMode]::Open,
                                     [System.IO.FileAccess]::Read, [System.IO.FileShare]::ReadWrite)
    try { return ($stream.ReadByte() -eq 0x23 -and $stream.ReadByte() -eq 0x21) }
    finally { $stream.Dispose() }
}

function Assert-UnixScriptLineEndings {
    <#
        Stops when a script bound for a .tar.gz has CRLF line ends. Linux
        reads the carriage return as part of the interpreter name, so
        "#!/bin/sh" fails with "bad interpreter" on the machine the archive
        was made for. Git on Windows checks files out with CRLF by default,
        so this is the usual state of an install.sh, not a rare one.

        Reported, not converted: the file in the repo is what is wrong, and a
        release that repaired it silently would hide that.
    #>
    param(
        [string[]]$Entries = @(),
        [switch]$Soft
    )

    $latin1 = [System.Text.Encoding]::GetEncoding(28591)

    foreach ($entry in $Entries) {
        $rel    = $entry.TrimEnd('/', '\')
        $source = Get-RepoPath $rel
        $files  = if (Test-Path -LiteralPath $source -PathType Container) {
            @(Get-ChildItem -LiteralPath $source -Recurse -File | ForEach-Object { $_.FullName })
        } else { @($source) }

        foreach ($file in $files) {
            if (-not (Test-StartsWithShebang -Path $file)) { continue }
            if (-not [System.IO.File]::ReadAllText($file, $latin1).Contains("`r`n")) { continue }

            $shown = ConvertTo-RepoRelativePath $file
            $msg = ("$shown is a script (it starts with #!) with CRLF line ends, so it will not " +
                    "run on Linux. Save it with LF line ends, and add a line such as " +
                    "'*.sh text eol=lf' to .gitattributes so git keeps it that way.")
            if ($Soft) { Write-Warn "would fail: $msg" } else { throw $msg }
        }
    }
}

function Assert-PublishReady {
    <#
        Checked before anything is built, so a missing prerequisite fails in
        two seconds rather than after a tag has already been created.

        On a dry run these are reported as warnings instead of throwing: the
        point of a rehearsal is to see the whole plan, including the parts you
        are not set up for yet. Problems accumulate rather than stopping at the
        first, so one rehearsal surfaces everything.
    #>
    param(
        [Parameter(Mandatory)][bool]$Soft,
        [Parameter(Mandatory)][string]$ArtifactDir
    )

    Resolve-ReleaseBranch

    $problems = [System.Collections.Generic.List[string]]::new()

    # Checked here, before the build, because the alternative is finding out
    # after the tag has been pushed - see Get-GhAssetArguments.
    $relArtifact = ConvertTo-RepoRelativePath $ArtifactDir
    if ($relArtifact.Contains('#')) {
        $problems.Add("Artifacts land in '$relArtifact', and gh reads a '#' in an asset path as " +
                      "the start of a display label, with no way to escape it. Move the artifact " +
                      "directory, or pass -OutDir to put it somewhere without a '#'.")
    }

    if (-not (Get-Command gh -ErrorAction SilentlyContinue)) {
        $problems.Add("-Publish needs the GitHub CLI. Install it, then run: gh auth login")
    }
    else {
        $authed = Invoke-Native -What 'gh auth status' -AllowFailure -Command { gh auth status *> $null }
        if ($authed -ne 0) {
            $problems.Add("-Publish needs an authenticated gh. Run: gh auth login")
        }
    }

    # Refresh the remote-tracking refs first, or 'behind' is measured against
    # whatever this clone last happened to see.
    $fetched = Invoke-Native -What 'git fetch' -AllowFailure -Command {
        git -C $RepoRoot fetch --quiet origin $ReleaseBranch 2>$null
    }
    if ($fetched -ne 0) {
        Write-Warn "could not fetch origin - branch checks use possibly stale refs"
    }

    # The release is cut from whatever commit gets tagged, so pin down exactly
    # which commit that is: the right branch, and level with its remote.
    $branch = Get-GitOutput @('rev-parse', '--abbrev-ref', 'HEAD')

    if ($branch -eq 'HEAD') {
        $problems.Add("Detached HEAD. Check out $ReleaseBranch before releasing.")
    }
    elseif ($branch -ne $ReleaseBranch) {
        $problems.Add("On branch '$branch', but releases are cut from '$ReleaseBranch'.`n" +
                      "    git switch $ReleaseBranch    (or pass -ReleaseBranch $branch)")
    }

    # Compare HEAD against the remote tip rather than asking whether HEAD is
    # merely an ancestor of it - being behind would pass that weaker test and
    # quietly ship stale code.
    $remoteRef = "origin/$ReleaseBranch"
    $localSha  = Get-GitOutput @('rev-parse', 'HEAD')
    $remoteSha = Get-GitOutput @('rev-parse', $remoteRef)

    if (-not $remoteSha) {
        $problems.Add("No $remoteRef. Push the branch first: git push -u origin $ReleaseBranch")
    }
    elseif ($localSha -ne $remoteSha) {
        # Which way are we out of step? The fix differs.
        $ahead  = [int](Get-GitOutput @('rev-list', '--count', "$remoteRef..HEAD"))
        $behind = [int](Get-GitOutput @('rev-list', '--count', "HEAD..$remoteRef"))

        if ($ahead -gt 0 -and $behind -gt 0) {
            $problems.Add("HEAD and $remoteRef have diverged ($ahead ahead, $behind behind). Reconcile before releasing.")
        }
        elseif ($ahead -gt 0) {
            $problems.Add("$ahead commit(s) not pushed. The release is cut from the tagged commit:`n" +
                          "    git push origin $ReleaseBranch")
        }
        else {
            $problems.Add("$behind commit(s) behind $remoteRef. You would release stale code:`n" +
                          "    git pull")
        }
    }

    if ($problems.Count -eq 0) {
        Write-Note "gh authenticated, HEAD is on the remote"
        return
    }

    if (-not $Soft) { throw ($problems -join "`n") }

    foreach ($p in $problems) { Write-Warn "would fail: $p" }
}

function New-StagingTree {
    <#
        Builds the exact tree that becomes the zip: the build output at the
        root, plus every $ExtraPayload entry. Staging rather than zipping the
        build directory in place means the archive holds what was declared and
        nothing else - no stray .pdb, no leftover from a previous build.

        A trailing slash on an $ExtraPayload entry means "recurse this
        directory", and it lands in the zip under its own name.

        $Payload is $ExtraPayload unless the caller has more than one list,
        as 'archives' mode does.

        The caller is responsible for removing the returned directory.
    #>
    param(
        [Parameter(Mandatory)][string]$BuildOutput,
        [string[]]$Payload = $ExtraPayload
    )

    $staging = Join-Path ([System.IO.Path]::GetTempPath()) ("release-" + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $staging -Force | Out-Null

    try {
        if (-not (Test-Path -LiteralPath $BuildOutput)) {
            throw "The build reported success but produced nothing at $BuildOutput."
        }
        Copy-Item -Path (Join-Path $BuildOutput '*') -Destination $staging -Recurse -Force

        foreach ($entry in $Payload) {
            $isDir  = $entry -match '[/\\]$'
            $rel    = $entry.TrimEnd('/', '\')
            $source = Get-RepoPath $rel
            $dest   = Join-Path $staging (Split-Path -Leaf $rel)

            if ($isDir) {
                Copy-Item -LiteralPath $source -Destination $dest -Recurse -Force
            }
            else {
                Copy-Item -LiteralPath $source -Destination $dest -Force
            }
        }
    }
    catch {
        Remove-Item -LiteralPath $staging -Recurse -Force -ErrorAction SilentlyContinue
        throw
    }

    return $staging
}

function New-ReleaseZip {
    <#
        Not Compress-Archive, for two reasons that each cost a release run to
        find. It opens each entry without FileShare.Read, so anything holding a
        file open - Dropbox indexing the folder, an antivirus scan, a
        just-tested process still tearing down - fails the archive. Worse, it
        reports that as a *non-terminating* error, which sails straight past
        $ErrorActionPreference = 'Stop' and leaves the script exiting 0 with no
        zip.

        Not ZipFile::CreateFromDirectory either, for a third reason: on .NET
        Framework it writes entry names with the platform separator, so a
        nested path is stored as "config\app.conf". Windows tools cope; unzip
        on macOS and Linux treats the backslash as part of the filename and
        drops the whole tree into one oddly named file. The zip spec says
        forward slashes, so the entries are added one at a time and named
        explicitly here.
    #>
    param(
        [Parameter(Mandatory)][string]$SourceDir,
        [Parameter(Mandatory)][string]$ZipPath
    )

    if (Test-Path -LiteralPath $ZipPath) { Remove-Item -LiteralPath $ZipPath -Force }

    # Both assemblies: ZipFile and ZipFileExtensions live in the FileSystem
    # one, ZipArchive and ZipArchiveMode in the other. Loading only the first
    # fails at the ZipArchiveMode reference with a TypeNotFound.
    Add-Type -AssemblyName System.IO.Compression
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $level  = [System.IO.Compression.CompressionLevel]::Optimal
    $prefix = (Resolve-Path -LiteralPath $SourceDir).Path.TrimEnd('\', '/') + [System.IO.Path]::DirectorySeparatorChar
    $files  = @(Get-ChildItem -LiteralPath $SourceDir -Recurse -File)

    if ($files.Count -eq 0) { throw "Nothing to package: $SourceDir is empty." }

    $attempt = 0
    while ($true) {
        $attempt++
        try {
            $archive = [System.IO.Compression.ZipFile]::Open(
                $ZipPath, [System.IO.Compression.ZipArchiveMode]::Create)
            try {
                foreach ($file in $files) {
                    $entryName = $file.FullName.Substring($prefix.Length).Replace('\', '/')
                    [System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
                        $archive, $file.FullName, $entryName, $level) | Out-Null
                }
            }
            finally { $archive.Dispose() }
            break
        }
        catch [System.IO.IOException] {
            if (Test-Path -LiteralPath $ZipPath) { Remove-Item -LiteralPath $ZipPath -Force }
            if ($attempt -ge 5) { throw "Could not package after $attempt attempts: $($_.Exception.Message)" }
            Write-Warn "packaging attempt $attempt hit a locked file; retrying in 3s"
            Start-Sleep -Seconds 3
        }
    }

    # Belt and braces: the step above must not be able to report success
    # without producing a file.
    if (-not (Test-Path -LiteralPath $ZipPath)) {
        throw "Packaging reported success but $ZipPath does not exist."
    }
}

function New-TarHeader {
    <#
        One 512-byte ustar header. The name is stored as UTF-8. A name over
        100 bytes is split at a slash into the prefix field (155 bytes) and
        the name field, which is as far as ustar goes.
    #>
    param(
        [Parameter(Mandatory)][string]$Name,
        [Parameter(Mandatory)][long]$Size,
        [Parameter(Mandatory)][string]$Mode,
        [Parameter(Mandatory)][long]$MTime
    )

    $utf8   = New-Object System.Text.UTF8Encoding($false)
    $ascii  = [System.Text.Encoding]::ASCII
    $name   = $Name
    $prefix = ''

    if ($utf8.GetByteCount($name) -gt 100) {
        $split = -1
        for ($i = $Name.IndexOf('/'); $i -ge 0; $i = $Name.IndexOf('/', $i + 1)) {
            if ($utf8.GetByteCount($Name.Substring(0, $i)) -le 155 -and
                $utf8.GetByteCount($Name.Substring($i + 1)) -le 100) { $split = $i; break }
        }
        if ($split -lt 0) { throw "Path is too long for a tar archive: $Name" }
        $prefix = $Name.Substring(0, $split)
        $name   = $Name.Substring($split + 1)
    }
    if ($Size -ge 8GB) { throw "File is too large for a tar archive: $Name" }

    $header = New-Object byte[] 512
    $fields = @(
        @{ At = 0;   Bytes = $utf8.GetBytes($name) }
        @{ At = 100; Bytes = $ascii.GetBytes($Mode.PadLeft(7, '0')) }
        @{ At = 108; Bytes = $ascii.GetBytes('0000000') }                                    # uid
        @{ At = 116; Bytes = $ascii.GetBytes('0000000') }                                    # gid
        @{ At = 124; Bytes = $ascii.GetBytes([Convert]::ToString($Size, 8).PadLeft(11, '0')) }
        @{ At = 136; Bytes = $ascii.GetBytes([Convert]::ToString($MTime, 8).PadLeft(11, '0')) }
        @{ At = 148; Bytes = $ascii.GetBytes('        ') }                                   # checksum, as spaces for now
        @{ At = 156; Bytes = $ascii.GetBytes('0') }                                          # a regular file
        @{ At = 257; Bytes = $ascii.GetBytes('ustar') }
        @{ At = 263; Bytes = $ascii.GetBytes('00') }
        @{ At = 345; Bytes = $utf8.GetBytes($prefix) }
    )
    foreach ($f in $fields) { [Array]::Copy($f.Bytes, 0, $header, $f.At, $f.Bytes.Length) }

    $sum = 0
    foreach ($b in $header) { $sum += $b }
    $check = $ascii.GetBytes([Convert]::ToString($sum, 8).PadLeft(6, '0'))
    [Array]::Copy($check, 0, $header, 148, 6)
    $header[154] = 0
    $header[155] = 0x20

    return ,$header
}

function New-ReleaseTarGz {
    <#
        Writes $SourceDir as a .tar.gz, for a release that Linux or macOS
        unpacks.

        Written here, not with tar.exe, because of the execute bit. Windows
        has no such bit, so tar.exe stores a Linux binary as a plain file and
        it fails with "Permission denied" until someone runs chmod. Here the
        mode is chosen per file: 755 for the names in $Executable and for any
        file that starts with #!, 644 for the rest.

        Owner and group are 0 with no names, so an unpack as root gives root
        the files and an unpack as anyone else gives them to that user.
    #>
    param(
        [Parameter(Mandatory)][string]$SourceDir,
        [Parameter(Mandatory)][string]$TarPath,

        # Entry names (forward slashes, relative to $SourceDir) to mark 755.
        [string[]]$Executable = @()
    )

    if (Test-Path -LiteralPath $TarPath) { Remove-Item -LiteralPath $TarPath -Force }

    $prefix = (Resolve-Path -LiteralPath $SourceDir).Path.TrimEnd('\', '/') + [System.IO.Path]::DirectorySeparatorChar
    $files  = @(Get-ChildItem -LiteralPath $SourceDir -Recurse -File | Sort-Object FullName)
    $epoch  = New-Object System.DateTime(1970, 1, 1, 0, 0, 0, [System.DateTimeKind]::Utc)

    if ($files.Count -eq 0) { throw "Nothing to package: $SourceDir is empty." }

    $attempt = 0
    while ($true) {
        $attempt++
        try {
            $out  = [System.IO.File]::Open($TarPath, [System.IO.FileMode]::Create)
            $gzip = New-Object System.IO.Compression.GZipStream(
                        $out, [System.IO.Compression.CompressionLevel]::Optimal)
            try {
                foreach ($file in $files) {
                    $entryName = $file.FullName.Substring($prefix.Length).Replace('\', '/')
                    $mode = if ($Executable -ccontains $entryName -or
                                (Test-StartsWithShebang -Path $file.FullName)) { '755' } else { '644' }

                    $src = [System.IO.File]::Open($file.FullName, [System.IO.FileMode]::Open,
                                                 [System.IO.FileAccess]::Read, [System.IO.FileShare]::Read)
                    try {
                        # The size comes from the open stream, so the header
                        # cannot disagree with the bytes that follow it.
                        $size  = $src.Length
                        $mtime = [long]($file.LastWriteTimeUtc - $epoch).TotalSeconds
                        [byte[]]$header = New-TarHeader -Name $entryName -Size $size -Mode $mode -MTime $mtime
                        $gzip.Write($header, 0, 512)
                        $src.CopyTo($gzip)
                    }
                    finally { $src.Dispose() }

                    # Each file is padded to a whole 512-byte block.
                    $pad = (512 - ($size % 512)) % 512
                    if ($pad -gt 0) { $gzip.Write((New-Object byte[] $pad), 0, $pad) }
                }
                # Two empty blocks mark the end of the archive.
                $gzip.Write((New-Object byte[] 1024), 0, 1024)
            }
            finally {
                $gzip.Dispose()
                $out.Dispose()
            }
            break
        }
        catch [System.IO.IOException] {
            if (Test-Path -LiteralPath $TarPath) { Remove-Item -LiteralPath $TarPath -Force }
            if ($attempt -ge 5) { throw "Could not package after $attempt attempts: $($_.Exception.Message)" }
            Write-Warn "packaging attempt $attempt hit a locked file; retrying in 3s"
            Start-Sleep -Seconds 3
        }
    }

    if (-not (Test-Path -LiteralPath $TarPath)) {
        throw "Packaging reported success but $TarPath does not exist."
    }
}

function Set-ManifestText {
    <#
        Writes a version-bumped manifest back to disk, preserving whether the
        file had a byte order mark.

        Not Set-Content -Encoding UTF8, which in Windows PowerShell 5.1 means
        UTF-8 *with* a BOM. That is not cosmetic: electron-builder's Go-based
        app-builder rejects a package.json starting with one outright -
        "readObjectStart: expect { or n" - and it upsets enough other non-.NET
        tooling that a version bump should never introduce one.

        Preserving rather than always stripping, because re-encoding a file the
        project deliberately saved with a BOM is not this script's decision to
        make.
    #>
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][string]$Text
    )

    $existing = [System.IO.File]::ReadAllBytes($Path)
    $hadBom   = $existing.Length -ge 3 -and
                $existing[0] -eq 0xEF -and $existing[1] -eq 0xBB -and $existing[2] -eq 0xBF

    if ($hadBom) {
        Write-Warn ("$(Split-Path -Leaf $Path) already has a byte order mark, which is kept. " +
                    "Some non-.NET tooling refuses to parse it - strip it if a build complains.")
    }

    [System.IO.File]::WriteAllText($Path, $Text, (New-Object System.Text.UTF8Encoding($hadBom)))
}

function Read-ChangelogLines {
    <#
        Returns the changelog split into lines, or throws if it is missing.

        Read as UTF-8 explicitly: Get-Content in PS 5.1 decodes a BOM-less file
        as CP-1252, which would mangle any non-ASCII text in the release notes.
    #>
    $path = Join-Path $RepoRoot $ChangelogFile
    if (-not (Test-Path -LiteralPath $path)) {
        throw ("$ChangelogFile is missing. Create it with a '## Unreleased' section, or set " +
               "ChangelogFile = '' in release.settings.psd1 to turn this check off.")
    }
    return ,([System.IO.File]::ReadAllText($path, [System.Text.Encoding]::UTF8) -split '\r?\n')
}

function Get-ChangelogHeadings {
    <#
        Finds the '## ' headings in the changelog, newest first. Each has Line
        (0-based), Version ($null if none) and Unreleased.

        Accepts '## 1.2.0', '## [1.2.0]', '## v1.2.0', with anything after them,
        such as a date. Any heading with the word 'unreleased' is the pending
        section, including '## 1.2.0 (unreleased)'. Lines inside a code fence
        are skipped, because a shell comment there looks exactly like a heading.
    #>
    param([Parameter(Mandatory)][AllowEmptyString()][string[]]$Lines)

    $headings = [System.Collections.Generic.List[object]]::new()
    $inFence  = $false

    for ($i = 0; $i -lt $Lines.Count; $i++) {
        if ($Lines[$i] -match '^\s*(```|~~~)') { $inFence = -not $inFence; continue }
        if ($inFence -or $Lines[$i] -notmatch '^##\s') { continue }

        $unreleased = $Lines[$i] -match '\bunreleased\b'
        $found      = $null
        if (-not $unreleased -and
            $Lines[$i] -match '^##\s+\[?v?(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)\]?(?:\s|$)') {
            $found = $Matches[1]
        }

        $headings.Add([pscustomobject]@{ Line = $i; Version = $found; Unreleased = $unreleased })
    }

    return ,$headings.ToArray()
}

function Get-ChangelogSectionText {
    <# The trimmed text under one heading, up to the next heading or the end. #>
    param(
        [Parameter(Mandatory)][AllowEmptyString()][string[]]$Lines,
        [Parameter(Mandatory)][object[]]$Headings,
        [Parameter(Mandatory)][object]$Heading
    )

    $next = @($Headings | Where-Object { $_.Line -gt $Heading.Line } | Select-Object -First 1)
    $last = if ($next.Count -gt 0) { $next[0].Line - 1 } else { $Lines.Count - 1 }
    if ($last -le $Heading.Line) { return '' }

    return ($Lines[($Heading.Line + 1)..$last] -join "`n").Trim()
}

function Get-ChangelogNotes {
    <#
        Resolves the manifest against the changelog, and returns the release
        notes. The manifest owns the number and the changelog owns the notes,
        so neither wins a disagreement: the script stops and names both files.

        Compared with the newest heading, not just any heading, which also
        catches a changelog that has moved on ahead of the manifest.

        Returns $null when the changelog is off, or with -Soft when a problem
        was reported as a warning.
    #>
    param(
        [Parameter(Mandatory)][string]$ReleaseVersion,
        [Parameter(Mandatory)][bool]$Soft
    )

    if (-not $ChangelogFile) {
        Write-Note "changelog check off - GitHub will generate the release notes"
        return $null
    }

    try {
        $lines    = Read-ChangelogLines
        $headings = Get-ChangelogHeadings -Lines $lines
        $versions = @($headings | Where-Object { $_.Version })
        $newest   = if ($versions.Count -gt 0) { $versions[0] } else { $null }

        if (-not $newest) {
            throw ("$ChangelogFile has no version section, but $VersionFile says $ReleaseVersion. " +
                   "Run: .\scripts\release.ps1 -Version $ReleaseVersion -Apply")
        }
        if ($newest.Version -ne $ReleaseVersion) {
            throw ("$ChangelogFile newest version is $($newest.Version), but $VersionFile says " +
                   "$ReleaseVersion. Update one so they match.")
        }

        $notes = Get-ChangelogSectionText -Lines $lines -Headings $headings -Heading $newest
        if (-not $notes) {
            throw "The $ReleaseVersion section in $ChangelogFile is empty. Add the release notes."
        }
    }
    catch {
        if (-not $Soft) { throw }
        Write-Warn "would fail: $($_.Exception.Message)"
        return $null
    }

    Write-Note "$ChangelogFile section for $ReleaseVersion found"
    return $notes
}

function Get-RolledChangelog {
    <#
        Works out the changelog for a new version and writes nothing, so that a
        problem stops -Version before any file has changed.

        Returns the new file text, or $null if there is nothing to write: the
        changelog is off, the version section already exists, or -Soft reported
        a problem as a warning.

        A fresh empty '## Unreleased' goes above the new section, so the next
        release has somewhere to collect notes without a hand edit.
    #>
    param(
        [Parameter(Mandatory)][string]$NewVersion,
        [Parameter(Mandatory)][bool]$Soft
    )

    if (-not $ChangelogFile) { return $null }

    try {
        $lines    = Read-ChangelogLines
        $headings = Get-ChangelogHeadings -Lines $lines
        $pending  = @($headings | Where-Object { $_.Unreleased } | Select-Object -First 1)
        $section  = @($headings | Where-Object { $_.Version -eq $NewVersion })

        if ($section.Count -gt 0) {
            Write-Note "$ChangelogFile already has a $NewVersion section - left as it is"
            if ($pending.Count -gt 0 -and
                (Get-ChangelogSectionText -Lines $lines -Headings $headings -Heading $pending[0])) {
                Write-Warn "$ChangelogFile has entries under Unreleased that will not ship in $NewVersion"
            }
            return $null
        }

        if ($pending.Count -eq 0) {
            throw ("$ChangelogFile has no '## Unreleased' section and no $NewVersion section. " +
                   "Add one of them with the release notes.")
        }
        if (-not (Get-ChangelogSectionText -Lines $lines -Headings $headings -Heading $pending[0])) {
            throw "The Unreleased section in $ChangelogFile is empty. Add the release notes."
        }
    }
    catch {
        if (-not $Soft) { throw }
        Write-Warn "would fail: $($_.Exception.Message)"
        return $null
    }

    $today = Get-Date -Format 'yyyy-MM-dd'
    $lines[$pending[0].Line] = "## Unreleased`n`n## $NewVersion ($today)"

    # Keep the file's own line endings, so the diff is only the changed lines.
    $raw = [System.IO.File]::ReadAllText((Join-Path $RepoRoot $ChangelogFile), [System.Text.Encoding]::UTF8)
    $eol = if ($raw.Contains("`r`n")) { "`r`n" } else { "`n" }
    return (($lines -join "`n") -replace "`n", $eol)
}

function Write-ReleaseNotesFile {
    <#
        Saves the notes for gh --notes-file and returns the path. Outside the
        repo so it cannot dirty the tree, and as UTF-8 with no BOM so the first
        line of the notes cannot pick up a stray character on GitHub.
    #>
    param(
        [Parameter(Mandatory)][string]$TagName,
        [Parameter(Mandatory)][string]$Notes
    )

    $path = Join-Path ([System.IO.Path]::GetTempPath()) "$ProjectName-$TagName-notes.md"
    [System.IO.File]::WriteAllText($path, $Notes, (New-Object System.Text.UTF8Encoding($false)))
    return $path
}

function New-ChecksumSidecar {
    <#
        Writes "<hash>  <filename>" beside the file, in the format sha256sum -c
        and CertUtil-adjacent tooling expect - two spaces, and the bare
        filename rather than a path, so verification works from whatever
        directory the file was downloaded into.
    #>
    param([Parameter(Mandatory)][string]$FilePath)

    $name = Split-Path -Leaf $FilePath
    $hash = (Get-FileHash -LiteralPath $FilePath -Algorithm SHA256).Hash.ToLowerInvariant()
    Set-Content -LiteralPath "$FilePath.sha256" -Value "$hash  $name" -Encoding ASCII

    $sizeMb = [math]::Round((Get-Item -LiteralPath $FilePath).Length / 1MB, 2)
    Write-Note "$name  ($sizeMb MB)"
    Write-Note "  sha256 $hash"

    return "$FilePath.sha256"
}

# x.y.z with an optional -prerelease. The same pattern every seam's
# Get-ProjectVersion accepts, so -Version can never write a version the next
# run refuses to read.
$SemVerPattern = '^\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$'

function Split-SemVer {
    <# The numeric core (three bigints) and the prerelease identifiers (empty when none). #>
    param([Parameter(Mandatory)][string]$Value)

    # Assigned, never emitted from an if-statement: PowerShell unrolls a
    # statement's output, which turns @() into $null and @('beta') into 'beta'.
    $pre  = @()
    $core = $Value
    $dash = $Value.IndexOf('-')
    if ($dash -ge 0) {
        $core = $Value.Substring(0, $dash)
        $pre  = $Value.Substring($dash + 1).Split('.')
    }

    # bigint, not int: '1.0.99999999999' passes the pattern and would
    # overflow an int with an unhelpful error.
    return [pscustomobject]@{
        Core = @($core.Split('.') | ForEach-Object { [bigint]::Parse($_) })
        Pre  = $pre
    }
}

function Compare-SemVer {
    <#
        -1, 0 or 1 as Left is lower than, equal to or higher than Right, by
        SemVer precedence: the numeric core first, then a prerelease sorts
        below its release (1.3.0-beta < 1.3.0), then prerelease identifiers
        left to right, numbers numerically and below any text. A plain string
        compare gets both 1.10.0 vs 1.9.0 and 1.3.0-beta vs 1.3.0 wrong.
    #>
    param([Parameter(Mandatory)][string]$Left, [Parameter(Mandatory)][string]$Right)

    $a = Split-SemVer $Left
    $b = Split-SemVer $Right

    for ($i = 0; $i -lt 3; $i++) {
        if ($a.Core[$i] -lt $b.Core[$i]) { return -1 }
        if ($a.Core[$i] -gt $b.Core[$i]) { return 1 }
    }

    if ($a.Pre.Count -eq 0 -and $b.Pre.Count -eq 0) { return 0 }
    if ($a.Pre.Count -eq 0) { return 1 }
    if ($b.Pre.Count -eq 0) { return -1 }

    $shared = [math]::Min($a.Pre.Count, $b.Pre.Count)
    for ($i = 0; $i -lt $shared; $i++) {
        $x = $a.Pre[$i]
        $y = $b.Pre[$i]
        $xNumeric = $x -match '^\d+$'
        $yNumeric = $y -match '^\d+$'

        if ($xNumeric -and $yNumeric) {
            $xv = [bigint]::Parse($x)
            $yv = [bigint]::Parse($y)
            if ($xv -lt $yv) { return -1 }
            if ($xv -gt $yv) { return 1 }
        }
        elseif ($xNumeric) { return -1 }
        elseif ($yNumeric) { return 1 }
        else {
            $c = [string]::CompareOrdinal($x, $y)
            if ($c -ne 0) { return [math]::Sign($c) }
        }
    }
    return [math]::Sign($a.Pre.Count - $b.Pre.Count)
}

function Get-VersionBumpLabel {
    <# Names the kind of bump from From to To. Only meaningful when To is higher. #>
    param([Parameter(Mandatory)][string]$From, [Parameter(Mandatory)][string]$To)

    $a     = Split-SemVer $From
    $b     = Split-SemVer $To
    $parts = @('major', 'minor', 'patch')

    for ($i = 0; $i -lt 3; $i++) {
        if ($a.Core[$i] -ne $b.Core[$i]) {
            if ($b.Pre.Count -gt 0) { return "$($parts[$i]) bump, prerelease" }
            return "$($parts[$i]) bump"
        }
    }
    # Same core and To is higher, so From was a prerelease.
    if ($b.Pre.Count -eq 0) { return 'prerelease to release' }
    return 'prerelease bump'
}

function Get-VersionTagProblems {
    <#
        Checks git tags for -Version, so a version that has already shipped,
        or that sits below one that has, is caught when it is prepared - not
        after the commit, when -Tag refuses it. Local and remote tags are read
        separately, because a tag deleted on one side often survives on the
        other. Returns the problems; the caller decides whether they stop.
    #>
    param([Parameter(Mandatory)][string]$NewVersion)

    $problems = [System.Collections.Generic.List[string]]::new()
    $tagName  = "v$NewVersion"

    if (-not (Get-Command git -ErrorAction SilentlyContinue)) {
        Write-Warn "git is not on PATH, so tags were not checked"
        return
    }
    if ($null -eq (Get-GitOutput @('rev-parse', '--git-dir'))) {
        Write-Warn "not a git repository, so tags were not checked"
        return
    }

    $local = @()
    $out = Get-GitOutput @('tag', '--list', 'v*')
    if ($out) { $local = @($out -split "`r?`n" | ForEach-Object { $_.Trim() } | Where-Object { $_ }) }

    # $null means the remote was not checked, @() that it has no v* tags.
    $remote = $null
    if (Get-GitOutput @('remote', 'get-url', 'origin')) {
        $out = Get-GitOutput @('ls-remote', '--tags', '--refs', 'origin')
        if ($out) {
            $remote = @($out -split "`r?`n" |
                        ForEach-Object { ($_ -split "`t")[-1] -replace '^refs/tags/', '' } |
                        Where-Object { $_ -like 'v*' })
        }
        elseif (Get-GitOutput @('ls-remote', '--heads', 'origin')) {
            # Reachable, just no tags. Empty output alone cannot tell these
            # apart from a remote that could not be reached.
            $remote = @()
        }
        else {
            Write-Warn "could not reach origin, so only local tags were checked"
        }
    }

    $inLocal  = $local -contains $tagName
    $inRemote = ($null -ne $remote) -and ($remote -contains $tagName)

    if ($inLocal -and $inRemote) {
        $problems.Add("Tag $tagName already exists locally and on origin, so $NewVersion has " +
                      "already been released. Pick a higher version.")
    }
    elseif ($inRemote) {
        $problems.Add("Tag $tagName already exists on origin, so $NewVersion has already been " +
                      "released. Pick a higher version.")
    }
    elseif ($inLocal) {
        $problems.Add("Tag $tagName exists locally but not on origin. If that release was " +
                      "abandoned, remove it:`n    git tag -d $tagName")
    }

    $all = @($local)
    if ($remote) { $all += $remote }

    $newest = $null
    foreach ($t in ($all | Select-Object -Unique)) {
        $v = $t.Substring(1)
        if ($v -notmatch $SemVerPattern) { continue }
        if ($null -eq $newest -or (Compare-SemVer -Left $v -Right $newest) -gt 0) { $newest = $v }
    }

    $free = if ($inLocal -or $inRemote) { 'taken' } else { 'free' }
    if ($newest) {
        Write-Note "tags:    newest is v$newest, $tagName is $free"
        if ((Compare-SemVer -Left $NewVersion -Right $newest) -lt 0) {
            $problems.Add("$NewVersion is lower than the newest tag, v$newest. Pick a version above it.")
        }
    }
    else {
        Write-Note "tags:    none yet, $tagName is $free"
    }

    return $problems.ToArray()
}

function Assert-VersionChange {
    <#
        Shows the current and the new version, and checks the new one before
        -Version writes anything. A malformed version always stops. A version
        that is not higher than the current one, is below the newest tag, or
        is already tagged stops unless -Force. A dry run reports those
        instead, so one rehearsal shows everything, as the other checks do.
    #>
    param(
        [Parameter(Mandatory)][string]$NewVersion,
        [switch]$Soft
    )

    if ($NewVersion -notmatch $SemVerPattern) {
        $hint = ''
        if ($NewVersion -match '^[vV]\d') { $hint = " Drop the leading 'v': the tag adds it." }
        throw ("'$NewVersion' is not a valid version. Use x.y.z or x.y.z-prerelease, for " +
               "example 1.3.0 or 1.3.0-beta.1.$hint")
    }

    $problems = [System.Collections.Generic.List[string]]::new()

    # An unreadable current version does not stop -Version, because -Version
    # is how that file gets fixed. Set-ProjectVersion still fails if the
    # field is missing altogether.
    $current = $null
    try { $current = Get-ProjectVersion }
    catch { Write-Note "current: unreadable - $($_.Exception.Message)" }

    if ($current) {
        Write-Note "current: $current (from $VersionFile)"
        $order = Compare-SemVer -Left $NewVersion -Right $current
        if ($order -gt 0) {
            Write-Note "new:     $NewVersion ($(Get-VersionBumpLabel -From $current -To $NewVersion))"
        }
        elseif ($order -eq 0) {
            Write-Note "new:     $NewVersion (no change)"
            $problems.Add("$VersionFile is already at $NewVersion. Pick a higher version.")
        }
        else {
            Write-Note "new:     $NewVersion (LOWER than current)"
            $problems.Add("$NewVersion is lower than the current $current in $VersionFile. " +
                          "Pick a higher version.")
        }
    }
    else {
        Write-Note "new:     $NewVersion"
    }

    foreach ($p in @(Get-VersionTagProblems -NewVersion $NewVersion)) { $problems.Add($p) }

    if ($problems.Count -eq 0) { return }

    if ($Force) {
        foreach ($p in $problems) { Write-Warn "-Force, going ahead anyway: $p" }
        return
    }
    if ($Soft) {
        foreach ($p in $problems) { Write-Warn "would fail: $p" }
        Write-Warn "Add -Force to go ahead anyway."
        return
    }
    throw (($problems -join "`n") + "`nRe-run with -Force to go ahead anyway.")
}

function New-ReleaseTag {
    param(
        [Parameter(Mandatory)][string]$TagName,
        [Parameter(Mandatory)][bool]$WhatIf
    )

    if (-not (Get-Command git -ErrorAction SilentlyContinue)) {
        throw "-Tag was requested but git is not on PATH."
    }

    # As with the publish checks: a dry run reports these rather than stopping,
    # so one rehearsal surfaces everything standing between you and a release.
    $problems = [System.Collections.Generic.List[string]]::new()

    $status = Get-GitOutput @('status', '--porcelain')
    if ($status) {
        $problems.Add("-Tag requires a clean working tree. Commit or stash first:`n$status")
    }

    # Local and remote tags are separate things, and deleting a release on
    # GitHub leaves the local tag behind. Report which copy is in the way, so
    # the fix is not a guess.
    $localTag = [bool](Get-GitOutput @('tag', '--list', $TagName))

    $remoteTag = $false
    if (Get-GitOutput @('remote')) {
        # Distinguish "no such tag" from "could not ask": both come back empty,
        # but only one of them means the tag is free to use.
        $reachable = Get-GitOutput @('ls-remote', '--exit-code', '--tags', 'origin', $TagName)
        if ($reachable) {
            $remoteTag = $true
        }
        elseif ($null -eq (Get-GitOutput @('ls-remote', '--heads', 'origin'))) {
            $problems.Add("Could not reach the remote to check whether tag $TagName is free.")
        }
    }

    if ($localTag -and $remoteTag) {
        $problems.Add("Tag $TagName already exists locally and on the remote. Pick another version, or:`n" +
                      "    gh release delete $TagName --cleanup-tag --yes`n" +
                      "    git tag -d $TagName")
    }
    elseif ($localTag) {
        $problems.Add("Tag $TagName exists locally but not on the remote. If you deleted it on GitHub, " +
                      "remove the local copy too:`n    git tag -d $TagName")
    }
    elseif ($remoteTag) {
        $problems.Add("Tag $TagName already exists on the remote. Pick another version, or:`n" +
                      "    gh release delete $TagName --cleanup-tag --yes")
    }

    if ($problems.Count -gt 0) {
        if (-not $WhatIf) { throw ($problems -join "`n") }
        foreach ($p in $problems) { Write-Warn "would fail: $p" }
    }

    if ($WhatIf) {
        Write-Note "would create annotated tag $TagName"
        return
    }

    Invoke-Native -What "git tag $TagName" -Command {
        git -C $RepoRoot tag -a $TagName -m "Release $TagName"
    } | Out-Null
    Write-Note "created annotated tag $TagName"
}

function Publish-Release {
    param(
        [Parameter(Mandatory)][string]$TagName,

        # AllowEmptyCollection because a rehearsal in 'artifacts' mode has
        # nothing to list: the installers do not exist until something is
        # actually built. A mandatory [string[]] rejects an empty array before
        # the function body ever runs, which turned an ordinary dry run into a
        # parameter binding error.
        [Parameter(Mandatory)][AllowEmptyCollection()][string[]]$Assets,

        # The release notes. Empty means GitHub generates them.
        [string]$Notes,

        [Parameter(Mandatory)][bool]$WhatIf
    )

    if ($WhatIf) {
        Write-Note "would push $TagName and create the GitHub release"
        if ($Notes) { Write-Note "  notes: the $ChangelogFile section" }
        if ($Assets.Count -eq 0) {
            Write-Note "  assets: none yet - nothing is built, so this rehearsal cannot name them"
            Write-Note "  run with -Apply, or build first, to see the real list"
        }
        foreach ($a in $Assets) { Write-Note "  asset: $(Split-Path -Leaf $a)" }
        return
    }

    # A release with no downloads is worse than no release: it looks published.
    if ($Assets.Count -eq 0) {
        throw "Refusing to publish $TagName with no assets. The build produced nothing to upload."
    }

    Write-Note "pushing $TagName"
    $pushExit = Invoke-Native -What "git push origin $TagName" -AllowFailure -Command {
        git -C $RepoRoot push origin $TagName
    }
    if ($pushExit -ne 0) {
        throw ("Pushing the tag $TagName failed with exit code $pushExit. The tag exists " +
               "locally but not on the remote, and no release was created - so nothing is " +
               "half-published.`n" +
               "Common causes: the tag is already on the remote (a previous release was " +
               "deleted without --cleanup-tag), no push access, or a tag protection rule.`n" +
               "  git ls-remote --tags origin $TagName   # is it already there?`n" +
               "  git tag -d $TagName                    # drop the local tag and start over")
    }

    Write-Note "creating GitHub release"
    $releaseExists = $false

    # Repo-relative, so a '#' anywhere above the repo root cannot be mistaken
    # for gh's asset-label separator.
    $ghAssets = Get-GhAssetArguments -Assets $Assets

    $notesFile = $null
    $notesArgs = @('--generate-notes')
    if ($Notes) {
        $notesFile = Write-ReleaseNotesFile -TagName $TagName -Notes $Notes
        $notesArgs = @('--notes-file', $notesFile)
    }

    # gh resolves the repo from the git remote of its working directory, so run
    # it there. (--repo takes OWNER/REPO, never a filesystem path.) That working
    # directory is also what the relative asset paths above are resolved against.
    Push-Location $RepoRoot
    try {
        $exit = Invoke-Native -What 'gh release create' -AllowFailure -Command {
            gh release create $TagName @ghAssets --title $TagName @notesArgs
        }

        if ($exit -ne 0) {
            # Which recovery command to use depends on whether the release got
            # created before the failure, so find out rather than guess: a
            # release that exists cannot be created again, and telling someone
            # to retry a command that is guaranteed to fail wastes their time.
            $releaseExists = 0 -eq (Invoke-Native -What 'gh release view' -AllowFailure -Command {
                gh release view $TagName *> $null
            })
        }
    }
    finally { Pop-Location }

    # Kept on failure: the recovery command printed below still needs the file.
    if ($exit -eq 0 -and $notesFile) {
        Remove-Item -LiteralPath $notesFile -Force -ErrorAction SilentlyContinue
    }

    if ($exit -ne 0) {
        $assetList = Format-CommandArguments -Arguments $ghAssets
        $notesList = Format-CommandArguments -Arguments $notesArgs

        $lines = [System.Collections.Generic.List[string]]::new()
        $lines.Add("gh release create failed with exit code $exit.")
        $lines.Add("The tag $TagName is already pushed and the artifacts are built, so")
        $lines.Add('nothing needs redoing - only the upload has to be finished.')
        $lines.Add('')
        $lines.Add("Run from $RepoRoot")
        $lines.Add('')

        if ($releaseExists) {
            $lines.Add("The release $TagName EXISTS - it was created before the failure, so")
            $lines.Add('creating it again will fail. Finish the upload instead:')
            $lines.Add("    gh release upload $TagName $assetList --clobber")
        }
        else {
            $lines.Add('The release was not created. Retry it:')
            $lines.Add("    gh release create $TagName $assetList --title $TagName $notesList")
        }

        $lines.Add('')
        $lines.Add('Common causes: the gh token lost its workflow/repo scope (gh auth refresh),')
        $lines.Add('an asset larger than 2 GB, or a release someone created on the web already.')
        $lines.Add('')
        $lines.Add('To back the whole release out instead:')
        $lines.Add("    gh release delete $TagName --cleanup-tag --yes")
        $lines.Add("    git tag -d $TagName")

        throw ($lines -join "`n")
    }
}

function Get-NasReleaseDir {
    param([Parameter(Mandatory)][string]$ReleaseVersion)

    # A rehearsal still reaches the ship step with no share; preflight has
    # already reported that, so name the gap rather than crash on it.
    $base = if ($NasRoot) { $NasRoot } else { '<-Ship share not set>' }
    return Join-Path (Join-Path $base $ProjectName) $ReleaseVersion
}

function Assert-NasReady {
    <#
        The -Ship half of preflight. Checked before the build, so a share that
        is offline, or a version that is already on it, fails in seconds and
        not after a full build.
    #>
    param(
        [Parameter(Mandatory)][string]$ReleaseVersion,
        [Parameter(Mandatory)][bool]$Soft
    )

    $problems = [System.Collections.Generic.List[string]]::new()

    if (-not $NasRoot) {
        $problems.Add("-Ship needs the NAS share as its value, for example: -Ship '\\nas\releases'")
    }
    elseif (-not [System.IO.Path]::IsPathRooted($NasRoot)) {
        $problems.Add("-Ship is '$NasRoot'. It must be an absolute path, such as \\nas\releases.")
    }
    # Not Test-Path: on PS 5.1 it throws "network path was not found" for an
    # unreachable server instead of returning false, which ends a rehearsal
    # that is meant to report every problem and carry on.
    elseif (-not [System.IO.Directory]::Exists($NasRoot)) {
        $problems.Add("Cannot reach $NasRoot. Check that the NAS is on and that this account " +
                      "can open the share. A mapped drive letter is not visible from an " +
                      "elevated shell; use the UNC path.")
    }
    else {
        $dest = Get-NasReleaseDir -ReleaseVersion $ReleaseVersion
        if ((Test-Path -LiteralPath $dest) -and -not $Force) {
            $problems.Add("$dest already exists, so $ReleaseVersion is already on the NAS. " +
                          "Bump the version, or re-run with -Force to replace it.")
        }
    }

    if ($problems.Count -eq 0) {
        Write-Note "NAS reachable: $NasRoot"
        return
    }

    if (-not $Soft) { throw ($problems -join "`n") }

    foreach ($p in $problems) { Write-Warn "would fail: $p" }
}

function Find-ExistingAssets {
    <#
        The finished artifacts for this version, each followed by its .sha256,
        or nothing when there are none. -Ship without -Tag uses this to copy
        what is already built instead of building it again.

        The sidecar is the proof that a build finished: packaging writes it
        last, so an artifact without one is from a build that stopped halfway.
        An artifact without the version in its name is from another release.
    #>
    param(
        [Parameter(Mandatory)][string]$ReleaseVersion,
        [Parameter(Mandatory)][string]$ZipPath,
        [Parameter(Mandatory)][string]$ArtifactDir,

        # 'archives' mode only: the archive each target gets.
        [string[]]$ArchivePaths = @()
    )

    if ($PackageMode -eq 'zip') {
        $artifacts = @($ZipPath)
    }
    elseif ($PackageMode -eq 'archives') {
        $artifacts = @($ArchivePaths)
    }
    else {
        if (-not (Test-Path -LiteralPath $ArtifactDir)) { return }

        # Get-ReleaseArtifacts throws when nothing matches, and warns about
        # files from other versions. Here both only mean "nothing to reuse",
        # which the caller reports, so its own messages are muted (stream 6
        # is Write-Host).
        try {
            $artifacts = @(Get-ReleaseArtifacts -BuildOutput $ArtifactDir `
                                                -ReleaseVersion $ReleaseVersion -WhatIf:$false 6>$null)
        }
        catch {
            return
        }
    }

    foreach ($a in $artifacts) {
        if (-not (Test-Path -LiteralPath $a))          { return }
        if (-not (Test-Path -LiteralPath "$a.sha256")) { return }
        if ((Split-Path -Leaf $a) -notmatch [regex]::Escape($ReleaseVersion)) { return }
    }

    foreach ($a in $artifacts) { $a; "$a.sha256" }
}

function Copy-ReleaseToNas {
    <#
        Copies the assets into <share>\<ProjectName>\<version>\ and checks
        each copy against its .sha256.

        The files go to a temporary folder beside the target first, and that
        folder gets the version name only when every copy has checked out. A
        copy that dies halfway (the NAS drops off the network, its disk fills)
        then leaves a folder whose name says it is unfinished, never a version
        folder that looks complete and is not.
    #>
    param(
        [Parameter(Mandatory)][string]$ReleaseVersion,

        # AllowEmptyCollection for the same reason as Publish-Release: an
        # artifacts-mode rehearsal cannot name files that are not built yet.
        [Parameter(Mandatory)][AllowEmptyCollection()][string[]]$Assets,

        [Parameter(Mandatory)][bool]$WhatIf
    )

    $dest = Get-NasReleaseDir -ReleaseVersion $ReleaseVersion

    if ($WhatIf) {
        Write-Note "would copy to $dest"
        if ($Assets.Count -eq 0) {
            Write-Note "  files: none yet - nothing is built, so this rehearsal cannot name them"
        }
        foreach ($a in $Assets) { Write-Note "  $(Split-Path -Leaf $a)" }
        return
    }

    if ($Assets.Count -eq 0) {
        throw "Refusing to ship $ReleaseVersion with no files. The build produced nothing to copy."
    }

    $projectDir = Split-Path -Parent $dest
    if (-not (Test-Path -LiteralPath $projectDir)) {
        New-Item -ItemType Directory -Path $projectDir -Force | Out-Null
    }

    $staging = "$dest.partial-$([guid]::NewGuid().ToString('N').Substring(0, 8))"
    New-Item -ItemType Directory -Path $staging | Out-Null

    try {
        foreach ($a in $Assets) {
            Copy-Item -LiteralPath $a -Destination $staging
        }

        # Hash the copy, not the source: this is the check that the bytes on
        # the NAS are the bytes that were built.
        foreach ($a in $Assets) {
            if ($a -like '*.sha256') { continue }
            $name    = Split-Path -Leaf $a
            $sidecar = Join-Path $staging "$name.sha256"
            if (-not (Test-Path -LiteralPath $sidecar)) {
                throw "$name has no .sha256 to check its copy against."
            }
            $expected = ((Get-Content -LiteralPath $sidecar -TotalCount 1) -split '\s+')[0].ToLowerInvariant()
            $actual   = (Get-FileHash -LiteralPath (Join-Path $staging $name) -Algorithm SHA256).Hash.ToLowerInvariant()
            if ($actual -ne $expected) {
                throw ("The copy of $name on the NAS does not match its .sha256 " +
                       "(got $actual, expected $expected). Re-run to copy it again.")
            }
            Write-Note "$name copied, sha256 matches"
        }
    }
    catch {
        Remove-Item -LiteralPath $staging -Recurse -Force -ErrorAction SilentlyContinue
        throw
    }

    # Outside the try on purpose: past this point the staging folder is a
    # complete, checked copy, and a failure must not delete it.
    try {
        if (Test-Path -LiteralPath $dest) {
            # Assert-NasReady refuses an existing folder without -Force, but the
            # build ran in between and someone else may have shipped meanwhile.
            if (-not $Force) { throw "$dest appeared during the build. Re-run with -Force to replace it." }
            Remove-Item -LiteralPath $dest -Recurse -Force
            Write-Note "replaced the previous $dest (-Force)"
        }
        Rename-Item -LiteralPath $staging -NewName (Split-Path -Leaf $dest)
    }
    catch {
        throw ("A complete, checked copy is in $staging, but it could not be renamed to " +
               "$dest`: $($_.Exception.Message)`nRename it by hand, or delete it and re-run.")
    }

    Write-Note "shipped to $dest"
}

# ---------------------------------------------------------------------------
# Ecosystem seam: Rust (cargo).
#
# These functions are the only difference between this script and the other
# templates. Everything above and below is identical across all of them.
# ---------------------------------------------------------------------------

# Filled once by Get-CargoMetadata, then reused.
$CargoMetadata  = $null
$RustReadyState = $null

function Get-CargoVersionField {
    <#
        Finds the version field in $VersionFile. Returns the file text, the
        table it was found in, and the position of the value, so that reading
        and writing use the same match.

        [workspace.package] first, then [package]. The match is made inside
        the table, not anywhere in the file: a [dependencies.foo] table has a
        version line of its own, and it can come first. A regex rather than a
        TOML parser, because Windows PowerShell 5.1 has none and a round-trip
        through one would reformat the file.

        Read as UTF-8 explicitly. Get-Content in PS 5.1 decodes a BOM-less file
        as CP-1252, and Set-ManifestText writes UTF-8, so an author name with
        an accent would be mangled by a version bump.
    #>
    $path = Get-RepoPath $VersionFile
    $text = [System.IO.File]::ReadAllText($path, [System.Text.Encoding]::UTF8)

    foreach ($table in @('workspace.package', 'package')) {
        $headerPattern = "(?m)^[ \t]*\[[ \t]*$([regex]::Escape($table))[ \t]*\][ \t]*(#.*)?\r?$"
        $header = [regex]::Match($text, $headerPattern)
        if (-not $header.Success) { continue }

        $start = $header.Index + $header.Length
        $rest  = $text.Substring($start)
        $next  = [regex]::Match($rest, '(?m)^[ \t]*\[')
        $body  = if ($next.Success) { $rest.Substring(0, $next.Index) } else { $rest }

        $field = [regex]::Match($body, '(?m)^[ \t]*version[ \t]*=[ \t]*(["''])([^"''\r\n]*)\1')
        if ($field.Success) {
            return [pscustomobject]@{
                Text   = $text
                Path   = $path
                Table  = $table
                Index  = $start + $field.Groups[2].Index
                Length = $field.Groups[2].Length
                Value  = $field.Groups[2].Value.Trim()
            }
        }
    }

    throw ("No version = `"x.y.z`" in [workspace.package] or [package] in $VersionFile. " +
           "If [package] has version.workspace = true, point VersionFile at the workspace " +
           "root Cargo.toml, which holds the real version.")
}

function Get-ProjectVersion {
    $field = Get-CargoVersionField
    if ($field.Value -notmatch $SemVerPattern) {
        throw "version in [$($field.Table)] in $VersionFile is '$($field.Value)', which is not x.y.z. Fix it."
    }
    return $field.Value
}

function Set-ProjectVersion {
    param(
        [Parameter(Mandatory)][string]$NewVersion,
        [Parameter(Mandatory)][bool]$WhatIf
    )

    $field    = Get-CargoVersionField
    $lockPath = Join-Path (Split-Path -Parent $field.Path) 'Cargo.lock'
    $hasLock  = Test-Path -LiteralPath $lockPath

    if ($WhatIf) {
        Write-Note "would set $VersionFile [$($field.Table)] version to $NewVersion"
        if ($hasLock) { Write-Note "would refresh Cargo.lock (cargo update --workspace)" }
        return
    }

    $updated = $field.Text.Substring(0, $field.Index) + $NewVersion +
               $field.Text.Substring($field.Index + $field.Length)
    Set-ManifestText -Path $field.Path -Text $updated
    Write-Note "$VersionFile [$($field.Table)] version set to $NewVersion"

    # Cargo.lock records each workspace crate's own version, so a bump leaves
    # it stale and every --locked command below refuses to run. --workspace
    # updates only the workspace's own entries and leaves every dependency
    # where it was, so the lock and the manifest change together and get
    # committed together.
    if ($hasLock) {
        Invoke-Native -What 'cargo update --workspace' -Command {
            cargo update --workspace --manifest-path $field.Path
        } | Out-Null
        Write-Note "Cargo.lock updated to $NewVersion"
    }
}

function Get-NativeOutput {
    <#
        Runs a native command and returns its stdout as one string, or $null
        if it exits non-zero. stderr is dropped. For questions, not for work:
        Invoke-Native is the one that shows progress and stops on failure.
    #>
    param([Parameter(Mandatory)][scriptblock]$Command)

    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $global:LASTEXITCODE = 0
        $out = & $Command 2>$null | Out-String
    }
    catch { return $null }
    finally { $ErrorActionPreference = $previous }

    if ($LASTEXITCODE -ne 0) { return $null }
    return $out
}

function Get-CargoMetadata {
    <#
        cargo metadata for the workspace only. --no-deps needs no network and
        no Cargo.lock, so it answers even in a repo that will not build yet.
        Tells this script the workspace root, the target directory (which
        CARGO_TARGET_DIR or .cargo/config.toml can move) and the binaries.
    #>
    if ($script:CargoMetadata) { return $script:CargoMetadata }

    $manifest = Get-RepoPath $VersionFile
    $json = Get-NativeOutput { cargo metadata --format-version 1 --no-deps --manifest-path $manifest }
    if (-not $json) {
        throw ("cargo metadata failed for $VersionFile. Run it to see why:`n" +
               "    cargo metadata --format-version 1 --no-deps --manifest-path $VersionFile")
    }
    $script:CargoMetadata = $json | ConvertFrom-Json
    return $script:CargoMetadata
}

function Resolve-BinName {
    <# $BinName, checked against the workspace's binaries, or the only binary when it is ''. #>
    $meta = Get-CargoMetadata
    $bins = @($meta.packages | ForEach-Object { $_.targets } |
              Where-Object { $_.kind -contains 'bin' } |
              ForEach-Object { $_.name } | Select-Object -Unique)

    if ($bins.Count -eq 0) {
        throw "The workspace in $VersionFile has no binary target. This template ships a binary."
    }
    if ($BinName) {
        if ($bins -notcontains $BinName) {
            throw "BinName is '$BinName', but the workspace binaries are: $($bins -join ', ')."
        }
        return $BinName
    }
    if ($bins.Count -gt 1) {
        throw ("The workspace has more than one binary ($($bins -join ', ')). Set BinName in " +
               "release.settings.psd1 to the one to ship.")
    }
    return $bins[0]
}

function Get-TargetInfo {
    <#
        What the build needs to know about one target triple.

        cargo zigbuild accepts a glibc version after a gnu triple, such as
        x86_64-unknown-linux-gnu.2.17. The suffix is for zig only: rustup, the
        target directory and the release file name all use the plain triple.
    #>
    param([Parameter(Mandatory)][string]$Target)

    $triple = $Target -replace '\.\d+(\.\d+)*$', ''
    return [pscustomobject]@{
        Target  = $Target
        Triple  = $triple
        UseZig  = $triple -notlike '*-windows-msvc'
        Windows = $triple -like '*-windows-*'
        Ext     = if ($triple -like '*-windows-*') { '.exe' } else { '' }
    }
}

function Get-HostTriple {
    $out = Get-NativeOutput { rustc -vV }
    if ($out -and $out -match '(?m)^host:\s*(\S+)') { return $Matches[1] }
    return $null
}

function Assert-RustReady {
    <#
        Checks everything the build needs before tests or build run, so a
        missing tool fails in seconds, not after a full test run. Runs once;
        the tests and the build both call it, because either can be skipped.
        A dry run reports the problems as warnings, all together.
    #>
    param([Parameter(Mandatory)][bool]$WhatIf)

    if ($script:RustReadyState) { return }
    $script:RustReadyState = 'checked'

    $problems = [System.Collections.Generic.List[string]]::new()

    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        $problems.Add("cargo is not on PATH. Install Rust from https://rustup.rs.")
    }
    else {
        $wanted = @($Targets | Where-Object { $_ })
        if ($wanted.Count -eq 0) {
            $problems.Add("Targets is empty. List at least one, such as 'x86_64-pc-windows-msvc'.")
        }
        if ($PackageMode -eq 'zip' -and $wanted.Count -gt 1) {
            $problems.Add("PackageMode is 'zip', which holds one binary, but Targets lists " +
                          "$($wanted.Count). Set PackageMode = 'archives' for one archive per " +
                          "target, or 'artifacts' to upload each binary as it is.")
        }
        if ($PackageMode -ne 'archives' -and
            (@($ExtraPayloadWindows).Count + @($ExtraPayloadUnix).Count) -gt 0) {
            Write-Warn ("ExtraPayloadWindows and ExtraPayloadUnix are used only when PackageMode " +
                        "is 'archives'. They are ignored here.")
        }

        $infos = @($wanted | ForEach-Object { Get-TargetInfo $_ })

        if ($PackageMode -eq 'zip' -and @($infos | Where-Object { -not $_.Windows }).Count -gt 0) {
            Write-Warn ("a zip made on Windows has no execute bit, so a Linux binary in it needs " +
                        "chmod +x after unzip. PackageMode = 'archives' packs it as a .tar.gz, " +
                        "which keeps the bit.")
        }

        # The host target is always there; anything else has to be added.
        if (Get-Command rustup -ErrorAction SilentlyContinue) {
            $installed = Get-NativeOutput { rustup target list --installed }
            if ($null -ne $installed) {
                $have = @($installed -split '\r?\n' | ForEach-Object { $_.Trim() } | Where-Object { $_ })
                foreach ($i in $infos) {
                    if ($have -notcontains $i.Triple) {
                        $problems.Add("Rust target $($i.Triple) is not installed. Add it:`n" +
                                      "    rustup target add $($i.Triple)")
                    }
                }
            }
        }

        if (@($infos | Where-Object { $_.UseZig }).Count -gt 0) {
            if (-not (Get-Command zig -ErrorAction SilentlyContinue)) {
                $problems.Add("A target that is not *-windows-msvc builds with cargo zigbuild, " +
                              "which needs zig on PATH. Install it:`n    winget install zig.zig")
            }
            if (-not (Get-Command cargo-zigbuild -ErrorAction SilentlyContinue)) {
                $problems.Add("A target that is not *-windows-msvc builds with cargo zigbuild. " +
                              "Install it:`n    cargo install --locked cargo-zigbuild")
            }
        }

        # RUSTFLAGS replaces every rustflags setting from config, including
        # the one that links the CRT statically. The build checks the binary
        # afterwards, but this says why before a full build fails.
        if ($StaticCrt -and $env:RUSTFLAGS -and
            @($infos | Where-Object { -not $_.UseZig }).Count -gt 0) {
            Write-Warn ("RUSTFLAGS is set in this shell, and it overrides the static CRT flag " +
                        "unless it has -C target-feature=+crt-static itself.")
        }

        try {
            $meta = Get-CargoMetadata
            $bin  = Resolve-BinName
            Write-Note "binary: $bin, targets: $($wanted -join ', ')"

            $lock = Join-Path $meta.workspace_root 'Cargo.lock'
            if (-not (Test-Path -LiteralPath $lock)) {
                $problems.Add("There is no Cargo.lock, so the build cannot be --locked. Make it " +
                              "and commit it:`n    cargo generate-lockfile`n    git add Cargo.lock")
            }
            else {
                # --locked fails when Cargo.lock does not match Cargo.toml, and
                # without it cargo would rewrite the lock, dirty the tree, and
                # -Tag would refuse to tag after the whole build had run.
                $manifest = Get-RepoPath $VersionFile
                $code = Invoke-Native -What 'cargo metadata --locked' -AllowFailure -Command {
                    cargo metadata --format-version 1 --locked --manifest-path $manifest > $null
                }
                if ($code -ne 0) {
                    $problems.Add("cargo metadata --locked failed (exit $code); the output above " +
                                  "says why. Usually Cargo.lock does not match Cargo.toml. Update " +
                                  "it and commit it:`n    cargo update --workspace`n    git add Cargo.lock")
                }
            }

            # The build wipes $BuildDir. Inside target/ it would fight cargo,
            # and at the release directory it would delete earlier releases.
            $outPath   = [System.IO.Path]::GetFullPath((Join-Path $RepoRoot $BuildDir)).TrimEnd('\', '/')
            $targetDir = [System.IO.Path]::GetFullPath($meta.target_directory).TrimEnd('\', '/')
            $outDir    = [System.IO.Path]::GetFullPath($OutDir).TrimEnd('\', '/')
            if ($outPath -eq $targetDir -or $outPath.StartsWith("$targetDir\", 'OrdinalIgnoreCase')) {
                $problems.Add("BuildDir '$BuildDir' is inside cargo's target directory. Use a " +
                              "separate directory, such as 'dist'.")
            }
            if ($outPath -eq $outDir) {
                $problems.Add("BuildDir '$BuildDir' is the release directory. The build wipes " +
                              "BuildDir, which would delete earlier releases. Use 'dist'.")
            }
        }
        catch {
            $problems.Add($_.Exception.Message)
        }
    }

    if ($problems.Count -eq 0) { return }
    if (-not $WhatIf) { throw ($problems -join "`n") }
    foreach ($p in $problems) { Write-Warn "would fail: $p" }
}

function Invoke-ProjectTests {
    param([Parameter(Mandatory)][bool]$WhatIf)

    Assert-RustReady -WhatIf:$WhatIf

    if ($WhatIf) { Write-Note "would run cargo test --workspace --locked"; return }

    $manifest = Get-RepoPath $VersionFile
    Invoke-Native -What 'cargo test' -Command {
        cargo test --workspace --locked --manifest-path $manifest
    } | Out-Null
}

function Remove-BuildDirectory {
    <#
        Wiping $BuildDir is the one destructive thing this script does, and it
        is driven by a path in release.settings.psd1. Git decides whether that
        is safe: build output is gitignored, so a tracked file under the path
        means the setting points at source.
    #>
    param([Parameter(Mandatory)][string]$Path)

    if (-not (Test-Path -LiteralPath $Path)) { return }

    $tracked = Get-GitOutput @('ls-files', '--', $Path)
    if ($tracked) {
        $sample = ($tracked -split "`n" | Select-Object -First 5) -join "`n      "
        throw ("Refusing to wipe BuildDir ($Path): git tracks files there, so it holds " +
               "source rather than build output.`n      $sample`n" +
               "Point BuildDir at a directory that is gitignored.")
    }

    Remove-Item -LiteralPath $Path -Recurse -Force
}

function Get-ArtifactName {
    <# The file name a target's binary gets in $BuildDir. #>
    param(
        [Parameter(Mandatory)][object]$Info,
        [Parameter(Mandatory)][string]$Bin,
        [Parameter(Mandatory)][string]$ReleaseVersion
    )

    # One binary in a zip keeps the name users type. One of several uploaded
    # side by side needs the version and target in its name to be told apart.
    if ($PackageMode -eq 'zip') { return "$Bin$($Info.Ext)" }

    # One archive per target: the plain name again, in a directory per target
    # so that two targets' binaries can both be called $Bin.
    if ($PackageMode -eq 'archives') { return "$($Info.Triple)\$Bin$($Info.Ext)" }
    return "$ProjectName-$ReleaseVersion-$($Info.Triple)$($Info.Ext)"
}

function Test-ImportsVcRuntime {
    <#
        True if a Windows binary names the dynamic Visual C++ runtime. A
        statically linked one does not, so this is the proof that StaticCrt
        took effect. A plain byte search: the import table stores the DLL name
        as ASCII.
    #>
    param([Parameter(Mandatory)][string]$Path)

    $bytes = [System.IO.File]::ReadAllBytes($Path)
    $text  = [System.Text.Encoding]::GetEncoding(28591).GetString($bytes)
    return $text.IndexOf('VCRUNTIME140', [System.StringComparison]::OrdinalIgnoreCase) -ge 0
}

function Assert-BinaryVersion {
    <#
        Runs the binary with --version and checks that it prints the release
        version. clap's version comes from CARGO_PKG_VERSION, so this proves
        the binary was built from the manifest this release is named after.
    #>
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][string]$ReleaseVersion
    )

    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try { $out = (& $Path --version 2>&1 | Out-String).Trim() }
    finally { $ErrorActionPreference = $previous }

    if ($LASTEXITCODE -ne 0) {
        throw ("$(Split-Path -Leaf $Path) --version exited $LASTEXITCODE. If the binary has " +
               "no --version flag, set VersionCheck = `$false in release.settings.psd1.")
    }
    if ($out -notmatch "(^|[^0-9A-Za-z.])$([regex]::Escape($ReleaseVersion))($|[^0-9A-Za-z.-])") {
        throw ("$(Split-Path -Leaf $Path) --version printed '$out', which does not contain " +
               "$ReleaseVersion. The binary reads its version from somewhere other than $VersionFile.")
    }
    Write-Note "--version prints $ReleaseVersion"
}

function Invoke-ProjectBuild {
    <#
        Builds every target, then copies each binary into $BuildDir. Returns
        the absolute path to $BuildDir, dry run or not, so the packaging step
        can report where the artifacts would have come from.
    #>
    param(
        [Parameter(Mandatory)][string]$ReleaseVersion,
        [Parameter(Mandatory)][bool]$WhatIf
    )

    Assert-RustReady -WhatIf:$WhatIf

    $outPath = Join-Path $RepoRoot $BuildDir
    $infos   = @($Targets | Where-Object { $_ } | ForEach-Object { Get-TargetInfo $_ })

    if ($WhatIf) {
        $bin = try { Resolve-BinName } catch { '<bin>' }
        foreach ($i in $infos) {
            $tool = if ($i.UseZig) { 'cargo zigbuild' } else { 'cargo build' }
            Write-Note "would run $tool --release --locked --target $($i.Target) --bin $bin $($CargoArgs -join ' ')"
            Write-Note "  -> $BuildDir\$(Get-ArtifactName -Info $i -Bin $bin -ReleaseVersion $ReleaseVersion)"
        }
        return $outPath
    }

    $meta     = Get-CargoMetadata
    $bin      = Resolve-BinName
    $manifest = Get-RepoPath $VersionFile
    $hostTriple = Get-HostTriple

    # Wipe first, so a binary from an earlier version or a target since
    # removed from Targets cannot be uploaded with this one.
    Remove-BuildDirectory -Path $outPath
    New-Item -ItemType Directory -Path $outPath -Force | Out-Null

    foreach ($i in $infos) {
        # Not named $cargoArgs: PowerShell names ignore case, so that would be
        # the $CargoArgs setting, and each target after the first would get
        # the arguments of the one before it as well.
        $buildArgs = @(
            $(if ($i.UseZig) { 'zigbuild' } else { 'build' })
            '--release', '--locked'
            '--target', $i.Target
            '--bin', $bin
            '--manifest-path', $manifest
        ) + $CargoArgs

        # Passed as --config rather than in RUSTFLAGS, so it adds to the
        # repo's own target rustflags instead of replacing them. TOML single
        # quotes, because Windows PowerShell 5.1 mangles double quotes inside
        # a native command's argument. With --target, rustflags reach only
        # the target, not build scripts and proc macros, which must stay
        # dynamic.
        if ($StaticCrt -and -not $i.UseZig) {
            $buildArgs += @('--config', "target.$($i.Triple).rustflags=['-C','target-feature=+crt-static']")
        }

        Invoke-Native -What "cargo $($buildArgs[0]) $($i.Target)" -Command { cargo @buildArgs } | Out-Null

        $built = Join-Path $meta.target_directory "$($i.Triple)\release\$bin$($i.Ext)"
        if (-not (Test-Path -LiteralPath $built)) {
            throw "cargo reported success but there is no $built."
        }

        if ($StaticCrt -and -not $i.UseZig -and (Test-ImportsVcRuntime -Path $built)) {
            throw ("$bin$($i.Ext) for $($i.Triple) links the Visual C++ runtime dynamically, so it " +
                   "will not start on a machine without the redistributable. Something replaced " +
                   "the static CRT flag - usually RUSTFLAGS in the shell, or build.rustflags in " +
                   ".cargo/config.toml. Clear RUSTFLAGS, or set StaticCrt = `$false to ship it anyway.")
        }

        if ($VersionCheck) {
            if ($i.Triple -eq $hostTriple) {
                Assert-BinaryVersion -Path $built -ReleaseVersion $ReleaseVersion
            }
            else {
                Write-Note "$($i.Triple) cannot run on this machine; --version not checked"
            }
        }

        $name = Get-ArtifactName -Info $i -Bin $bin -ReleaseVersion $ReleaseVersion
        $dest = Join-Path $outPath $name
        New-Item -ItemType Directory -Path (Split-Path -Parent $dest) -Force | Out-Null
        Copy-Item -LiteralPath $built -Destination $dest

        $mb = [math]::Round((Get-Item -LiteralPath $built).Length / 1MB, 1)
        Write-Note "built $name ($mb MB)"
    }

    return $outPath
}

function Resolve-BuilderOutput {
    <#
        'artifacts' and 'archives' modes call this from preflight, to find the
        directory the build fills. For a Rust build that is $BuildDir.
    #>
    return $BuildDir
}

function Get-ReleaseArchives {
    <#
        Only 'archives' mode calls this. Returns one entry per target: the
        archive's file name, its format, the directory of $BuildOutput that
        holds the target's binary, and the extra payload that goes in with it.

        A Windows target gets a .zip, which Explorer opens. Any other target
        gets a .tar.gz, which keeps the execute bit that a zip made on Windows
        cannot hold.

        Everything here comes from the settings, so a rehearsal can name the
        archives before anything is built.
    #>
    param(
        [Parameter(Mandatory)][string]$BuildOutput,
        [Parameter(Mandatory)][string]$ReleaseVersion
    )

    foreach ($i in @($Targets | Where-Object { $_ } | ForEach-Object { Get-TargetInfo $_ })) {
        $format = if ($i.Windows) { 'zip' } else { 'tar.gz' }
        $own    = if ($i.Windows) { $ExtraPayloadWindows } else { $ExtraPayloadUnix }

        [pscustomobject]@{
            Name      = "$ProjectName-$ReleaseVersion-$($i.Triple).$format"
            Format    = $format
            SourceDir = Join-Path $BuildOutput $i.Triple
            Payload   = @(@($ExtraPayload) + @($own) | Where-Object { $_ })
        }
    }
}

function Get-ReleaseArtifacts {
    <#
        Only 'artifacts' mode calls this. Returns one binary per target as
        absolute paths. The names are fixed by the settings, so a rehearsal
        can list them before anything is built.
    #>
    param(
        [Parameter(Mandatory)][string]$BuildOutput,
        [Parameter(Mandatory)][string]$ReleaseVersion,
        [Parameter(Mandatory)][bool]$WhatIf
    )

    $bin   = if ($WhatIf) { try { Resolve-BinName } catch { '<bin>' } } else { Resolve-BinName }
    $infos = @($Targets | Where-Object { $_ } | ForEach-Object { Get-TargetInfo $_ })
    $paths = @($infos | ForEach-Object {
        Join-Path $BuildOutput (Get-ArtifactName -Info $_ -Bin $bin -ReleaseVersion $ReleaseVersion)
    })

    if ($WhatIf) { return $paths }

    $missing = @($paths | Where-Object { -not (Test-Path -LiteralPath $_) })
    if ($missing.Count -gt 0) {
        throw "Not built: $(($missing | ForEach-Object { Split-Path -Leaf $_ }) -join ', ')."
    }
    return $paths
}

# ---------------------------------------------------------------------------
# Main. Identical in every release.ps1 template. The nine steps below are the
# whole release, and they run in this order in every repo regardless of
# language - only the four seam functions above differ.
# ---------------------------------------------------------------------------

# -Publish is -Tag plus the remote half.
if ($Publish) { $Tag = $true }

# -Ship carries the share. An empty value would read as "no -Ship" and the
# copy would be skipped without a word, so it stops here instead.
if ($PSBoundParameters.ContainsKey('Ship') -and [string]::IsNullOrWhiteSpace($Ship)) {
    throw "-Ship needs the NAS share as its value, for example: -Ship '\\nas\releases'"
}
$NasRoot = $Ship

# -Ship without -Tag may copy a build that already exists rather than make a
# new one, so build-first-ship-later needs no -Force rebuild. With -Tag the
# build always runs: a tag has to point at what was just built and tested.
$mayReuse = $Ship -and -not $Tag

# -Version writes and -Publish reads, and never in the same run. The bump has to
# be committed before the tag, and a script that wrote it and then tagged would
# dirty its own tree and only find out after the whole build.
if ($Version -and ($Tag -or $Ship)) {
    throw ("-Version cannot be combined with -Tag, -Publish or -Ship. It writes files that have " +
           "to be committed first:`n" +
           "    .\scripts\release.ps1 -Version $Version -Apply`n" +
           "    git commit -am `"Release $Version.`"`n" +
           "    git push origin HEAD`n" +
           "    .\scripts\release.ps1 -Publish -Apply")
}

if ($isDryRun) {
    Write-Host ""
    Write-Warn "DRY RUN - nothing will be built, written, tagged or published."
    Write-Warn "Re-run the same command with -Apply to do it for real."
}

# --- prepare (-Version only) -----------------------------------------------

if ($Version) {
    Write-Step "Prepare $Version"

    # Before anything else, so a bad, lower or already-tagged version stops
    # here with the manifest and the CHANGELOG untouched.
    Assert-VersionChange -NewVersion $Version -Soft:$isDryRun

    # Worked out before anything is written, so a problem with the changelog
    # stops here and leaves the manifest as it was.
    $rolledChangelog = Get-RolledChangelog -NewVersion $Version -Soft:$isDryRun

    Set-ProjectVersion -NewVersion $Version -WhatIf:$isDryRun

    if ($rolledChangelog) {
        if ($isDryRun) {
            Write-Note "would roll Unreleased in $ChangelogFile into a $Version section"
        }
        else {
            Set-ManifestText -Path (Join-Path $RepoRoot $ChangelogFile) -Text $rolledChangelog
            Write-Note "$ChangelogFile rolled into a $Version section"
        }
    }

    Write-Host ""
    if ($isDryRun) {
        Write-Warn "Dry run complete. Nothing was changed."
        Write-Warn "Add -Apply to the same command to run it for real."
    }
    else {
        Write-Step "Next"
        Write-Note "git commit -am `"Release $Version.`""
        Write-Note "git push origin HEAD"
        Write-Note ".\scripts\release.ps1 -Publish          # rehearse"
        Write-Note ".\scripts\release.ps1 -Publish -Apply   # do it"
    }
    Write-Host ""
    return
}

# --- 1. version ------------------------------------------------------------

Write-Step "Version"
$releaseVersion = Get-ProjectVersion
Write-Note "$releaseVersion (from $VersionFile)"

$tagName = "v$releaseVersion"
$zipName = "$ProjectName-$releaseVersion.zip"
$zipPath = Join-Path $OutDir $zipName

if ($PackageMode -eq 'zip') {
    # A version already in the artifact directory has been built, and probably
    # shipped. Rebuilding it under the same number produces a second artifact
    # with the same name and a different hash, which is the one thing a release
    # number exists to prevent.
    # -Ship alone defers this to preflight, where an existing zip is reused.
    if ((Test-Path -LiteralPath $zipPath) -and -not $Force -and -not $mayReuse) {
        $msg = "$zipName already exists in $OutDir. Bump the version in $VersionFile, or re-run with -Force to replace it."
        if ($isDryRun) { Write-Warn "would fail: $msg" } else { throw $msg }
    }
}
else {
    # In artifacts mode the build output directory is wiped and rebuilt every
    # run, so there is no stale-artifact check to make here. The tag check in
    # step 7 is what stops a version being released twice.
}

# --- 2. preflight ----------------------------------------------------------

Write-Step "Preflight"

# Checked here rather than at the packaging step, which is eight minutes and a
# full build later. A typo ('artifacts ', 'zips') would otherwise fall through
# to the else branch and fail on a function that does not exist, and setting
# 'artifacts' in a template that has no Get-ReleaseArtifacts fails the same
# cryptic way.
if ($PackageMode -notin @('zip', 'artifacts', 'archives')) {
    throw "`$PackageMode is '$PackageMode'. It must be 'zip', 'artifacts' or 'archives'."
}
if ($PackageMode -eq 'artifacts' -and -not (Get-Command Get-ReleaseArtifacts -ErrorAction SilentlyContinue)) {
    throw ("`$PackageMode is 'artifacts', but this template defines no Get-ReleaseArtifacts. " +
           "Either set it to 'zip', or copy that function from the electron template - " +
           "artifacts mode needs it to decide which of the build's files are release assets.")
}

if ($PackageMode -eq 'archives' -and -not (Get-Command Get-ReleaseArchives -ErrorAction SilentlyContinue)) {
    throw ("`$PackageMode is 'archives', but this template defines no Get-ReleaseArchives. " +
           "Only a template that builds for several targets has it, such as rust. Set it to 'zip'.")
}

# 'archives' is 'zip' once per target: each target's files plus its extra
# payload, as a .zip or a .tar.gz, all in $OutDir. The seam says which.
$archives = @()
if ($PackageMode -eq 'archives') {
    $archives = @(Get-ReleaseArchives -BuildOutput (Join-Path $RepoRoot (Resolve-BuilderOutput)) `
                                      -ReleaseVersion $releaseVersion)
    foreach ($a in $archives) {
        $a | Add-Member -NotePropertyName Path -NotePropertyValue (Join-Path $OutDir $a.Name)
    }

    # The same check step 1 makes for the one zip, and for the same reason.
    $existing = @($archives | Where-Object { Test-Path -LiteralPath $_.Path })
    if ($existing.Count -gt 0 -and -not $Force -and -not $mayReuse) {
        $msg = ("$(($existing | ForEach-Object { $_.Name }) -join ', ') already exists in $OutDir. " +
                "Bump the version in $VersionFile, or re-run with -Force to replace it.")
        if ($isDryRun) { Write-Warn "would fail: $msg" } else { throw $msg }
    }
}

# Where artifacts land differs by mode, but either way it must be ignored.
$artifactDir = if ($PackageMode -eq 'artifacts') { Join-Path $RepoRoot (Resolve-BuilderOutput) } else { $OutDir }
Assert-ArtifactDirIgnored -Paths @($artifactDir) -Soft:($isDryRun -or -not $Tag)

# Found now, before tests and build, so they can be skipped. Empty means build.
$reuseAssets = @()
if ($mayReuse) {
    $reuseAssets = @(Find-ExistingAssets -ReleaseVersion $releaseVersion -ZipPath $zipPath `
                                         -ArtifactDir $artifactDir `
                                         -ArchivePaths @($archives | ForEach-Object { $_.Path }))
    if ($reuseAssets.Count -gt 0) {
        Write-Note "$releaseVersion is already built; -Ship copies that build without a rebuild"
    }
    else {
        Write-Note "no finished $releaseVersion build found; -Ship builds it first"
    }
}
$reusing = $reuseAssets.Count -gt 0

# Only an archive carries $ExtraPayload. In artifacts mode nothing in it ships,
# so requiring it to exist would only demand files the release never uses.
if ($PackageMode -eq 'zip') {
    # A reused zip already holds its payload; the files need not exist now.
    if (-not $reusing) { Assert-ExtraPayload }
}
elseif ($PackageMode -eq 'archives') {
    if (-not $reusing) {
        # Each archive has its own list, and most entries are in all of them.
        Assert-ExtraPayload -Entries @($archives | ForEach-Object { $_.Payload } | Select-Object -Unique)
        Assert-UnixScriptLineEndings -Soft:$isDryRun -Entries @(
            $archives | Where-Object { $_.Format -eq 'tar.gz' } |
                ForEach-Object { $_.Payload } | Select-Object -Unique)
    }
}
elseif (@($ExtraPayload).Count -gt 0) {
    Write-Note "`$ExtraPayload ignored in artifacts mode ($(@($ExtraPayload).Count) entries)"
}

# Fatal only when a tag is being created. A plain local build names no release,
# so a changelog that is behind is worth a warning there and nothing more.
$releaseNotes = Get-ChangelogNotes -ReleaseVersion $releaseVersion -Soft:($isDryRun -or -not $Tag)

if ($Publish) {
    Assert-PublishReady -Soft:$isDryRun -ArtifactDir $artifactDir
}
else {
    Write-Note "remote checks skipped (no -Publish)"
}

if ($Ship) {
    Assert-NasReady -ReleaseVersion $releaseVersion -Soft:$isDryRun
}

# --- 3. tests --------------------------------------------------------------

Write-Step "Tests"
if ($reusing) {
    Write-Note "skipped: shipping the existing $releaseVersion build"
}
elseif ($SkipTests) {
    Write-Warn "skipped (-SkipTests). Do not do this for a real release."
}
else {
    Invoke-ProjectTests -WhatIf:$isDryRun
}

# --- 4. build --------------------------------------------------------------

Write-Step "Build"
if ($reusing) {
    Write-Note "skipped: shipping the existing $releaseVersion build"
}
else {
    $buildOutput = Invoke-ProjectBuild -ReleaseVersion $releaseVersion -WhatIf:$isDryRun
}

# --- 5/6. stage + package --------------------------------------------------

Write-Step "Packaging"

# Three shapes of release, chosen by PackageMode in release.settings.psd1.
#
#   'zip'       The build produced a directory of files. Stage it with
#               $ExtraPayload and compress the result into one archive.
#
#   'artifacts' The build already produced finished, individually shippable
#               files - an installer, say. Re-zipping those would only force
#               the user to unpack an installer before running it, so they are
#               uploaded as they are.
#
#   'archives'  The build produced one directory per target. Each is staged
#               with its own extra payload and compressed into its own
#               archive: a .zip for Windows, a .tar.gz for anything else.
#
# Either way the step ends with $assets holding everything to attach to the
# release, each file paired with a .sha256 sidecar.

if ($reusing) {
    $assets = $reuseAssets
    foreach ($a in $assets) { Write-Note "existing: $(Split-Path -Leaf $a)" }
}
elseif ($PackageMode -eq 'zip') {
    if ($isDryRun) {
        Write-Note "would package $buildOutput"
        foreach ($e in $ExtraPayload) { Write-Note "  + $e" }
        Write-Note "would write $zipPath and $zipName.sha256"
    }
    else {
        if (-not (Test-Path -LiteralPath $OutDir)) {
            New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
        }

        $staging = New-StagingTree -BuildOutput $buildOutput
        try {
            New-ReleaseZip -SourceDir $staging -ZipPath $zipPath
        }
        finally {
            Remove-Item -LiteralPath $staging -Recurse -Force -ErrorAction SilentlyContinue
        }

        New-ChecksumSidecar -FilePath $zipPath | Out-Null
    }

    $assets = @($zipPath, "$zipPath.sha256")
}
elseif ($PackageMode -eq 'archives') {
    if (-not $isDryRun -and -not (Test-Path -LiteralPath $OutDir)) {
        New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
    }

    foreach ($a in $archives) {
        if ($isDryRun) {
            Write-Note "would package $($a.SourceDir)"
            foreach ($e in $a.Payload) { Write-Note "  + $e" }
            Write-Note "would write $($a.Path) and $($a.Name).sha256"
            continue
        }

        # What the build made is what runs; the payload is read, not run,
        # apart from scripts, which the tar writer finds by their first line.
        $sourcePrefix = (Resolve-Path -LiteralPath $a.SourceDir).Path.TrimEnd('\', '/') +
                        [System.IO.Path]::DirectorySeparatorChar
        $built = @(Get-ChildItem -LiteralPath $a.SourceDir -Recurse -File |
                   ForEach-Object { $_.FullName.Substring($sourcePrefix.Length).Replace('\', '/') })

        $staging = New-StagingTree -BuildOutput $a.SourceDir -Payload $a.Payload
        try {
            if ($a.Format -eq 'zip') { New-ReleaseZip -SourceDir $staging -ZipPath $a.Path }
            else { New-ReleaseTarGz -SourceDir $staging -TarPath $a.Path -Executable $built }
        }
        finally {
            Remove-Item -LiteralPath $staging -Recurse -Force -ErrorAction SilentlyContinue
        }

        New-ChecksumSidecar -FilePath $a.Path | Out-Null
    }

    $assets = @($archives | ForEach-Object { $_.Path; "$($_.Path).sha256" })
}
else {
    $artifacts = Get-ReleaseArtifacts -BuildOutput $buildOutput `
                                      -ReleaseVersion $releaseVersion -WhatIf:$isDryRun

    if ($isDryRun) {
        foreach ($a in $artifacts) { Write-Note "would upload $(Split-Path -Leaf $a) and its .sha256" }
        $assets = @($artifacts | ForEach-Object { $_; "$_.sha256" })
    }
    else {
        $assets = [System.Collections.Generic.List[string]]::new()
        foreach ($artifact in $artifacts) {
            New-ChecksumSidecar -FilePath $artifact | Out-Null
            $assets.Add($artifact)
            $assets.Add("$artifact.sha256")
        }
        $assets = $assets.ToArray()
    }
}

# --- 7. tag ----------------------------------------------------------------

if ($Tag) {
    Write-Step "Tagging"
    New-ReleaseTag -TagName $tagName -WhatIf:$isDryRun
}

# --- 8. publish ------------------------------------------------------------

if ($Publish) {
    Write-Step "Publishing"
    Publish-Release -TagName $tagName -Assets $assets -Notes $releaseNotes -WhatIf:$isDryRun
}

# --- ship (-Ship only) -----------------------------------------------------

# After publish, not before. If the copy fails here, the GitHub release is
# already complete, and `release.ps1 -Ship -Apply` copies the same build later
# without rebuilding it. Shipping first would leave a NAS folder that blocks
# the retry of a publish that failed.
if ($Ship) {
    Write-Step "Shipping to NAS"
    Copy-ReleaseToNas -ReleaseVersion $releaseVersion -Assets $assets -WhatIf:$isDryRun
}

# --- 9. done ---------------------------------------------------------------

Write-Host ""
Write-Step "Done"

if ($isDryRun) {
    Write-Warn "Dry run complete. Nothing was changed."
    Write-Warn "Add -Apply to the same command to run it for real."
}
elseif ($Publish) {
    Write-Note "Release $tagName is live with its files attached."
    Write-Note "  gh release view $tagName --web"
}
elseif ($Tag) {
    $quoted = ($assets | ForEach-Object { "`"$_`"" }) -join ' '
    $notesFlag = '--generate-notes'
    if ($releaseNotes) {
        $notesPath = Write-ReleaseNotesFile -TagName $tagName -Notes $releaseNotes
        $notesFlag = "--notes-file `"$notesPath`""
    }
    Write-Note "Tag created locally. Push and publish when ready:"
    Write-Note "  git push origin $tagName"
    Write-Note "  gh release create $tagName $quoted $notesFlag"
    Write-Note "Or re-run with -Publish next time to do both."
}
elseif (-not $Ship) {
    Write-Note "Artifact built. Add -Tag to tag it, or -Publish to release it."
}

if ($Ship -and -not $isDryRun) {
    Write-Note "On the NAS at $(Get-NasReleaseDir -ReleaseVersion $releaseVersion)"
}
Write-Host ""
