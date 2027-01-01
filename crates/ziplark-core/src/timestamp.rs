//! Shared timestamp conversion helpers across archive backends and UI.
//!
//! Avoids `time`'s `local-offset` feature because it fails with
//! `IndeterminateOffset` inside multi-threaded Unix processes (GUI, parallel
//! extraction, `cargo test`). Uses Win32 `TzSpecificLocalTimeToSystemTime*` /
//! `SystemTimeToTzSpecificLocalTime` on Windows and `mktime` / `localtime_r`
//! on Unix so DST rules for the target timestamp's own date are honoured.

/// Calendar date and wall-clock time without an attached timezone offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CivilDateTime {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

/// Number of 100-nanosecond ticks between 1601-01-01 00:00:00 UTC and 1970-01-01 00:00:00 UTC.
const WINDOWS_EPOCH_TO_UNIX_TICKS: i128 = 116_444_736_000_000_000;
const TICKS_PER_SEC: i128 = 10_000_000;

/// Convert a Windows FILETIME (100-nanosecond ticks since 1601-01-01 UTC) to Unix seconds.
/// Returns `None` for zero (unset) or out-of-range values.
pub(crate) fn windows_filetime_to_unix(ticks: u64) -> Option<i64> {
    if ticks == 0 {
        return None;
    }
    let unix_secs = (i128::from(ticks) - WINDOWS_EPOCH_TO_UNIX_TICKS).div_euclid(TICKS_PER_SEC);
    i64::try_from(unix_secs).ok()
}

#[cfg(windows)]
fn unix_to_filetime_ticks(unix_secs: i64) -> Option<u64> {
    let ticks = i128::from(unix_secs)
        .checked_mul(TICKS_PER_SEC)?
        .checked_add(WINDOWS_EPOCH_TO_UNIX_TICKS)?;
    u64::try_from(ticks).ok()
}

fn validate_civil(dt: CivilDateTime) -> Option<time::PrimitiveDateTime> {
    let month = time::Month::try_from(dt.month).ok()?;
    let date = time::Date::from_calendar_date(dt.year, month, dt.day).ok()?;
    let clock = time::Time::from_hms(dt.hour, dt.minute, dt.second).ok()?;
    Some(time::PrimitiveDateTime::new(date, clock))
}

fn utc_civil(unix_secs: i64) -> Option<CivilDateTime> {
    let odt = time::OffsetDateTime::from_unix_timestamp(unix_secs).ok()?;
    Some(CivilDateTime {
        year: odt.year(),
        month: u8::from(odt.month()),
        day: odt.day(),
        hour: odt.hour(),
        minute: odt.minute(),
        second: odt.second(),
    })
}

fn unpack_dos(date: u16, time: u16) -> Option<CivilDateTime> {
    if date == 0 {
        return None;
    }
    Some(CivilDateTime {
        year: ((date >> 9) & 0x7F) as i32 + 1980,
        month: ((date >> 5) & 0x0F) as u8,
        day: (date & 0x1F) as u8,
        hour: ((time >> 11) & 0x1F) as u8,
        minute: ((time >> 5) & 0x3F) as u8,
        second: ((time & 0x1F) * 2) as u8,
    })
}

/// Cached local timezone state for batch DOS timestamp decoding (avoids
/// querying the Windows timezone registry for every entry in large archives).
pub(crate) struct LocalTimeZone {
    #[cfg(windows)]
    dtzi: Option<windows_sys::Win32::System::Time::DYNAMIC_TIME_ZONE_INFORMATION>,
}

