//! Embeds a Windows version resource in rdirstat.exe, so Explorer's Properties > Details tab
//! shows the version, product name and copyright from Cargo.toml.

fn main() {
    // The target, not the host: cfg!(windows) here would describe the machine running the
    // build script, which is wrong when building for Linux from Windows.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    // A missing resource compiler (rc.exe from the Windows SDK) fails the build rather than
    // shipping an exe with no version, because the release relies on it.
    winresource::WindowsResource::new()
        .compile()
        .expect("could not embed the Windows version resource (is the Windows SDK installed?)");
}
