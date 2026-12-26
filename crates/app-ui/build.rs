/// Gives the program its icon and name in the Explorer.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../assets/icon.ico");
    // The tool for it only exists on Windows.
    #[cfg(windows)]
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        winresource::WindowsResource::new()
            .set_icon("../../assets/icon.ico")
            .set("ProductName", "OpenLaser")
            .set("FileDescription", "OpenLaser")
            .compile()
            .expect("the icon can be added to the program");
    }
}
