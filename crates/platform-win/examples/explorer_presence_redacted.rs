#[cfg(not(windows))]
fn main() {
    eprintln!("this example drives Windows-only evidence and is not available on this platform");
}

#[cfg(windows)]
fn main() {
    windows_example::main()
}

#[cfg(windows)]
mod windows_example {
pub(super) fn main() {
    match platform_win::common::explorer_recovery::trusted_explorer_shell_present() {
        Ok(present) => println!("trusted_explorer_shell_present={present}"),
        Err(error) => {
            eprintln!("explorer presence probe failed: {error}");
            std::process::exit(1);
        }
    }
}
}
