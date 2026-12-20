//! Pure formatting helpers for byte counts, throughput rates, and durations.

use std::fmt::Write as _;

use gpui::SharedString;

const SIZE_UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];

const SECONDS_LABELS: [&str; 60] = [
    "0s", "1s", "2s", "3s", "4s", "5s", "6s", "7s", "8s", "9s", "10s", "11s", "12s", "13s", "14s",
    "15s", "16s", "17s", "18s", "19s", "20s", "21s", "22s", "23s", "24s", "25s", "26s", "27s",
    "28s", "29s", "30s", "31s", "32s", "33s", "34s", "35s", "36s", "37s", "38s", "39s", "40s",
    "41s", "42s", "43s", "44s", "45s", "46s", "47s", "48s", "49s", "50s", "51s", "52s", "53s",
    "54s", "55s", "56s", "57s", "58s", "59s",
];

/// Appends an unsigned decimal integer into `out` without invoking `core::fmt`.
pub(crate) fn push_u64(out: &mut String, mut value: u64) {
    let mut buf = [0_u8; 20];
    let mut idx = buf.len();
    loop {
        idx -= 1;
        buf[idx] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    if let Ok(digits) = std::str::from_utf8(&buf[idx..]) {
        out.push_str(digits);
    }
}

fn push_two_digits(out: &mut String, value: u64) {
    let digits = [b'0' + ((value / 10) % 10) as u8, b'0' + (value % 10) as u8];
    if let Ok(s) = std::str::from_utf8(&digits) {
        out.push_str(s);
    }
}

/// Appends a formatted binary (`1024`) byte count directly into `out` without allocating an
/// intermediate `String`.
pub fn write_bytes(out: &mut String, bytes: u64) {
    if bytes < 1024 {
        push_u64(out, bytes);
        out.push_str(" B");
        return;
    }

    let bit_len = u64::BITS - bytes.leading_zeros();
    let unit_index = (((bit_len - 1) / 10) as usize).min(SIZE_UNITS.len() - 1);
    let divisor = (1_u64 << (10 * unit_index)) as f64;
    let value = (bytes as f64) / divisor;
    let unit = SIZE_UNITS[unit_index];

    if unit_index <= 2 {
        let _ = write!(out, "{value:.1} {unit}");
    } else {
        let _ = write!(out, "{value:.2} {unit}");
    }
}

/// Appends a formatted throughput rate (`"<size>/s"`) directly into `out` without allocating an
/// intermediate `String`.
pub fn write_throughput_bps(out: &mut String, bytes_per_sec: u64) {
    write_bytes(out, bytes_per_sec);
    out.push_str("/s");
}

/// Appends a compact elapsed duration directly into `out` without allocating an intermediate `String`.
pub fn write_elapsed_compact(out: &mut String, elapsed_secs: u64) {
    if elapsed_secs < 60 {
        out.push_str(SECONDS_LABELS[elapsed_secs as usize]);
    } else if elapsed_secs < 3_600 {
        let minutes = elapsed_secs / 60;
        let seconds = elapsed_secs % 60;
        push_u64(out, minutes);
        out.push_str("m ");
        push_two_digits(out, seconds);
        out.push('s');
    } else if elapsed_secs < 86_400 {
        let hours = elapsed_secs / 3_600;
        let minutes = (elapsed_secs % 3_600) / 60;
        push_u64(out, hours);
        out.push_str("h ");
        push_two_digits(out, minutes);
        out.push('m');
    } else {
        let days = elapsed_secs / 86_400;
        let hours = (elapsed_secs % 86_400) / 3_600;
        push_u64(out, days);
        out.push_str("d ");
        push_u64(out, hours);
        out.push('h');
    }
}

/// Formats a byte count using binary (`1024`) units (e.g. `"0 B"`, `"512 B"`, `"1.5 KB"`, `"24.8 MB"`, `"3.20 GB"`).
pub fn format_bytes(bytes: u64) -> String {
    if bytes == 0 {
        return "0 B".to_owned();
    }
    let mut out = String::with_capacity(12);
    write_bytes(&mut out, bytes);
    out
}

/// Formats a byte count as a [`SharedString`], avoiding heap allocation for `0 B`.
pub fn format_bytes_shared(bytes: u64) -> SharedString {
    if bytes == 0 {
        return SharedString::new_static("0 B");
    }
    format_bytes(bytes).into()
}

/// Formats a throughput rate in bytes per second (e.g. `"0 B/s"`, `"12.4 KB/s"`, `"8.50 GB/s"`).
pub fn format_throughput_bps(bytes_per_sec: u64) -> String {
    if bytes_per_sec == 0 {
        return "0 B/s".to_owned();
    }
    let mut out = String::with_capacity(14);
    write_throughput_bps(&mut out, bytes_per_sec);
    out
}

/// Formats a throughput rate as a [`SharedString`], avoiding heap allocation for `0 B/s`.
pub fn format_throughput_bps_shared(bytes_per_sec: u64) -> SharedString {
    if bytes_per_sec == 0 {
        return SharedString::new_static("0 B/s");
    }
    format_throughput_bps(bytes_per_sec).into()
}

/// Formats an elapsed duration in seconds as `HH:MM:SS` (e.g. `"00:04:12"`, `"12:30:05"`).
pub fn format_duration_hms(secs: u64) -> String {
    let hours = secs / 3_600;
    let minutes = (secs % 3_600) / 60;
    let seconds = secs % 60;
    let mut out = String::with_capacity(10);
    if hours < 100 {
        push_two_digits(&mut out, hours);
    } else {
        push_u64(&mut out, hours);
    }
    out.push(':');
    push_two_digits(&mut out, minutes);
    out.push(':');
    push_two_digits(&mut out, seconds);
    out
}

/// Formats an elapsed duration in seconds as a compact human-readable string
/// (e.g. `"12s"`, `"4m 12s"`, `"2h 05m"`, `"1d 3h"`).
pub fn format_elapsed_compact(elapsed_secs: u64) -> String {
    if elapsed_secs < 60 {
        return SECONDS_LABELS[elapsed_secs as usize].to_owned();
    }
    let mut out = String::with_capacity(12);
    write_elapsed_compact(&mut out, elapsed_secs);
    out
}

/// Formats an elapsed duration as a compact [`SharedString`], avoiding heap allocation for `0..60`s.
pub fn format_elapsed_compact_shared(elapsed_secs: u64) -> SharedString {
    if elapsed_secs < 60 {
        return SharedString::new_static(SECONDS_LABELS[elapsed_secs as usize]);
    }
    format_elapsed_compact(elapsed_secs).into()
}

/// Civil date-time components in the proleptic Gregorian calendar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CivilDateTime {
    year: i64,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
}

