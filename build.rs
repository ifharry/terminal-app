fn main() {
    #[cfg(target_os = "macos")]
    {
        println!("cargo:rerun-if-changed=macos/bridge.m");
        println!("cargo:rerun-if-changed=macos/bridge.h");
        cc::Build::new()
            .file("macos/bridge.m")
            .flag("-fobjc-arc")
            .flag("-fmodules")
            .flag("-mmacosx-version-min=14.0")
            .compile("terminal_app_macos");

        for fw in [
            "AppKit",
            "ApplicationServices",
            "CoreGraphics",
            "CoreMedia",
            "CoreVideo",
            "Foundation",
            "ScreenCaptureKit",
        ] {
            println!("cargo:rustc-link-lib=framework={fw}");
        }
    }
}
