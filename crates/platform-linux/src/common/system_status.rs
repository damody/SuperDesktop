//! Linux counterpart of `platform-win::common::system_status`.
//!
//! Audio: PipeWire `wpctl`, falling back to PulseAudio `pactl`.
//! Network and Wi-Fi: NetworkManager `nmcli`, falling back to `/sys/class/net`.
//! Power: `/sys/class/power_supply`. Input: fcitx5 or IBus.

use std::path::Path;
use std::sync::{Condvar, Mutex, Once};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use shell_provider_protocol::{
    AudioStatus, ClockCalendarStatus, InputProfile, InputProfileKind, InputStatus,
    MAX_WIFI_NETWORKS, NetworkStatus, PowerStatus, StatusAvailability, SystemStatusSnapshot,
    WifiNetwork, WifiStatus,
};

use crate::util;

const TOOL_TIMEOUT: Duration = Duration::from_secs(2);

fn run(program: &str, arguments: &[&str]) -> Option<String> {
    util::which(program)?;
    util::output_with_timeout(program, arguments, TOOL_TIMEOUT)
}

/// Runs a state-changing tool; the cached statuses are refreshed afterwards.
fn run_ok(program: &str, arguments: &[&str]) -> Result<(), String> {
    if util::which(program).is_none() {
        return Err(format!("{program} is not installed"));
    }
    if util::succeeds(program, arguments, Duration::from_secs(20)) {
        request_refresh();
        Ok(())
    } else {
        Err(format!("{program} {} failed", arguments.join(" ")))
    }
}

/// There is no COM apartment on Linux.
pub fn with_system_status_apartment<T>(read: impl FnOnce() -> T) -> T {
    read()
}

// ---- audio ------------------------------------------------------------------

pub fn audio_status() -> Result<AudioStatus, String> {
    if let Some(output) = run("wpctl", &["get-volume", "@DEFAULT_AUDIO_SINK@"]) {
        let (volume_percent, muted) = parse_wpctl_volume(&output).ok_or("unexpected wpctl output")?;
        return Ok(AudioStatus {
            endpoint_id: "pipewire:@DEFAULT_AUDIO_SINK@".into(),
            volume_percent,
            muted,
            outputs: Vec::new(),
            inputs: Vec::new(),
        });
    }
    let volume = run("pactl", &["get-sink-volume", "@DEFAULT_SINK@"]).ok_or("no PipeWire or PulseAudio control tool")?;
    let mute = run("pactl", &["get-sink-mute", "@DEFAULT_SINK@"]).ok_or("pactl mute query failed")?;
    let sink = run("pactl", &["get-default-sink"]).unwrap_or_default();
    Ok(AudioStatus {
        endpoint_id: format!("pulse:{}", sink.trim()),
        volume_percent: parse_pactl_volume(&volume).ok_or("unexpected pactl output")?,
        muted: mute.trim().ends_with("yes"),
        outputs: Vec::new(),
        inputs: Vec::new(),
    })
}

/// `Volume: 0.40 [MUTED]` → (40, true). Values above 1.0 are clamped.
fn parse_wpctl_volume(output: &str) -> Option<(u8, bool)> {
    let value = output.trim().strip_prefix("Volume:")?.split_whitespace().next()?;
    let volume = value.parse::<f32>().ok()?;
    Some(((volume * 100.0).round().clamp(0.0, 100.0) as u8, output.contains("[MUTED]")))
}

/// First channel percentage of `pactl get-sink-volume`.
fn parse_pactl_volume(output: &str) -> Option<u8> {
    output
        .split('/')
        .find_map(|part| part.trim().strip_suffix('%')?.trim().parse::<u32>().ok())
        .map(|value| value.min(100) as u8)
}