/// Formats a Unix timestamp in milliseconds as a wall-clock time (`HH:MM:SS.mmm`) in the system
/// local time zone.
///
/// Non-positive timestamps (`<= 0`) are clamped to `"00:00:00.000"`.
pub fn format_unix_time_hms_ms(unix_ms: i64) -> String {
    if unix_ms <= 0 {
        return "00:00:00.000".to_owned();
    }
    let secs = unix_ms / 1_000;
    let millis = (unix_ms % 1_000) as u32;
    format_civil_time_hms_ms(local_civil_from_unix_secs(secs), millis)
}

/// Formats a Unix timestamp in seconds as a calendar date (`YYYY-MM-DD`) in the system local time
/// zone.
pub fn format_unix_date(unix_secs: i64) -> String {
    format_civil_date(local_civil_from_unix_secs(unix_secs))
}

/// Formats a Unix timestamp in seconds as a date and time (`YYYY-MM-DD HH:MM`) in the system
/// local time zone.
pub fn format_unix_datetime(unix_secs: i64) -> String {
    format_civil_datetime(local_civil_from_unix_secs(unix_secs))
}

/// Localized templates used by [`format_relative_time`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RelativeTimeLabels<'a> {
    /// Label returned when the elapsed time is under 60 seconds (including slight clock skew).
    pub just_now: &'a str,
    /// Template for minute-scale elapsed durations (`{n}` is replaced with the minute count).
    pub minutes_ago: &'a str,
    /// Template for hour-scale elapsed durations (`{n}` is replaced with the hour count).
    pub hours_ago: &'a str,
    /// Template for day-scale elapsed durations (`{n}` is replaced with the day count).
    pub days_ago: &'a str,
}

