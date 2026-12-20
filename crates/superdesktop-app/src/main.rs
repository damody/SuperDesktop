//! SuperDesktop composition-root entry point.

#[cfg(not(any(windows, target_os = "linux")))]
compile_error!("SuperDesktop is supported only on Windows and Linux targets.");

use superdesktop_app::{
    ExecutionRequest, run_owned_hotkey_verification_for, run_preflight, run_product,
    run_product_for,
};

fn main() {
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    #[cfg(target_os = "linux")]
    {
        platform_win::common::admission::prefer_xwayland_for_panels();
        // Desktop environments bind global shortcuts to commands; this
        // forwards one to the running SuperDesktop instance.
        if args.first().is_some_and(|arg| arg == "--shell-action") {
            use platform_win::common::shell_hotkey::{ShellHotkeyAction, send_shell_action};
            let Some(action) = args
                .get(1)
                .and_then(|value| value.to_str())
                .and_then(ShellHotkeyAction::from_name)
            else {
                eprintln!("unknown shell action");
                std::process::exit(2);
            };
            if let Err(reason) = send_shell_action(action) {
                eprintln!("shell action failed: {reason}");
                std::process::exit(3);
            }
            return;
        }
    }
    #[cfg(windows)]
    if args
        .first()
        .is_some_and(|arg| arg == "--guardian-parent-fixture")
    {
        let Some(path) = args.get(1).and_then(|value| value.to_str()) else {
            eprintln!("missing guardian terminal path");
            std::process::exit(2);
        };
        match superdesktop_app::run_guardian_parent_fixture(path) {
            Ok(pid) => println!("guardian-child-pid={pid}"),
            Err(reason) => {
                eprintln!("guardian parent fixture failed: {reason}");
                std::process::exit(3);
            }
        }
        return;
    }
    if args
        .first()
        .is_some_and(|arg| arg == "--verification-hold-ms")
    {
        let Some(milliseconds) = args
            .get(1)
            .and_then(|value| value.to_str())
            .and_then(|value| value.parse::<u64>().ok())
        else {
            eprintln!("invalid verification hold duration");
            std::process::exit(2);
        };
        if milliseconds > 60_000 {
            eprintln!("verification hold duration exceeds bound");
            std::process::exit(2);
        }
        if let Err(reason) = run_preflight(ExecutionRequest::default()) {
            eprintln!("verification preview failed: {reason}");
            std::process::exit(3);
        }
        std::thread::sleep(std::time::Duration::from_millis(milliseconds));
        return;
    }
    if args
        .first()
        .is_some_and(|arg| arg == "--verification-capture-ms")
    {
        let Some(milliseconds) = args
            .get(1)
            .and_then(|value| value.to_str())
            .and_then(|value| value.parse::<u64>().ok())
        else {
            eprintln!("invalid verification capture duration");
            std::process::exit(2);
        };
        if !(250..=60_000).contains(&milliseconds) {
            eprintln!("verification capture duration outside bounds");
            std::process::exit(2);
        }
        if let Err(reason) = run_product_for(
            ExecutionRequest::from_args(args.iter().skip(2).cloned()),
            Some(std::time::Duration::from_millis(milliseconds)),
        ) {
            eprintln!("verification capture failed: {reason}");
            std::process::exit(3);
        }
        return;
    }
    if args
        .first()
        .is_some_and(|arg| arg == "--verification-owned-hotkey-capture-ms")
    {
        let Some(milliseconds) = args
            .get(1)
            .and_then(|value| value.to_str())
            .and_then(|value| value.parse::<u64>().ok())
        else {
            eprintln!("invalid owned hotkey verification duration");
            std::process::exit(2);
        };
        if !(250..=60_000).contains(&milliseconds) {
            eprintln!("owned hotkey verification duration outside bounds");
            std::process::exit(2);
        }
        if let Err(reason) =
            run_owned_hotkey_verification_for(std::time::Duration::from_millis(milliseconds))
        {
            eprintln!("owned hotkey verification failed: {reason}");
            std::process::exit(3);
        }
        return;
    }
    let request = ExecutionRequest::from_product_args(args);
    if let Err(reason) = run_product(request) {
        eprintln!("SuperDesktop admission failed: {reason}");
        std::process::exit(2);
    }
}
