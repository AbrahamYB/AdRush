fn main() {
    // on Linux, find libcef.so in the program's own folder, so the app needs nothing set up around it
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-link-arg-bins=-Wl,-rpath,$ORIGIN");
    }
    tauri_build::build()
}