impl RelativeTimeLabels<'static> {
    /// Default English compact relative-time templates.
    pub const EN: Self = Self {
        just_now: "just now",
        minutes_ago: "{n}m ago",
        hours_ago: "{n}h ago",
        days_ago: "{n}d ago",
    };

    /// Default Simplified Chinese relative-time templates.
    pub const ZH: Self = Self {
        just_now: "刚刚",
        minutes_ago: "{n} 分钟前",
        hours_ago: "{n} 小时前",
        days_ago: "{n} 天前",
    };
}

/// Formats `unix_secs` relative to `now_unix_secs` using `labels`.
///
/// Elapsed spans below 60 seconds (or timestamps slightly ahead of `now_unix_secs` due to clock
/// skew) resolve to `labels.just_now`.
#[must_use]
pub fn format_relative_time(
    unix_secs: i64,
    now_unix_secs: i64,
    labels: RelativeTimeLabels<'_>,
) -> String {
    let elapsed = now_unix_secs.saturating_sub(unix_secs);
    if elapsed < 60 {
        return labels.just_now.to_owned();
    }
    if elapsed < 3_600 {
        return labels
            .minutes_ago
            .replace("{n}", &(elapsed / 60).to_string());
    }
    if elapsed < 86_400 {
        return labels
            .hours_ago
            .replace("{n}", &(elapsed / 3_600).to_string());
    }
    labels
        .days_ago
        .replace("{n}", &(elapsed / 86_400).to_string())
}

/// Parses an RFC 3339 timestamp string (`YYYY-MM-DDTHH:MM:SS(.frac)?(Z|[+-]HH:MM)`) into Unix
/// epoch seconds without panicking on invalid or non-ASCII input.
#[must_use]
pub fn parse_rfc3339_unix_secs(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if !trimmed.is_ascii() || trimmed.len() < 20 {
        return None;
    }
    let bytes = trimmed.as_bytes();
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't' | b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let year: i64 = trimmed[0..4].parse().ok()?;
    let month: u32 = trimmed[5..7].parse().ok()?;
    let day: u32 = trimmed[8..10].parse().ok()?;
    let hour: u32 = trimmed[11..13].parse().ok()?;
    let minute: u32 = trimmed[14..16].parse().ok()?;
    let second: u32 = trimmed[17..19].parse().ok()?;

    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let max_day = days_in_month(year, month);
    if day > max_day {
        return None;
    }

    let mut pos = 19;
    if bytes.get(pos) == Some(&b'.') {
        pos += 1;
        let frac_start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() {
            pos += 1;
        }
        if pos == frac_start {
            return None;
        }
    }

    let tz = &trimmed[pos..];
    let offset_secs: i64 = if tz.eq_ignore_ascii_case("Z") {
        0
    } else if tz.len() == 6 && matches!(tz.as_bytes()[0], b'+' | b'-') && tz.as_bytes()[3] == b':' {
        let sign: i64 = if tz.as_bytes()[0] == b'+' { 1 } else { -1 };
        let tz_h: i64 = tz[1..3].parse().ok()?;
        let tz_m: i64 = tz[4..6].parse().ok()?;
        if tz_h > 23 || tz_m > 59 {
            return None;
        }
        sign * (tz_h * 3_600 + tz_m * 60)
    } else {
        return None;
    };

    let days = days_from_civil(year, month, day);
    let secs_of_day = i64::from(hour) * 3_600 + i64::from(minute) * 60 + i64::from(second.min(59));
    days.checked_mul(86_400)?
        .checked_add(secs_of_day)?
        .checked_sub(offset_secs)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    let leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => 0,
    }
}

