//! Embeds an Info.plist in `pons` on macOS (`-sectcreate __TEXT
//! __info_plist`). Its bundle identifier is what codesign names the binary
//! when it signs it, including when Tauri re-signs the sidecar inside
//! Pons.app, so the signature's identifier stays `dev.pons.cli` (L111). See
//! "Code signing" in docs/SPEC.md.

use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let version = env::var("CARGO_PKG_VERSION").unwrap();
    let entries = [
        ("CFBundleIdentifier", "dev.pons.cli"),
        ("CFBundleName", "Pons command line tool"),
        ("CFBundleExecutable", "pons"),
        ("CFBundleInfoDictionaryVersion", "6.0"),
        ("CFBundleShortVersionString", &version),
        ("CFBundleVersion", &version),
    ];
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
        "cargo:rustc-link-arg-bin=pons=-Wl,-sectcreate,__TEXT,__info_plist,{}",
        path.display()
    );
}