impl LocalTimeZone {
    /// Snapshot the current OS local timezone rules.
    pub(crate) fn current() -> Self {
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Time::{
                GetDynamicTimeZoneInformation, DYNAMIC_TIME_ZONE_INFORMATION,
            };
            // SAFETY: DYNAMIC_TIME_ZONE_INFORMATION is a plain C struct.
            let mut dtzi: DYNAMIC_TIME_ZONE_INFORMATION = unsafe { std::mem::zeroed() };
            let rc = unsafe { GetDynamicTimeZoneInformation(&mut dtzi) };
            // TIME_ZONE_ID_INVALID == u32::MAX
            Self {
                dtzi: (rc != u32::MAX).then_some(dtzi),
            }
        }
        #[cfg(not(windows))]
        {
            Self {}
        }
    }

    /// Interpret `dt` as local wall-clock time and convert to UTC Unix seconds.
    /// Returns `None` if `dt` is not a valid calendar date/time.
    pub(crate) fn local_civil_to_unix(&self, dt: CivilDateTime) -> Option<i64> {
        let pdt = validate_civil(dt)?;
        #[cfg(windows)]
        {
            if let Some(secs) = windows_local_to_unix(self.dtzi.as_ref(), dt) {
                return Some(secs);
            }
        }
        #[cfg(unix)]
        {
            let _ = self;
            if let Some(secs) = unix_local_to_unix(dt) {
                return Some(secs);
            }
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = self;
        }
        Some(pdt.assume_utc().unix_timestamp())
    }

    /// Convert MS-DOS `(date, time)` parts (local wall-clock time) to UTC Unix seconds.
    pub(crate) fn dos_parts_to_unix(&self, date: u16, time: u16) -> Option<i64> {
        self.local_civil_to_unix(unpack_dos(date, time)?)
    }

    /// Convert a packed 32-bit MS-DOS timestamp `(date << 16) | time` to UTC Unix seconds.
    pub(crate) fn dos_u32_to_unix(&self, dos: u32) -> Option<i64> {
        if dos == 0 {
            return None;
        }
        self.dos_parts_to_unix((dos >> 16) as u16, dos as u16)
    }
}

/// Interpret `dt` as local wall-clock time and convert to UTC Unix seconds.
/// Returns `None` if `dt` is not a valid calendar date/time.
#[cfg(test)]
pub(crate) fn local_civil_to_unix(dt: CivilDateTime) -> Option<i64> {
    let pdt = validate_civil(dt)?;
    #[cfg(windows)]
    {
        if let Some(secs) = windows_local_to_unix(None, dt) {
            return Some(secs);
        }
    }
    #[cfg(unix)]
    {
        if let Some(secs) = unix_local_to_unix(dt) {
            return Some(secs);
        }
    }
    Some(pdt.assume_utc().unix_timestamp())
}

/// Convert MS-DOS `(date, time)` parts (local wall-clock time) to UTC Unix seconds.
#[cfg(test)]
pub(crate) fn dos_parts_to_unix(date: u16, time: u16) -> Option<i64> {
    local_civil_to_unix(unpack_dos(date, time)?)
}

#[cfg(windows)]
fn windows_local_to_unix(
    dtzi: Option<&windows_sys::Win32::System::Time::DYNAMIC_TIME_ZONE_INFORMATION>,
    dt: CivilDateTime,
) -> Option<i64> {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::{
        SystemTimeToFileTime, TzSpecificLocalTimeToSystemTime, TzSpecificLocalTimeToSystemTimeEx,
    };

    let year = u16::try_from(dt.year).ok()?;
    let local_st = SYSTEMTIME {
        wYear: year,
        wMonth: u16::from(dt.month),
        wDayOfWeek: 0,
        wDay: u16::from(dt.day),
        wHour: u16::from(dt.hour),
        wMinute: u16::from(dt.minute),
        wSecond: u16::from(dt.second),
        wMilliseconds: 0,
    };
    let mut utc_st: SYSTEMTIME = unsafe { std::mem::zeroed() };
    let ok = match dtzi {
        Some(info) => {
            let r = unsafe { TzSpecificLocalTimeToSystemTimeEx(info, &local_st, &mut utc_st) };
            if r != 0 {
                r
            } else {
                unsafe { TzSpecificLocalTimeToSystemTime(std::ptr::null(), &local_st, &mut utc_st) }
            }
        }
        None => unsafe {
            TzSpecificLocalTimeToSystemTime(std::ptr::null(), &local_st, &mut utc_st)
        },
    };
    if ok == 0 {
        return None;
    }
    let mut ft: FILETIME = unsafe { std::mem::zeroed() };
    if unsafe { SystemTimeToFileTime(&utc_st, &mut ft) } == 0 {
        return None;
    }
    let ticks = (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime);
    windows_filetime_to_unix(ticks)
}