/// Howard Hinnant's civil-to-days algorithm (inverse of [`civil_from_days`]).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

fn format_civil_time_hms_ms(civil: CivilDateTime, millis: u32) -> String {
    let millis = millis.min(999);
    let buf = [
        b'0' + (civil.hour / 10) as u8,
        b'0' + (civil.hour % 10) as u8,
        b':',
        b'0' + (civil.minute / 10) as u8,
        b'0' + (civil.minute % 10) as u8,
        b':',
        b'0' + (civil.second / 10) as u8,
        b'0' + (civil.second % 10) as u8,
        b'.',
        b'0' + (millis / 100) as u8,
        b'0' + ((millis / 10) % 10) as u8,
        b'0' + (millis % 10) as u8,
    ];
    std::str::from_utf8(&buf)
        .expect("timestamp bytes are always valid ASCII")
        .to_owned()
}

fn format_civil_date(civil: CivilDateTime) -> String {
    format!("{:04}-{:02}-{:02}", civil.year, civil.month, civil.day)
}

fn format_civil_datetime(civil: CivilDateTime) -> String {
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        civil.year, civil.month, civil.day, civil.hour, civil.minute
    )
}

/// Converts a Unix timestamp in seconds into civil date-time components in the system local time
/// zone, falling back to UTC if the timestamp is outside the OS API's representable range.
fn local_civil_from_unix_secs(unix_secs: i64) -> CivilDateTime {
    platform_local_civil_from_unix_secs(unix_secs)
        .unwrap_or_else(|| utc_civil_from_unix_secs(unix_secs))
}

#[cfg(windows)]
fn platform_local_civil_from_unix_secs(unix_secs: i64) -> Option<CivilDateTime> {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::Time::SystemTimeToTzSpecificLocalTimeEx;

    let utc = utc_civil_from_unix_secs(unix_secs);
    // Win32 SYSTEMTIME accepts years 1601..=30827.
    if !(1601..=30_827).contains(&utc.year) {
        return None;
    }
    let utc_st = SYSTEMTIME {
        wYear: utc.year as u16,
        wMonth: utc.month as u16,
        wDayOfWeek: 0,
        wDay: utc.day as u16,
        wHour: utc.hour as u16,
        wMinute: utc.minute as u16,
        wSecond: utc.second as u16,
        wMilliseconds: 0,
    };
    let mut local_st = std::mem::MaybeUninit::<SYSTEMTIME>::zeroed();
    // SAFETY: `local_st` is a valid writable `SYSTEMTIME`, `utc_st` is initialized, and passing
    // `null` requests conversion with the current system dynamic time zone (including historical
    // DST rules for `utc_st.wYear`).
    let ok = unsafe {
        SystemTimeToTzSpecificLocalTimeEx(std::ptr::null(), &utc_st, local_st.as_mut_ptr())
    };
    if ok == 0 {
        return None;
    }
    // SAFETY: `SystemTimeToTzSpecificLocalTimeEx` succeeded and populated `local_st`.
    let local = unsafe { local_st.assume_init() };
    Some(CivilDateTime {
        year: i64::from(local.wYear),
        month: u32::from(local.wMonth),
        day: u32::from(local.wDay),
        hour: u32::from(local.wHour),
        minute: u32::from(local.wMinute),
        second: u32::from(local.wSecond),
    })
}

