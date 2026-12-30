fn main() {
    println!("cargo:rerun-if-changed=native/present.m");
    println!("cargo:rerun-if-changed=examples/present_probe/window.m");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    // The probe is a separate archive member, only linked by its example.
    cc::Build::new()
        .file("native/present.m")
        .file("examples/present_probe/window.m")
        .flag("-fobjc-arc")
        .flag("-std=c11")
        .flag("-mmacosx-version-min=14.2")
        .warnings(true)
        .compile("oink_present");
    for framework in [
        "Foundation",
        "AppKit",
        "AVFoundation",
        "VideoToolbox",
        "CoreMedia",
        "CoreVideo",
        "CoreGraphics",
        "QuartzCore",
    ] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}
