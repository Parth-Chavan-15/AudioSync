fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default() == "android" {
        // Force libc++_shared.so into DT_NEEDED so Android's linker
        // resolves C++ ABI symbols (__cxa_pure_virtual etc.) in the
        // correct namespace automatically.
        println!("cargo:rustc-link-lib=c++_shared");
    }
    tauri_build::build();
}