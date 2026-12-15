#[cfg(windows)]
mod codec;
#[cfg(windows)]
mod present;
#[cfg(windows)]
mod prores;
#[cfg(windows)]
mod streaming;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(windows)]
    if std::env::args().any(|a| a == "--codec-verify") {
        codec::run_verify()?;
    } else if std::env::args().any(|a| a == "--stream") {
        streaming::run()?;
    } else {
        present::run()?;
    }
    #[cfg(not(windows))]
    eprintln!("windows-present-probe requires Windows");
    Ok(())
}