pub fn set_volume_and_observe(volume_percent: u8) -> Result<AudioStatus, String> {
    let percent = format!("{}%", volume_percent.min(100));
    if util::which("wpctl").is_some() {
        run_ok("wpctl", &["set-volume", "@DEFAULT_AUDIO_SINK@", &percent])?;
    } else {
        run_ok("pactl", &["set-sink-volume", "@DEFAULT_SINK@", &percent])?;
    }
    audio_status()
}

pub fn set_default_audio_device_and_observe(_device_id: &str) -> Result<AudioStatus, String> {
    Err("switching audio devices is not available on this platform".into())
}

pub fn set_mute_and_observe(muted: bool) -> Result<AudioStatus, String> {
    let value = if muted { "1" } else { "0" };
    if util::which("wpctl").is_some() {
        run_ok("wpctl", &["set-mute", "@DEFAULT_AUDIO_SINK@", value])?;
    } else {
        run_ok("pactl", &["set-sink-mute", "@DEFAULT_SINK@", value])?;
    }
    audio_status()
}

// ---- network ----------------------------------------------------------------

/// Splits an `nmcli -t` line on unescaped `:` and unescapes `\:` and `\\`.
fn split_terse(line: &str) -> Vec<String> {
    let mut fields = vec![String::new()];
    let mut chars = line.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                if let Some(next) = chars.next() {
                    fields.last_mut().map(|field| field.push(next));
                }
            }
            ':' => fields.push(String::new()),
            other => {
                fields.last_mut().map(|field| field.push(other));
            }
        }
    }
    fields
}

pub fn network_status() -> Result<NetworkStatus, String> {
    let Some(general) = run("nmcli", &["-t", "-f", "STATE,CONNECTIVITY", "general"]) else {
        return sysfs_network_status();
    };
    let fields = split_terse(general.trim());
    let connected = fields.first().is_some_and(|state| state.starts_with("connected"));
    let internet = fields.get(1).is_some_and(|connectivity| connectivity == "full");
    let display_name = run("nmcli", &["-t", "-f", "NAME,TYPE", "connection", "show", "--active"])
        .and_then(|output| primary_connection_name(&output))
        .unwrap_or_else(|| if connected { "Connected".into() } else { "Not connected".into() });
    Ok(NetworkStatus {
        connected,
        internet,
        display_name,
        wifi: wifi_status().unwrap_or_else(|reason| StatusAvailability::Unavailable { reason }),
    })
}

fn primary_connection_name(output: &str) -> Option<String> {
    output
        .lines()
        .map(split_terse)
        .find(|fields| fields.get(1).is_some_and(|kind| kind != "loopback" && kind != "bridge" && kind != "tun"))
        .and_then(|fields| fields.into_iter().next())
        .filter(|name| !name.is_empty())
}

fn sysfs_network_status() -> Result<NetworkStatus, String> {
    let entries = std::fs::read_dir("/sys/class/net").map_err(|error| format!("network interfaces: {error}"))?;
    let up = entries
        .flatten()
        .filter(|entry| entry.file_name() != "lo")
        .find(|entry| {
            std::fs::read_to_string(entry.path().join("operstate")).is_ok_and(|state| state.trim() == "up")
        })
        .map(|entry| entry.file_name().to_string_lossy().into_owned());
    Ok(NetworkStatus {
        connected: up.is_some(),
        internet: up.is_some(),
        display_name: up.unwrap_or_else(|| "Not connected".into()),
        wifi: StatusAvailability::Unavailable {
            reason: "NetworkManager is not available".into(),
        },
    })
}

