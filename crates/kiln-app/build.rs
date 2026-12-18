fn main() {
    println!("cargo:rerun-if-changed=src/connection/macos.m");
    println!("cargo:rerun-if-changed=src/media/video.m");
    println!("cargo:rerun-if-changed=src/browser/macos.m");
    println!("cargo:rerun-if-changed=src/open_in/macos.m");
    println!("cargo:rerun-if-changed=src/keep_awake/macos.m");
    println!("cargo:rerun-if-changed=src/visualization/macos.m");
    println!("cargo:rerun-if-changed=kiln.rc");
    println!("cargo:rerun-if-changed=../../packaging/icons/kiln.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_windows_resources();
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
        println!("cargo:rerun-if-changed=src/browser/automation.js");
        let script = include_str!("src/browser/automation.js");
        std::fs::write(
            out.join("kiln-automation.h"),
            format!(r#"static NSString *const AUTOMATION = @R"JS({script})JS";"#),
        )
        .expect("write browser automation header");
        cc::Build::new()
            .include(out)
            .file("src/visualization/macos.m")
            .file("src/media/video.m")
            .file("src/browser/macos.m")
            .file("src/open_in/macos.m")
            .file("src/keep_awake/macos.m")
            .file("src/connection/macos.m")
            .flag("-fobjc-arc")
            .compile("kiln_visualization");
        println!("cargo:rustc-link-lib=framework=AppKit");
        println!("cargo:rustc-link-lib=framework=Network");
        println!("cargo:rustc-link-lib=framework=AVFoundation");
        println!("cargo:rustc-link-lib=framework=CoreGraphics");
        println!("cargo:rustc-link-lib=framework=CoreMedia");
        println!("cargo:rustc-link-lib=framework=WebKit");
    }
}

fn embed_windows_resources() {
    let out_dir = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let version = env!("CARGO_PKG_VERSION");
    let major = env!("CARGO_PKG_VERSION_MAJOR");
    let minor = env!("CARGO_PKG_VERSION_MINOR");
    let patch = env!("CARGO_PKG_VERSION_PATCH");
    std::fs::write(
        out_dir.join("kiln-version.h"),
        format!(
            "#define KILN_VERSION {major},{minor},{patch},0\n\
             #define KILN_VERSION_STRING \"{version}\"\n"
        ),
    )
    .expect("write Windows version resource header");

    embed_resource::compile("kiln.rc", embed_resource::NONE)
        .manifest_required()
        .expect("embed Kiln's Windows application resources");
}