#[cfg(unix)]
fn platform_local_civil_from_unix_secs(unix_secs: i64) -> Option<CivilDateTime> {
    let time = libc::time_t::try_from(unix_secs).ok()?;
    let mut tm = std::mem::MaybeUninit::<libc::tm>::zeroed();
    // SAFETY: `time` and `tm` are valid pointers; `localtime_r` is thread-safe and writes into
    // `tm`, returning null on error.
    let ptr = unsafe { libc::localtime_r(&time, tm.as_mut_ptr()) };
    if ptr.is_null() {
        return None;
    }
    // SAFETY: `localtime_r` returned a non-null pointer indicating `tm` was initialized.
    let local = unsafe { tm.assume_init() };
    Some(CivilDateTime {
        year: i64::from(local.tm_year) + 1900,
        month: (local.tm_mon + 1).clamp(1, 12) as u32,
        day: local.tm_mday.clamp(1, 31) as u32,
        hour: local.tm_hour.clamp(0, 23) as u32,
        minute: local.tm_min.clamp(0, 59) as u32,
        second: local.tm_sec.clamp(0, 59) as u32,
    })
}

#[cfg(not(any(windows, unix)))]
fn platform_local_civil_from_unix_secs(_unix_secs: i64) -> Option<CivilDateTime> {
    None
}

fn utc_civil_from_unix_secs(unix_secs: i64) -> CivilDateTime {
    civil_from_unix_secs_with_offset(unix_secs, 0)
}

fn civil_from_unix_secs_with_offset(unix_secs: i64, offset_secs: i64) -> CivilDateTime {
    let shifted = unix_secs.saturating_add(offset_secs);
    let days = shifted.div_euclid(86_400);
    let secs_of_day = shifted.rem_euclid(86_400) as u32;
    let (year, month, day) = civil_from_days(days);
    CivilDateTime {
        year,
        month,
        day,
        hour: secs_of_day / 3_600,
        minute: (secs_of_day % 3_600) / 60,
        second: secs_of_day % 60,
    }
}

/// Howard Hinnant's Euclidean civil-date algorithm converting days since `1970-01-01`
/// into `(year, month, day)` in the proleptic Gregorian calendar.
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch.saturating_add(719_468);
    let era = if z >= 0 { z } else { z.saturating_sub(146_096) } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);
    (year, month as u32, day as u32)
}