pub fn wifi_status() -> Result<StatusAvailability<WifiStatus>, String> {
    let radio = run("nmcli", &["radio", "wifi"]).ok_or("NetworkManager is not available")?;
    let devices = run("nmcli", &["-t", "-f", "DEVICE,TYPE", "device"]).unwrap_or_default();
    if !devices.lines().map(split_terse).any(|fields| fields.get(1).is_some_and(|kind| kind == "wifi")) {
        return Ok(StatusAvailability::NotPresent);
    }
    let enabled = radio.trim() == "enabled";
    if !enabled {
        return Ok(StatusAvailability::Available(WifiStatus { enabled, networks: Vec::new() }));
    }
    let saved = run("nmcli", &["-t", "-f", "NAME,TYPE", "connection", "show"])
        .map(|output| {
            output
                .lines()
                .map(split_terse)
                .filter(|fields| fields.get(1).is_some_and(|kind| kind == "802-11-wireless"))
                .filter_map(|fields| fields.into_iter().next())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let active = run("nmcli", &["-t", "-f", "NAME,TYPE,DEVICE", "connection", "show", "--active"]).unwrap_or_default();
    let list = run(
        "nmcli",
        &["-t", "-f", "IN-USE,SSID,SIGNAL,SECURITY,DEVICE", "device", "wifi", "list", "--rescan", "no"],
    )
    .ok_or("Wi-Fi scan results are unavailable")?;
    Ok(StatusAvailability::Available(WifiStatus {
        enabled,
        networks: reduce_wifi_networks(parse_wifi_list(&list, &saved, &active)),
    }))
}

fn parse_wifi_list(list: &str, saved: &[String], active: &str) -> Vec<WifiNetwork> {
    let active = active
        .lines()
        .map(split_terse)
        .filter(|fields| fields.get(1).is_some_and(|kind| kind == "802-11-wireless"))
        .filter_map(|fields| Some((fields.first()?.clone(), fields.get(2)?.clone())))
        .collect::<Vec<_>>();
    list.lines()
        .map(split_terse)
        .filter_map(|fields| {
            let [in_use, ssid, signal, security, device] = fields.try_into().ok()?;
            if ssid.is_empty() || ssid == "--" {
                return None;
            }
            let profile_name = saved.iter().find(|name| **name == ssid).cloned();
            let connected = in_use.trim() == "*"
                || active.iter().any(|(name, active_device)| *name == ssid && *active_device == device);
            let secure = !security.trim().is_empty() && security.trim() != "--";
            Some(WifiNetwork {
                interface_id: device,
                connectable: profile_name.is_some() || !secure,
                profile_name,
                signal_quality: signal.parse::<u8>().unwrap_or(0).min(100),
                secure,
                connected,
                ssid,
            })
        })
        .collect()
}

pub fn refresh_wifi() -> Result<(), String> {
    run_ok("nmcli", &["device", "wifi", "rescan"])
}

pub fn connect_wifi_profile(interface_id: &str, profile_name: &str) -> Result<(), String> {
    run_ok("nmcli", &["connection", "up", "id", profile_name, "ifname", interface_id])
}

pub fn disconnect_wifi(interface_id: &str) -> Result<(), String> {
    run_ok("nmcli", &["device", "disconnect", interface_id])
}

// ---- power ------------------------------------------------------------------

pub fn power_status() -> Result<StatusAvailability<PowerStatus>, String> {
    power_status_in(Path::new("/sys/class/power_supply"))
}

fn power_status_in(root: &Path) -> Result<StatusAvailability<PowerStatus>, String> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Ok(StatusAvailability::NotPresent);
    };
    let read = |path: &Path, name: &str| std::fs::read_to_string(path.join(name)).ok().map(|value| value.trim().to_owned());
    let mut ac_online = false;
    let mut batteries = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        match read(&path, "type").as_deref() {
            Some("Mains") => ac_online |= read(&path, "online").as_deref() == Some("1"),
            // Peripheral batteries (mice, headsets) report scope=Device.
            Some("Battery") if read(&path, "scope").as_deref() != Some("Device") => {
                batteries.push((read(&path, "capacity"), read(&path, "status")));
            }
            _ => {}
        }
    }
    if batteries.is_empty() {
        return Ok(StatusAvailability::NotPresent);
    }
    let percents = batteries
        .iter()
        .filter_map(|(capacity, _)| capacity.as_deref()?.parse::<u32>().ok())
        .collect::<Vec<_>>();
    let battery_percent = (!percents.is_empty())
        .then(|| (percents.iter().sum::<u32>() / percents.len() as u32).min(100) as u8);
    let charging = batteries.iter().any(|(_, status)| status.as_deref() == Some("Charging"));
    Ok(StatusAvailability::Available(PowerStatus {
        ac_online,
        charging,
        battery_percent,
    }))
}

