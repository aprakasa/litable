//! Embeds the icon and version details in the Windows executable.

fn main() {
    println!("cargo::rerun-if-changed=assets/litable.ico");
    println!("cargo::rerun-if-changed=locales");

    #[cfg(windows)]
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        let mut resource = winresource::WindowsResource::new();
        resource
            .set_icon("assets/litable.ico")
            .set("ProductName", "Litable")
            .set("FileDescription", "Litable");
        resource.compile().expect("compiling the Windows resources");
    }
}
