//! On Windows, embeds the app icon and version details in UpdateDeck.exe.
//! Nothing to do on other platforms.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../assets/updatedeck.ico");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/updatedeck.ico")
            .set("ProductName", "UpdateDeck")
            .set("FileDescription", "UpdateDeck")
            .set("CompanyName", "UpdateDeck contributors")
            .set("LegalCopyright", "Licensed under the Apache License 2.0");
        res.compile().expect("couldn't embed the Windows icon and version resource");
    }
}