// ---- clock ------------------------------------------------------------------

pub fn clock_calendar_status() -> Result<ClockCalendarStatus, String> {
    let unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "system clock is before the Unix epoch".to_owned())?
        .as_millis()
        .try_into()
        .map_err(|_| "system clock value is out of range".to_owned())?;
    Ok(ClockCalendarStatus {
        unix_ms,
        locale: super::taskbar_status::user_locale_name().unwrap_or_else(|| "en-US".into()),
        time_zone: time_zone().ok_or("time zone identity is unavailable")?,
    })
}

fn time_zone() -> Option<String> {
    std::env::var("TZ")
        .ok()
        .map(|value| value.trim_start_matches(':').to_owned())
        .filter(|value| !value.is_empty())
        .or_else(|| {
            let target = std::fs::read_link("/etc/localtime").ok()?;
            let text = target.to_string_lossy().into_owned();
            text.split_once("zoneinfo/").map(|(_, zone)| zone.to_owned())
        })
        .or_else(|| std::fs::read_to_string("/etc/timezone").ok().map(|value| value.trim().to_owned()))
        .filter(|value| !value.is_empty())
}

// ---- input ------------------------------------------------------------------

fn input_profile(engine: &str, display_name: &str) -> InputProfile {
    InputProfile {
        id: format!("input:linux:{engine}"),
        language_tag: language_of(engine),
        display_name: display_name.to_owned(),
        input_method_name: engine.to_owned(),
        kind: InputProfileKind::LegacyKeyboardLayout,
        language_id: 0,
        tsf_class_id: None,
        tsf_profile_id: None,
        hkl: None,
    }
}

/// Rough language of an engine name, for the indicator label.
fn language_of(engine: &str) -> String {
    let name = engine.trim_start_matches("keyboard-").trim_start_matches("xkb:");
    match name {
        name if ["chewing", "boshiamy", "cangjie", "zhuyin", "array", "quick", "mcbopomofo"]
            .iter()
            .any(|known| name.contains(known)) => "zh-TW".into(),
        name if ["pinyin", "rime", "wubi", "libpinyin"].iter().any(|known| name.contains(known)) => "zh-CN".into(),
        name if ["mozc", "anthy", "kkc"].iter().any(|known| name.contains(known)) => "ja-JP".into(),
        name if ["hangul"].iter().any(|known| name.contains(known)) => "ko-KR".into(),
        "us" | "us::eng" => "en-US".into(),
        other => other.split([':', '-']).next().filter(|part| !part.is_empty()).unwrap_or("und").to_owned(),
    }
}

pub fn input_status() -> Result<InputStatus, String> {
    if let Some(current) = run("fcitx5-remote", &["-n"]).map(|value| value.trim().to_owned()).filter(|value| !value.is_empty()) {
        let mut engines = fcitx5_profile_engines();
        if !engines.contains(&current) {
            engines.push(current.clone());
        }
        return Ok(InputStatus {
            active_profile_id: input_profile(&current, &current).id,
            profiles: engines.iter().map(|engine| input_profile(engine, engine)).collect(),
        });
    }
    let current = run("ibus", &["engine"]).map(|value| value.trim().to_owned()).filter(|value| !value.is_empty());
    let sources = run("gsettings", &["get", "org.gnome.desktop.input-sources", "sources"])
        .map(|value| parse_gnome_sources(&value))
        .unwrap_or_default();
    let mut engines = sources
        .iter()
        .map(|(kind, name)| if kind == "xkb" { format!("xkb:{name}") } else { name.clone() })
        .collect::<Vec<_>>();
    let current = current.or_else(|| engines.first().cloned()).ok_or("no input method framework is running")?;
    if !engines.contains(&current) {
        engines.push(current.clone());
    }
    Ok(InputStatus {
        active_profile_id: input_profile(&current, &current).id,
        profiles: engines.iter().map(|engine| input_profile(engine, engine)).collect(),
    })
}

