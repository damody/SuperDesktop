#[cfg(not(windows))]
fn main() {
    eprintln!("this example drives Windows-only evidence and is not available on this platform");
}

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    windows_example::main()
}

#[cfg(windows)]
mod windows_example {
use std::process::ExitCode;

use platform_win::common::system_status::{
    audio_status, set_mute_and_observe, set_volume_and_observe,
};

fn print_status() -> Result<(), String> {
    let status = audio_status()?;
    println!(
        "{{\"volume_percent\":{},\"muted\":{}}}",
        status.volume_percent, status.muted
    );
    Ok(())
}

fn run() -> Result<(), String> {
    let mut arguments = std::env::args().skip(1);
    match arguments.next().as_deref() {
        Some("snapshot") if arguments.next().is_none() => print_status(),
        Some("restore") => {
            let volume = arguments
                .next()
                .ok_or("missing volume")?
                .parse::<u8>()
                .map_err(|error| format!("invalid volume: {error}"))?;
            let muted = arguments
                .next()
                .ok_or("missing mute state")?
                .parse::<bool>()
                .map_err(|error| format!("invalid mute state: {error}"))?;
            if arguments.next().is_some() {
                return Err("unexpected argument".into());
            }
            set_volume_and_observe(volume)?;
            set_mute_and_observe(muted)?;
            print_status()
        }
        _ => Err("usage: audio_status_control <snapshot|restore VOLUME MUTED>".into()),
    }
}

pub(super) fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("audio status control error: {error}");
            ExitCode::FAILURE
        }
    }
}
}
