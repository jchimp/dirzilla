# Settings for release.ps1 in this folder. This is the only release file a
# repo edits: release.ps1 is replaced whole when the template changes.
#
# Literal values only: strings in single quotes, $true or $false, and @()
# lists. No variables and no commands. Paths are repo-relative.
@{
    # Release files are named <ProjectName>-<version>...
    ProjectName = 'dirzilla'

    # Where the version lives. release.ps1 reads and writes it. In a workspace
    # this is the root Cargo.toml: the version in [workspace.package] is used
    # when there is one, otherwise the one in [package].
    VersionFile = 'Cargo.toml'

    # Where the release notes live. -Tag and -Publish stop unless its newest
    # version section matches VersionFile, and that section becomes the release
    # notes. Set to '' to turn this off and let GitHub generate the notes.
    ChangelogFile = 'CHANGELOG.md'

    # The binary to ship, as cargo names it ([[bin]] name, or the package
    # name). '' means the only binary in the workspace; with more than one,
    # the release stops and lists them.
    # dirzilla has one binary; named here so a second one later cannot ship by
    # accident.
    BinName = 'dirzilla'

    # Target triples to build. A *-windows-msvc target builds with cargo. Any
    # other target builds with cargo zigbuild, which needs zig and
    # cargo-zigbuild installed, and the target added with rustup:
    #   rustup target add x86_64-unknown-linux-musl
    #   cargo install --locked cargo-zigbuild
    # More than one target needs PackageMode = 'archives' or 'artifacts'.
    Targets = @(
        'x86_64-pc-windows-msvc'
        'x86_64-unknown-linux-musl'    # static Linux binary, runs on any distro
    )

    # Extra arguments for every cargo build, such as @('--features', 'x').
    # Not passed to cargo test.
    CargoArgs = @()

    # Link the C runtime into Windows binaries, so they run on a machine
    # without the Visual C++ redistributable. The build checks the result.
    StaticCrt = $true

    # Run the built binary with --version and check that it prints the release
    # version. Only for a target this machine can run. Set to $false if the
    # binary has no --version flag.
    VersionCheck = $true

    # Where the release binaries are collected. Wiped and rewritten on every
    # release, so point it somewhere disposable - never at release/ or target/,
    # and never at anything you edit by hand. Must be gitignored.
    BuildDir = 'dist'

    # Extra files and directories packed into every archive alongside the
    # binary. Used when PackageMode is 'zip' or 'archives'. A trailing slash
    # means "recurse this directory"; it lands in the archive under its own
    # name. Every entry must exist or the release fails before it builds.
    ExtraPayload = @(
        'README.md'
        'LICENSE'
    )

    # Extra files for the archives of Windows targets only. 'archives' mode.
    ExtraPayloadWindows = @(
        'scripts/install.ps1'    # lands at the zip root, next to the exe
        'scripts/install.cmd'    # double-click wrapper for install.ps1
    )

    # Extra files for the archives of every other target. 'archives' mode.
    # A script here must have LF line ends, or the release stops.
    ExtraPayloadUnix = @(
        'scripts/install.sh'     # lands at the archive root, next to the binary
    )

    # 'zip' puts the binary of the one target plus ExtraPayload into
    # <ProjectName>-<version>.zip.
    # 'archives' makes one archive per target, named
    # <ProjectName>-<version>-<target>: a .zip for Windows, and a .tar.gz for
    # anything else, which keeps the execute bit that a zip made on Windows
    # cannot hold. Each holds the binary, ExtraPayload and the extra payload
    # of its own kind.
    # 'artifacts' uploads each target's binary as it is, named
    # <ProjectName>-<version>-<target>[.exe], with no extra payload.
    PackageMode = 'archives'
}
