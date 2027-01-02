fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }

    let bridge = "src/macos/decoder.m";
    println!("cargo:rerun-if-changed={bridge}");
    println!("cargo:rerun-if-changed=src/macos/image.h");
    println!("cargo:rerun-if-changed=src/metal/metal.m");
    cc::Build::new()
        .std("gnu11")
        .flag("-fobjc-arc")
        .flag("-fblocks")
        .file(bridge)
        .file("src/metal/metal.m")
        .compile("airhand_player_vt");
    println!("cargo:rustc-link-lib=objc");
    for framework in [
        "AppKit",
        "CoreFoundation",
        "CoreGraphics",
        "CoreMedia",
        "CoreVideo",
        "Foundation",
        "Metal",
        "QuartzCore",
        "VideoToolbox",
    ] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}
