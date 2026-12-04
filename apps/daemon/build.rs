//! Embeds an Info.plist in `ponsd` on macOS (`-sectcreate __TEXT
//! __info_plist`), so the code signature binds a bundle identifier and the
//! privacy prompts have a name and a reason to show. Without one, macOS can't
//! remember a Documents grant for ponsd (L111). See "Code signing" in
//! docs/SPEC.md.

use std::{env, fs, path::PathBuf};

const IDENTIFIER: &str = "dev.pons.ponsd";
const NAME: &str = "Pons daemon";
const USAGE: &[(&str, &str)] = &[
    (
        "NSDocumentsFolderUsageDescription",
        "The Pons daemon keeps your repositories and lanes in sync, including repositories in your Documents folder.",
    ),
    (
        "NSDesktopFolderUsageDescription",
        "The Pons daemon keeps your repositories and lanes in sync, including repositories on your Desktop.",
    ),
    (
        "NSDownloadsFolderUsageDescription",
        "The Pons daemon keeps your repositories and lanes in sync, including repositories in your Downloads folder.",
    ),
    (
        "NSRemovableVolumesUsageDescription",
        "The Pons daemon keeps your repositories and lanes in sync, including repositories on removable drives.",
    ),
    (
        "NSNetworkVolumesUsageDescription",
        "The Pons daemon keeps your repositories and lanes in sync, including repositories on network drives.",
    ),
];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let version = env::var("CARGO_PKG_VERSION").unwrap();
    let mut entries = vec![
        ("CFBundleIdentifier", IDENTIFIER),
        ("CFBundleName", NAME),
        ("CFBundleDisplayName", NAME),
        ("CFBundleExecutable", "ponsd"),
        ("CFBundleInfoDictionaryVersion", "6.0"),
        ("CFBundleShortVersionString", &version),
        ("CFBundleVersion", &version),
    ];
    entries.extend_from_slice(USAGE);
    let mut plist = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n<dict>\n",
    );
    for (key, value) in entries {
        plist.push_str(&format!("  <key>{key}</key>\n  <string>{value}</string>\n"));
    }
    plist.push_str("</dict>\n</plist>\n");
    let path = PathBuf::from(env::var("OUT_DIR").unwrap()).join("Info.plist");
    fs::write(&path, plist).unwrap();
    println!(
        "cargo:rustc-link-arg-bin=ponsd=-Wl,-sectcreate,__TEXT,__info_plist,{}",
        path.display()
    );
}
