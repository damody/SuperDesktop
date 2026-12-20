//! Linux counterpart of `platform-win::common::admission`.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveAdmissionProbe {
    pub safe_mode: bool,
    pub process_session_id: u32,
    pub window_station: String,
    pub interactive: bool,
}

/// Admits a graphical session: a Wayland or X11 display must be reachable.
/// The "window station" reports which one.
pub fn probe_current_session() -> Result<LiveAdmissionProbe, &'static str> {
    let station = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        "wayland"
    } else if std::env::var_os("DISPLAY").is_some() {
        "x11"
    } else {
        return Err("no-graphical-session");
    };
    Ok(LiveAdmissionProbe {
        safe_mode: false,
        // SAFETY: getsid has no preconditions.
        process_session_id: unsafe { libc::getsid(0) }.max(1) as u32,
        window_station: station.to_owned(),
        interactive: true,
    })
}

/// GNOME's Wayland compositor offers neither layer-shell nor client-chosen
/// window positions, so panels docked to screen edges run through XWayland
/// there. `SUPERDESKTOP_BACKEND=wayland` keeps the native Wayland backend.
/// Must run before any thread is spawned.
pub fn prefer_xwayland_for_panels() {
    let forced_wayland = std::env::var("SUPERDESKTOP_BACKEND").is_ok_and(|value| value == "wayland");
    if forced_wayland || std::env::var_os("DISPLAY").is_none() || std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    // SAFETY: called at the start of `main`, before other threads exist.
    unsafe { std::env::remove_var("WAYLAND_DISPLAY") };
}
