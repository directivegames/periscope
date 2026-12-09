//! Puts the app icon into the Windows .exe, so Explorer and the taskbar show it.

fn main() -> std::io::Result<()> {
    let icon = "../../assets/icon/periscope.ico";
    println!("cargo:rerun-if-changed={icon}");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        winresource::WindowsResource::new()
            .set_icon(icon)
            // What Task Manager and the file's properties call it.
            .set("FileDescription", "Periscope host")
            .set("ProductName", "Periscope")
            .compile()?;
    }
    Ok(())
}