/// `[('xkb', 'us'), ('ibus', 'chewing')]`.
fn parse_gnome_sources(value: &str) -> Vec<(String, String)> {
    value
        .split('(')
        .skip(1)
        .filter_map(|tuple| {
            let mut parts = tuple.split('\'').filter(|part| !part.trim_matches([',', ' ', ')', ']']).is_empty());
            Some((parts.next()?.to_owned(), parts.next()?.to_owned()))
        })
        .collect()
}

/// Engine names listed in `~/.config/fcitx5/profile` (`Name=` of each item).
fn fcitx5_profile_engines() -> Vec<String> {
    util::config_home()
        .and_then(|config| std::fs::read_to_string(config.join("fcitx5/profile")).ok())
        .map(|text| parse_fcitx5_profile(&text))
        .unwrap_or_default()
}

fn parse_fcitx5_profile(text: &str) -> Vec<String> {
    let mut in_item = false;
    let mut engines = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_item = line.contains("/Items/");
            continue;
        }
        if in_item
            && let Some(name) = line.strip_prefix("Name=")
            && !name.is_empty()
            && !engines.iter().any(|engine| engine == name)
        {
            engines.push(name.to_owned());
        }
    }
    engines
}

pub fn request_input_profile(profile_id: &str, timeout: Duration) -> Result<InputStatus, String> {
    request_input_profile_for_session(profile_id, current_session_id()?, timeout)
}

pub fn current_session_id() -> Result<u32, String> {
    // SAFETY: getsid has no preconditions.
    let session = unsafe { libc::getsid(0) };
    u32::try_from(session).map_err(|_| "session id is unavailable".to_owned())
}