/// Redacts embedded userinfo (`user:pass@`) and query/fragment parameters (`?token=...`) from a
/// URL while keeping scheme, host, and path recognizable for detail inspection.
#[must_use]
pub fn redact_url(url: &str) -> String {
    let trimmed = url.trim();
    let (scheme_prefix, rest) = match trimmed.split_once("://") {
        Some((scheme, rest)) => (format!("{scheme}://"), rest),
        None => (String::new(), trimmed),
    };
    let (before_query, had_query_or_frag) = match rest.split_once(['?', '#']) {
        Some((head, _)) => (head, true),
        None => (rest, false),
    };
    let (authority, path) = match before_query.split_once('/') {
        Some((auth, path)) => (auth, Some(path)),
        None => (before_query, None),
    };
    let host_part = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    if host_part.is_empty() {
        return "***".to_owned();
    }
    let mut out = format!("{scheme_prefix}{host_part}");
    if let Some(path) = path.filter(|p| !p.is_empty()) {
        out.push('/');
        out.push_str(path);
    }
    if had_query_or_frag {
        out.push_str("?***");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_byte_counts_across_units() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1023), "1023 B");
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(format_bytes(26_004_685), "24.8 MB");
        assert_eq!(format_bytes(3_435_973_837), "3.20 GB");
        assert_eq!(format_bytes(2 * 1024_u64.pow(4)), "2.00 TB");
    }

    #[test]
    fn formats_throughput_rates() {
        assert_eq!(format_throughput_bps(0), "0 B/s");
        assert_eq!(format_throughput_bps(768), "768 B/s");
        assert_eq!(format_throughput_bps(12_698), "12.4 KB/s");
        assert_eq!(format_throughput_bps(8_912_896), "8.5 MB/s");
        assert_eq!(format_throughput_bps(2_147_483_648), "2.00 GB/s");
    }

    #[test]
    fn formats_durations_hms() {
        assert_eq!(format_duration_hms(0), "00:00:00");
        assert_eq!(format_duration_hms(59), "00:00:59");
        assert_eq!(format_duration_hms(252), "00:04:12");
        assert_eq!(format_duration_hms(45_005), "12:30:05");
        assert_eq!(format_duration_hms(360_000), "100:00:00");
    }

    #[test]
    fn formats_civil_dates_and_datetimes_across_offsets() {
        let fmt_date = |ts, offset| format_civil_date(civil_from_unix_secs_with_offset(ts, offset));
        let fmt_dt =
            |ts, offset| format_civil_datetime(civil_from_unix_secs_with_offset(ts, offset));
        let fmt_hms = |ts, ms, offset| {
            format_civil_time_hms_ms(civil_from_unix_secs_with_offset(ts, offset), ms)
        };

        // UTC (offset = 0)
        assert_eq!(fmt_date(0, 0), "1970-01-01");
        assert_eq!(fmt_dt(0, 0), "1970-01-01 00:00");
        // 2000-02-29 12:34:56 UTC (century leap year)
        assert_eq!(fmt_date(951_827_696, 0), "2000-02-29");
        assert_eq!(fmt_dt(951_827_696, 0), "2000-02-29 12:34");
        // 2024-02-29 23:59:59 UTC (modern leap day)
        assert_eq!(fmt_date(1_709_251_199, 0), "2024-02-29");
        assert_eq!(fmt_dt(1_709_251_199, 0), "2024-02-29 23:59");
        assert_eq!(fmt_hms(1_709_251_199, 123, 0), "23:59:59.123");
        // 2026-11-26 08:05:00 UTC
        assert_eq!(fmt_date(1_795_680_300, 0), "2026-11-26");
        assert_eq!(fmt_dt(1_795_680_300, 0), "2026-11-26 08:05");

        // UTC+08:00 (rolls 2024-02-29 23:59:59 UTC into 2024-03-01 07:59:59)
        let plus_8h = 8 * 3_600;
        assert_eq!(fmt_date(1_709_251_199, plus_8h), "2024-03-01");
        assert_eq!(fmt_dt(1_709_251_199, plus_8h), "2024-03-01 07:59");
        assert_eq!(fmt_hms(1_709_251_199, 123, plus_8h), "07:59:59.123");
        assert_eq!(fmt_dt(1_795_680_300, plus_8h), "2026-11-26 16:05");

        // UTC-05:00 (rolls 2030-01-01 00:00:00 UTC back into 2029-12-31 19:00:00)
        let minus_5h = -5 * 3_600;
        assert_eq!(fmt_date(1_893_456_000, minus_5h), "2029-12-31");
        assert_eq!(fmt_dt(1_893_456_000, minus_5h), "2029-12-31 19:00");

        // UTC+05:30 (half-hour offset)
        let plus_5h30 = 5 * 3_600 + 30 * 60;
        assert_eq!(fmt_dt(1_795_680_300, plus_5h30), "2026-11-26 13:35");
    }

    #[test]
    fn formats_unix_timestamps_consistently_in_system_local_timezone() {
        assert_eq!(format_unix_time_hms_ms(-1), "00:00:00.000");
        assert_eq!(format_unix_time_hms_ms(i64::MIN), "00:00:00.000");
        assert_eq!(format_unix_time_hms_ms(0), "00:00:00.000");

        for ts in [3_661_i64, 951_827_696, 1_709_251_199, 1_795_680_300] {
            let date = format_unix_date(ts);
            let datetime = format_unix_datetime(ts);
            let hms_ms = format_unix_time_hms_ms(ts * 1_000 + 456);

            assert_eq!(date.len(), 10, "ts={ts}: {date}");
            assert_eq!(datetime.len(), 16, "ts={ts}: {datetime}");
            assert_eq!(hms_ms.len(), 12, "ts={ts}: {hms_ms}");
            assert!(
                datetime.starts_with(&date),
                "date `{date}` must match prefix of datetime `{datetime}`"
            );
            let hm = &datetime[11..16];
            assert!(
                hms_ms.starts_with(hm),
                "HH:MM `{hm}` must match prefix of `{hms_ms}`"
            );
            assert!(
                hms_ms.ends_with(".456"),
                "expected .456 suffix in `{hms_ms}`"
            );

            // Local civil time must lie within valid IANA timezone bounds (-12h..=+14h) of UTC.
            let local = local_civil_from_unix_secs(ts);
            let utc = utc_civil_from_unix_secs(ts);
            let to_approx_secs = |c: CivilDateTime| -> i64 {
                // Convert civil date-time back to days using Hinnant's inverse formula.
                let y = c.year - i64::from(c.month <= 2);
                let era = if y >= 0 { y } else { y - 399 } / 400;
                let yoe = (y - era * 400) as u64;
                let m = u64::from(c.month);
                let d = u64::from(c.day);
                let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
                let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
                let days = era * 146_097 + (doe as i64) - 719_468;
                days * 86_400
                    + i64::from(c.hour) * 3_600
                    + i64::from(c.minute) * 60
                    + i64::from(c.second)
            };
            let delta = to_approx_secs(local) - to_approx_secs(utc);
            assert!(
                (-12 * 3_600..=14 * 3_600).contains(&delta),
                "local offset {delta}s for ts={ts} outside [-12h, +14h]"
            );
        }

        // Out-of-range timestamps safely fall back without panicking.
        let _ = format_unix_date(i64::MIN);
        let _ = format_unix_datetime(i64::MAX);
    }

    #[test]
    fn formats_elapsed_durations_compactly() {
        assert_eq!(format_elapsed_compact(0), "0s");
        assert_eq!(format_elapsed_compact(12), "12s");
        assert_eq!(format_elapsed_compact(59), "59s");
        assert_eq!(format_elapsed_compact(60), "1m 00s");
        assert_eq!(format_elapsed_compact(65), "1m 05s");
        assert_eq!(format_elapsed_compact(252), "4m 12s");
        assert_eq!(format_elapsed_compact(3_600), "1h 00m");
        assert_eq!(format_elapsed_compact(7_500), "2h 05m");
        assert_eq!(format_elapsed_compact(86_400), "1d 0h");
        assert_eq!(format_elapsed_compact(97_200), "1d 3h");
    }

    #[test]
    fn write_and_shared_helpers_match_string_formatters_across_boundaries() {
        let samples = [
            0_u64,
            1,
            512,
            1023,
            1024,
            1536,
            (1_u64 << 20) - 1,
            1_u64 << 20,
            (1_u64 << 30) - 1,
            1_u64 << 30,
            (1_u64 << 40) - 1,
            1_u64 << 40,
            (1_u64 << 50) - 1,
            1_u64 << 50,
            u64::MAX,
        ];

        let mut buf = String::new();
        for bytes in samples {
            // Compare against reference division loop.
            let expected = if bytes < 1024 {
                format!("{bytes} B")
            } else {
                let mut value = bytes as f64;
                let mut idx = 0usize;
                while value >= 1024.0 && idx + 1 < SIZE_UNITS.len() {
                    value /= 1024.0;
                    idx += 1;
                }
                if idx <= 2 {
                    format!("{value:.1} {}", SIZE_UNITS[idx])
                } else {
                    format!("{value:.2} {}", SIZE_UNITS[idx])
                }
            };
            assert_eq!(format_bytes(bytes), expected, "bytes={bytes}");
            assert_eq!(format_bytes_shared(bytes).as_ref(), expected);
            assert_eq!(
                format_throughput_bps(bytes),
                format!("{expected}/s"),
                "bps={bytes}"
            );
            assert_eq!(
                format_throughput_bps_shared(bytes).as_ref(),
                format!("{expected}/s")
            );

            buf.clear();
            write_bytes(&mut buf, bytes);
            assert_eq!(buf, expected);

            buf.clear();
            write_throughput_bps(&mut buf, bytes);
            assert_eq!(buf, format!("{expected}/s"));
        }

        for secs in [0_u64, 1, 59, 60, 61, 3_599, 3_600, 86_399, 86_400, 200_000] {
            let expected = format_elapsed_compact(secs);
            assert_eq!(format_elapsed_compact_shared(secs).as_ref(), expected);
            buf.clear();
            write_elapsed_compact(&mut buf, secs);
            assert_eq!(buf, expected);
        }
    }

    #[test]
    fn redact_url_strips_tokens_and_userinfo() {
        assert_eq!(
            redact_url("https://3j28z.no-mad-sub.one/api/v1/client/subscribe?token=SUPERSECRET"),
            "https://3j28z.no-mad-sub.one/api/v1/client/subscribe?***"
        );
        assert_eq!(
            redact_url("https://user:pass@sub.example.com:8443/clash.yaml?k=v#frag"),
            "https://sub.example.com:8443/clash.yaml?***"
        );
        assert_eq!(
            redact_url("http://127.0.0.1:8080/sub"),
            "http://127.0.0.1:8080/sub"
        );
        assert_eq!(redact_url(""), "***");
    }

    #[test]
    fn format_relative_time_handles_scales_clock_skew_and_locales() {
        let now = 1_750_000_000_i64;
        assert_eq!(
            format_relative_time(now + 120, now, RelativeTimeLabels::EN),
            "just now"
        );
        assert_eq!(
            format_relative_time(now - 59, now, RelativeTimeLabels::EN),
            "just now"
        );
        assert_eq!(
            format_relative_time(now - 60, now, RelativeTimeLabels::EN),
            "1m ago"
        );
        assert_eq!(
            format_relative_time(now - 3_599, now, RelativeTimeLabels::EN),
            "59m ago"
        );
        assert_eq!(
            format_relative_time(now - 3_600, now, RelativeTimeLabels::EN),
            "1h ago"
        );
        assert_eq!(
            format_relative_time(now - 86_400 * 3, now, RelativeTimeLabels::EN),
            "3d ago"
        );
        assert_eq!(
            format_relative_time(now - 10, now, RelativeTimeLabels::ZH),
            "刚刚"
        );
        assert_eq!(
            format_relative_time(now - 300, now, RelativeTimeLabels::ZH),
            "5 分钟前"
        );
        assert_eq!(
            format_relative_time(now - 7_200, now, RelativeTimeLabels::ZH),
            "2 小时前"
        );
        assert_eq!(
            format_relative_time(now - 86_400 * 2, now, RelativeTimeLabels::ZH),
            "2 天前"
        );
    }

    #[test]
    fn parse_rfc3339_unix_secs_handles_offsets_fractional_and_invalid_inputs() {
        assert_eq!(parse_rfc3339_unix_secs("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_rfc3339_unix_secs("2026-04-15T12:30:00+08:00"),
            parse_rfc3339_unix_secs("2026-04-15T04:30:00.123456Z")
        );
        assert_eq!(
            parse_rfc3339_unix_secs("2024-02-29T23:59:59-04:00"),
            parse_rfc3339_unix_secs("2024-03-01T03:59:59Z")
        );
        assert_eq!(parse_rfc3339_unix_secs("2025-02-29T00:00:00Z"), None);
        assert_eq!(parse_rfc3339_unix_secs("not-a-timestamp"), None);
        assert_eq!(parse_rfc3339_unix_secs("2026-04-15T12:00:00中"), None);
    }
}