#[cfg(unix)]
fn unix_local_to_unix(dt: CivilDateTime) -> Option<i64> {
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = dt.year.checked_sub(1900)?;
    tm.tm_mon = i32::from(dt.month) - 1;
    tm.tm_mday = i32::from(dt.day);
    tm.tm_hour = i32::from(dt.hour);
    tm.tm_min = i32::from(dt.minute);
    tm.tm_sec = i32::from(dt.second);
    tm.tm_isdst = -1;
    // POSIX mktime sets tm_wday to 0..=6 on success; distinguish error from 1969-12-31 23:59:59 UTC.
    tm.tm_wday = -1;
    let t = unsafe { libc::mktime(&mut tm) };
    if t == -1 && tm.tm_wday == -1 {
        return None;
    }
    #[allow(clippy::useless_conversion)]
    Some(i64::from(t))
}

/// Convert UTC Unix seconds to local calendar date and wall-clock time.
/// Falls back to UTC if the platform conversion fails or the target platform
/// has no local-time backend.
pub fn unix_to_local_civil(unix_secs: i64) -> Option<CivilDateTime> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
        use windows_sys::Win32::System::Time::{
            FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime,
            SystemTimeToTzSpecificLocalTimeEx,
        };
        if let Some(ticks) = unix_to_filetime_ticks(unix_secs) {
            let ft = FILETIME {
                dwLowDateTime: ticks as u32,
                dwHighDateTime: (ticks >> 32) as u32,
            };
            let mut utc_st: SYSTEMTIME = unsafe { std::mem::zeroed() };
            let mut local_st: SYSTEMTIME = unsafe { std::mem::zeroed() };
            if unsafe { FileTimeToSystemTime(&ft, &mut utc_st) } != 0
                && (unsafe {
                    SystemTimeToTzSpecificLocalTimeEx(std::ptr::null(), &utc_st, &mut local_st)
                } != 0
                    || unsafe {
                        SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc_st, &mut local_st)
                    } != 0)
            {
                return Some(CivilDateTime {
                    year: i32::from(local_st.wYear),
                    month: local_st.wMonth as u8,
                    day: local_st.wDay as u8,
                    hour: local_st.wHour as u8,
                    minute: local_st.wMinute as u8,
                    second: local_st.wSecond as u8,
                });
            }
        }
    }
    #[cfg(unix)]
    {
        #[allow(irrefutable_let_patterns)]
        if let Ok(t) = libc::time_t::try_from(unix_secs) {
            let mut tm: libc::tm = unsafe { std::mem::zeroed() };
            if !unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
                if let Some(year) = tm.tm_year.checked_add(1900) {
                    return Some(CivilDateTime {
                        year,
                        month: (tm.tm_mon + 1) as u8,
                        day: tm.tm_mday as u8,
                        hour: tm.tm_hour as u8,
                        minute: tm.tm_min as u8,
                        second: tm.tm_sec.clamp(0, 59) as u8,
                    });
                }
            }
        }
    }
    utc_civil(unix_secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_filetime_handles_zero_and_valid_and_overflow() {
        assert_eq!(windows_filetime_to_unix(0), None);
        // 1970-01-01 00:00:00 UTC
        assert_eq!(windows_filetime_to_unix(116_444_736_000_000_000), Some(0));
        // 2026-09-15 20:36:10 UTC
        let ticks = (1_789_504_570u64 * 10_000_000) + 116_444_736_000_000_000;
        assert_eq!(windows_filetime_to_unix(ticks), Some(1_789_504_570));
        // Pre-1970 sub-second floors to -1 rather than truncating to 0
        assert_eq!(
            windows_filetime_to_unix(116_444_736_000_000_000 - 5_000_000),
            Some(-1)
        );
        // Extreme u64::MAX must not panic or overflow i64
        assert!(windows_filetime_to_unix(u64::MAX).is_some());
    }

    #[test]
    fn dos_rejects_invalid_calendar_dates() {
        // Zero date
        assert_eq!(dos_parts_to_unix(0, 0), None);
        // 2024-02-30 (invalid day even in leap year)
        let feb30 = ((2024 - 1980) << 9) | (2 << 5) | 30;
        assert_eq!(dos_parts_to_unix(feb30, 0), None);
        // 2023-02-29 (non-leap year)
        let feb29_nonleap = ((2023 - 1980) << 9) | (2 << 5) | 29;
        assert_eq!(dos_parts_to_unix(feb29_nonleap, 0), None);
        // Month 13
        let month13 = ((2024 - 1980) << 9) | (13 << 5) | 1;
        assert_eq!(dos_parts_to_unix(month13, 0), None);
        // Second 60 (raw 30)
        let valid_date = ((2024 - 1980) << 9) | (1 << 5) | 15;
        assert_eq!(dos_parts_to_unix(valid_date, 30), None);
    }

    #[test]
    fn local_round_trip_matches_cached_and_uncached_paths() {
        let date = ((2024 - 1980) << 9) | (6 << 5) | 15;
        let time = (14 << 11) | (30 << 5) | 20; // 14:30:40
        let tz = LocalTimeZone::current();
        let a = dos_parts_to_unix(date, time).unwrap();
        let b = tz.dos_parts_to_unix(date, time).unwrap();
        assert_eq!(a, b);
        let civil = unix_to_local_civil(a).unwrap();
        assert_eq!(
            civil,
            CivilDateTime {
                year: 2024,
                month: 6,
                day: 15,
                hour: 14,
                minute: 30,
                second: 40,
            }
        );
    }

    #[cfg(unix)]
    #[test]
    fn unix_timezone_and_dst_conversion_via_subprocess() {
        if let Ok(mode) = std::env::var("ZIPLYN_TEST_TZ_MODE") {
            let winter_utc = 1_705_321_810; // 2024-01-15 12:30:10 UTC
            let summer_utc = 1_721_046_610; // 2024-07-15 12:30:10 UTC
            match mode.as_str() {
                "shanghai" => {
                    // UTC+8 year-round
                    assert_eq!(
                        unix_to_local_civil(winter_utc),
                        Some(CivilDateTime {
                            year: 2024,
                            month: 1,
                            day: 15,
                            hour: 20,
                            minute: 30,
                            second: 10,
                        })
                    );
                    assert_eq!(
                        unix_to_local_civil(summer_utc),
                        Some(CivilDateTime {
                            year: 2024,
                            month: 7,
                            day: 15,
                            hour: 20,
                            minute: 30,
                            second: 10,
                        })
                    );
                    let winter_local = CivilDateTime {
                        year: 2024,
                        month: 1,
                        day: 15,
                        hour: 20,
                        minute: 30,
                        second: 10,
                    };
                    let summer_local = CivilDateTime {
                        year: 2024,
                        month: 7,
                        day: 15,
                        hour: 20,
                        minute: 30,
                        second: 10,
                    };
                    assert_eq!(local_civil_to_unix(winter_local), Some(winter_utc));
                    assert_eq!(local_civil_to_unix(summer_local), Some(summer_utc));
                }
                "newyork" => {
                    // EST (UTC-5) in January, EDT (UTC-4) in July
                    assert_eq!(
                        unix_to_local_civil(winter_utc),
                        Some(CivilDateTime {
                            year: 2024,
                            month: 1,
                            day: 15,
                            hour: 7,
                            minute: 30,
                            second: 10,
                        })
                    );
                    assert_eq!(
                        unix_to_local_civil(summer_utc),
                        Some(CivilDateTime {
                            year: 2024,
                            month: 7,
                            day: 15,
                            hour: 8,
                            minute: 30,
                            second: 10,
                        })
                    );
                    let winter_local = CivilDateTime {
                        year: 2024,
                        month: 1,
                        day: 15,
                        hour: 7,
                        minute: 30,
                        second: 10,
                    };
                    let summer_local = CivilDateTime {
                        year: 2024,
                        month: 7,
                        day: 15,
                        hour: 8,
                        minute: 30,
                        second: 10,
                    };
                    assert_eq!(local_civil_to_unix(winter_local), Some(winter_utc));
                    assert_eq!(local_civil_to_unix(summer_local), Some(summer_utc));
                }
                other => panic!("unexpected mode: {other}"),
            }
            return;
        }

        let exe = std::env::current_exe().unwrap();
        for (mode, tz) in [
            ("shanghai", "Asia/Shanghai"),
            ("newyork", "America/New_York"),
        ] {
            let status = std::process::Command::new(&exe)
                .args([
                    "--exact",
                    "timestamp::tests::unix_timezone_and_dst_conversion_via_subprocess",
                    "--nocapture",
                ])
                .env("TZ", tz)
                .env("ZIPLYN_TEST_TZ_MODE", mode)
                .status()
                .unwrap();
            assert!(status.success(), "TZ={tz} subprocess failed: {status}");
        }
    }
}
