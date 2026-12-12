#![windows_subsystem = "windows"]

use std::{env, fs, io, process::Command};

fn main() -> io::Result<()> {
    let page = env::temp_dir().join("QuayManHinh-demo-v1.html");
    fs::write(&page, include_bytes!("demo.html"))?;
    Command::new("explorer.exe").arg(page).spawn()?;
    Ok(())
}
