fn main() {
    println!("cargo:rerun-if-changed=src/connection/macos.m");
    println!("cargo:rerun-if-changed=src/media/video.m");
    println!("cargo:rerun-if-changed=src/browser/macos.m");
    println!("cargo:rerun-if-changed=src/open_in/macos.m");
    println!("cargo:rerun-if-changed=src/keep_awake/macos.m");
    println!("cargo:rerun-if-changed=src/visualization/macos.m");
    println!("cargo:rerun-if-changed=kiln.rc");
    println!("cargo:rerun-if-changed=../../packaging/icons/kiln.ico");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        // GPUI loads the window icon from resource id 1 of the executable,
        // which Alt-Tab, the taskbar and Explorer also read.
        embed_resource::compile("kiln.rc", embed_resource::NONE)
            .manifest_optional()
            .unwrap();
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        cc::Build::new()
            .file("src/visualization/macos.m")
            .file("src/media/video.m")
            .file("src/browser/macos.m")
            .file("src/open_in/macos.m")
            .file("src/keep_awake/macos.m")
            .file("src/connection/macos.m")
            .flag("-fobjc-arc")
            .compile("kiln_visualization");
        println!("cargo:rustc-link-lib=framework=AppKit");
        println!("cargo:rustc-link-lib=framework=SystemConfiguration");
        println!("cargo:rustc-link-lib=framework=AVFoundation");
        println!("cargo:rustc-link-lib=framework=CoreGraphics");
        println!("cargo:rustc-link-lib=framework=CoreMedia");
        println!("cargo:rustc-link-lib=framework=WebKit");
    }
}
