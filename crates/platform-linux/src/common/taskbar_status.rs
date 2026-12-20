//! Linux counterpart of `platform-win::common::taskbar_status`.

use std::time::Duration;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LocalDateTime {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

pub fn local_date_time() -> LocalDateTime {
    local_date_time_with_next_second().0
}

pub fn local_date_time_with_next_second() -> (LocalDateTime, Duration) {
    let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `now` is valid writable storage for clock_gettime.
    unsafe { libc::clock_gettime(libc::CLOCK_REALTIME, &mut now) };
    // SAFETY: zeroed `tm` is a valid output buffer for localtime_r.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let seconds: libc::time_t = now.tv_sec;
    // SAFETY: both pointers reference live local storage.
    unsafe { libc::localtime_r(&seconds, &mut tm) };
    let local = LocalDateTime {
        year: tm.tm_year + 1900,
        month: (tm.tm_mon + 1) as u8,
        day: tm.tm_mday as u8,
        hour: tm.tm_hour as u8,
        minute: tm.tm_min as u8,
        second: tm.tm_sec.min(59) as u8,
    };
    let until_next_second = Duration::from_nanos(1_000_000_000 - now.tv_nsec.clamp(0, 999_999_999) as u64);
    (local, until_next_second)
}

/// BCP-47 name (`zh-TW`) of the user's time locale.
pub fn user_locale_name() -> Option<String> {
    ["LC_ALL", "LC_TIME", "LANG"]
        .into_iter()
        .filter_map(|name| std::env::var(name).ok())
        .find(|value| !value.is_empty())
        .and_then(|value| posix_locale_to_bcp47(&value))
}

fn posix_locale_to_bcp47(value: &str) -> Option<String> {
    let base = value.split(['.', '@']).next()?;
    if base.is_empty() || base == "C" || base == "POSIX" {
        return None;
    }
    Some(base.replace('_', "-"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_time_is_within_calendar_bounds() {
        let (value, next) = local_date_time_with_next_second();
        assert!((2020..=9999).contains(&value.year));
        assert!((1..=12).contains(&value.month));
        assert!((1..=31).contains(&value.day));
        assert!(value.hour < 24 && value.minute < 60 && value.second < 60);
        assert!(next <= Duration::from_secs(1));
    }

    #[test]
    fn posix_locales_convert_to_bcp47() {
        assert_eq!(posix_locale_to_bcp47("zh_TW.UTF-8").as_deref(), Some("zh-TW"));
        assert_eq!(posix_locale_to_bcp47("en_US@euro").as_deref(), Some("en-US"));
        assert_eq!(posix_locale_to_bcp47("C.UTF-8"), None);
        assert_eq!(posix_locale_to_bcp47("POSIX"), None);
    }
}
