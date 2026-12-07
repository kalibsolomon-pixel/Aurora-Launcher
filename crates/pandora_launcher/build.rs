fn main() {
    windows();
}

#[cfg(windows)]
fn windows() {
    println!("cargo:rerun-if-changed=../../package/windows.ico");
    let mut res = winresource::WindowsResource::new();
    res.set_icon("../../package/windows.ico");
    res.set("ProductName", "Aurora Launcher");
    res.set("FileDescription", "Aurora Launcher");
    res.set("InternalName", "aurora-launcher");
    res.set("OriginalFilename", "aurora-launcher.exe");
    res.compile().unwrap();

    // Windows gives the main thread 1 MiB by default, which unoptimized GPUI rendering overflows (e.g. on the Skins page).
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/STACK:8388608");
    }
}

#[cfg(not(windows))]
fn windows() {}
