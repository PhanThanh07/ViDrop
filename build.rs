use std::{env, io};

fn main() -> io::Result<()> {
    println!("cargo:rerun-if-changed=assets/icons/icon.ico");

    if env::var_os("CARGO_CFG_WINDOWS").is_some() {
        let mut res = winresource::WindowsResource::new();
        // GPUI loads icon resource ID 1 (PCWSTR(1 as _)) for the window class & taskbar
        res.set_icon_with_id("assets/icons/icon.ico", "1");
        res.set("ProductName", "Vi Drop");
        res.set("FileDescription", "Vi Drop - Truyền & Nhận File An Toàn Qua Wi-Fi");
        res.compile()?;
    }

    Ok(())
}
