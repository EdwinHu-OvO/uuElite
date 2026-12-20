#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

#[cfg(windows)]
mod audio;
#[cfg(windows)]
mod codec;
#[cfg(windows)]
mod firewall;
#[cfg(windows)]
mod keyboard;
#[cfg(windows)]
mod ncm;
#[cfg(windows)]
mod ncm_binding;
#[cfg(windows)]
mod present;
#[cfg(windows)]
mod streaming;
#[cfg(windows)]
mod viewport;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(windows)]
    ncm_binding::handle_command();
    #[cfg(windows)]
    firewall::handle_command();
    #[cfg(windows)]
    if std::env::args().any(|a| a == "--codec-verify") {
        codec::run_verify()?;
    } else if std::env::args().len() == 1 || std::env::args().any(|a| a == "--stream") {
        streaming::run()?;
    } else {
        present::run()?;
    }
    #[cfg(not(windows))]
    eprintln!("windows-present-probe requires Windows");
    Ok(())
}
