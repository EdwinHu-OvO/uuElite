#[cfg(target_os = "macos")]
mod capture;
#[cfg(target_os = "macos")]
mod codec;
#[cfg(target_os = "macos")]
mod prores;
#[cfg(target_os = "macos")]
mod streaming;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(target_os = "macos")]
    {
        if std::env::args().any(|a| a == "--codec-verify") {
            codec::run_verify()?;
        } else if std::env::args().any(|a| a == "--codec-live") {
            codec::run_live_probe()?;
        } else if std::env::args().any(|a| a == "--stream") {
            streaming::run()?;
        } else if std::env::args().len() == 1 {
            // Finder launches are visible and persistent; argument-driven probes remain headless.
            let granted = capture::screen_access();
            poc_control::run_with_status(format!(
                "Screen recording permission: {}",
                if granted {
                    "granted"
                } else {
                    "required in System Settings"
                }
            ));
        } else {
            capture::run()?;
        }
    }
    #[cfg(not(target_os = "macos"))]
    eprintln!("macos-capture-probe requires macOS");
    Ok(())
}