pub fn request_input_profile_for_session(
    profile_id: &str,
    expected_session_id: u32,
    timeout: Duration,
) -> Result<InputStatus, String> {
    if current_session_id()? != expected_session_id {
        return Err("input profile request is for another session".into());
    }
    let engine = profile_id.strip_prefix("input:linux:").ok_or("unknown input profile")?;
    if util::which("fcitx5-remote").is_some() && run("fcitx5-remote", &["-n"]).is_some() {
        run_ok("fcitx5-remote", &["-s", engine])?;
    } else {
        let engine = engine.strip_prefix("xkb:").map(|layout| format!("xkb:{layout}::eng")).unwrap_or_else(|| engine.to_owned());
        run_ok("ibus", &["engine", &engine])?;
    }
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let status = input_status()?;
        if status.active_profile_id == profile_id || std::time::Instant::now() >= deadline {
            return Ok(status);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub fn open_language_preferences() -> Result<(), String> {
    super::desktop::launch_settings_uri("gnome-control-center:keyboard")
        .map_err(|error| format!("keyboard settings launch failed: {error:?}"))
}

fn reduce_wifi_networks(networks: Vec<WifiNetwork>) -> Vec<WifiNetwork> {
    let mut by_ssid = std::collections::BTreeMap::<String, WifiNetwork>::new();
    for network in networks {
        let replace = by_ssid
            .get(&network.ssid)
            .is_none_or(|current| wifi_network_rank(&network) > wifi_network_rank(current));
        if replace {
            by_ssid.insert(network.ssid.clone(), network);
        }
    }
    let mut networks = by_ssid.into_values().collect::<Vec<_>>();
    networks.sort_by(|left, right| {
        right
            .connected
            .cmp(&left.connected)
            .then_with(|| {
                right
                    .profile_name
                    .is_some()
                    .cmp(&left.profile_name.is_some())
            })
            .then_with(|| right.signal_quality.cmp(&left.signal_quality))
            .then_with(|| left.ssid.cmp(&right.ssid))
    });
    networks.truncate(MAX_WIFI_NETWORKS);
    networks
}

fn wifi_network_rank(network: &WifiNetwork) -> (bool, bool, u8, bool) {
    (
        network.connected,
        network.profile_name.is_some(),
        network.signal_quality,
        network.connectable,
    )
}

fn available_or_unavailable<T>(result: Result<T, String>) -> StatusAvailability<T> {
    match result {
        Ok(value) => StatusAvailability::Available(value),
        Err(reason) => StatusAvailability::Unavailable { reason },
    }
}

pub fn system_status_snapshot(
    host_generation: u64,
    snapshot_generation: u64,
) -> Result<SystemStatusSnapshot, String> {
    if host_generation == 0 || snapshot_generation == 0 {
        return Err("system status generations must be non-zero".into());
    }
    let providers = cached_providers();
    Ok(SystemStatusSnapshot {
        host_generation,
        snapshot_generation,
        network: providers.network,
        audio: providers.audio,
        power: power_status().unwrap_or_else(|reason| StatusAvailability::Unavailable { reason }),
        clock: available_or_unavailable(clock_calendar_status()),
        input: providers.input,
        overflowed: false,
    })
}

// ---- provider cache -----------------------------------------------------------

/// Statuses read through command-line tools. Together they take hundreds of
/// milliseconds, far longer than a snapshot request may block, so a worker
/// keeps them fresh and snapshots read the latest copy.
#[derive(Clone)]
struct ToolProviders {
    network: StatusAvailability<NetworkStatus>,
    audio: StatusAvailability<AudioStatus>,
    input: StatusAvailability<InputStatus>,
}

impl ToolProviders {
    fn read() -> Self {
        Self {
            network: available_or_unavailable(network_status()),
            audio: available_or_unavailable(audio_status()),
            input: available_or_unavailable(input_status()),
        }
    }
}

const PROVIDER_REFRESH: Duration = Duration::from_secs(1);
const FIRST_READ_WAIT: Duration = Duration::from_secs(3);

static PROVIDERS: Mutex<Option<ToolProviders>> = Mutex::new(None);
static PROVIDERS_READY: Condvar = Condvar::new();
static REFRESH_REQUESTED: Mutex<bool> = Mutex::new(false);
static REFRESH_WAKE: Condvar = Condvar::new();
static PROVIDER_WORKER: Once = Once::new();

fn cached_providers() -> ToolProviders {
    PROVIDER_WORKER.call_once(|| {
        let spawned = std::thread::Builder::new()
            .name("system-status-tools".into())
            .spawn(|| loop {
                let providers = ToolProviders::read();
                if let Ok(mut slot) = PROVIDERS.lock() {
                    *slot = Some(providers);
                    PROVIDERS_READY.notify_all();
                }
                let Ok(requested) = REFRESH_REQUESTED.lock() else {
                    return;
                };
                let Ok((mut requested, _)) =
                    REFRESH_WAKE.wait_timeout_while(requested, PROVIDER_REFRESH, |requested| !*requested)
                else {
                    return;
                };
                *requested = false;
            });
        if spawned.is_err() {
            if let Ok(mut slot) = PROVIDERS.lock() {
                *slot = Some(ToolProviders::read());
            }
        }
    });
    let deadline = Instant::now() + FIRST_READ_WAIT;
    let Ok(mut slot) = PROVIDERS.lock() else {
        return ToolProviders::read();
    };
    while slot.is_none() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        slot = match PROVIDERS_READY.wait_timeout(slot, remaining) {
            Ok((slot, _)) => slot,
            Err(_) => return ToolProviders::read(),
        };
    }
    slot.clone().unwrap_or_else(|| ToolProviders {
        network: starting(),
        audio: starting(),
        input: starting(),
    })
}

fn starting<T>() -> StatusAvailability<T> {
    StatusAvailability::Unavailable { reason: "status tools are still starting".into() }
}

/// Refreshes the cached statuses right away, after a command changed them.
fn request_refresh() {
    if let Ok(mut requested) = REFRESH_REQUESTED.lock() {
        *requested = true;
        REFRESH_WAKE.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_tool_output_parses() {
        assert_eq!(parse_wpctl_volume("Volume: 0.40\n"), Some((40, false)));
        assert_eq!(parse_wpctl_volume("Volume: 1.50 [MUTED]\n"), Some((100, true)));
        assert_eq!(
            parse_pactl_volume("Volume: front-left: 26214 /  40% / -23.88 dB,   front-right: 26214 /  40% / -23.88 dB\n"),
            Some(40)
        );
    }

    #[test]
    fn nmcli_terse_fields_unescape_colons() {
        assert_eq!(split_terse(r"*:My\:Net:80:WPA2:wlan0"), vec!["*", "My:Net", "80", "WPA2", "wlan0"]);
        let networks = parse_wifi_list(
            " :Home:70:WPA2:wlan0\n*:Cafe:40::wlan0\n :Home:90:WPA2:wlan1\n :--:10::wlan0\n",
            &["Home".to_owned()],
            "Home:802-11-wireless:wlan1\n",
        );
        let reduced = reduce_wifi_networks(networks);
        assert_eq!(reduced.len(), 2);
        assert_eq!(reduced[0].ssid, "Home");
        assert!(reduced[0].connected && reduced[0].profile_name.is_some());
        assert_eq!(reduced[0].interface_id, "wlan1");
        assert!(reduced[1].connected && !reduced[1].secure && reduced[1].connectable);
        assert_eq!(primary_connection_name("lo:loopback\nHome:802-11-wireless\n").as_deref(), Some("Home"));
    }

    #[test]
    fn power_supply_tree_is_read() {
        let root = std::env::temp_dir().join(format!("sd-power-{}", std::process::id()));
        let write = |name: &str, file: &str, value: &str| {
            std::fs::create_dir_all(root.join(name)).unwrap();
            std::fs::write(root.join(name).join(file), value).unwrap();
        };
        assert_eq!(power_status_in(&root).unwrap(), StatusAvailability::NotPresent);
        write("AC", "type", "Mains\n");
        write("AC", "online", "1\n");
        write("BAT0", "type", "Battery\n");
        write("BAT0", "capacity", "80\n");
        write("BAT0", "status", "Charging\n");
        write("hidpp_battery_0", "type", "Battery\n");
        write("hidpp_battery_0", "scope", "Device\n");
        write("hidpp_battery_0", "capacity", "5\n");
        assert_eq!(
            power_status_in(&root).unwrap(),
            StatusAvailability::Available(PowerStatus { ac_online: true, charging: true, battery_percent: Some(80) })
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn input_sources_parse() {
        assert_eq!(
            parse_gnome_sources("[('xkb', 'us'), ('ibus', 'chewing')]"),
            vec![("xkb".to_owned(), "us".to_owned()), ("ibus".to_owned(), "chewing".to_owned())]
        );
        assert_eq!(
            parse_fcitx5_profile("[Groups/0]\nName=Default\n[Groups/0/Items/0]\nName=keyboard-us\n[Groups/0/Items/1]\nName=boshiamy\n"),
            vec!["keyboard-us", "boshiamy"]
        );
        assert_eq!(language_of("boshiamy"), "zh-TW");
        assert_eq!(language_of("keyboard-us"), "en-US");
    }

    #[test]
    fn snapshot_rejects_zero_generations() {
        assert!(system_status_snapshot(0, 1).is_err());
    }
}
