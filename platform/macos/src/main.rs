#[cfg(target_os = "macos")]
mod audio;
#[cfg(target_os = "macos")]
mod capture;
#[cfg(target_os = "macos")]
mod codec;
#[cfg(target_os = "macos")]
mod display_stream;
#[cfg(target_os = "macos")]
mod input;
#[cfg(target_os = "macos")]
mod keymap;
#[cfg(target_os = "macos")]
mod ncm;
#[cfg(target_os = "macos")]
mod streaming;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(target_os = "macos")]
    {
        if std::env::args().any(|a| a == "--codec-verify") {
            codec::run_verify()?;
        } else if std::env::args().any(|a| a == "--codec-live") {
            codec::run_live_probe()?;
        } else if std::env::args().len() == 1
            || std::env::args().any(|a| a == "--stream" || a.starts_with("-psn_"))
        {
            streaming::run()?;
        } else {
            capture::run()?;
        }
    }
    #[cfg(not(target_os = "macos"))]
    eprintln!("macos-capture-probe requires macOS");
    Ok(())
}
