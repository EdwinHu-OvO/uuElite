#[cfg(windows)]
mod present;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(windows)]
    present::run()?;
    #[cfg(not(windows))]
    eprintln!("windows-present-probe requires Windows");
    Ok(())
}
