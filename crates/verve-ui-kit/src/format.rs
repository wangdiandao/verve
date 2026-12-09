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

/// Formats a Unix timestamp in milliseconds as a UTC wall-clock time (`HH:MM:SS.mmm`).
///
/// Negative timestamps are clamped to `"00:00:00.000"`.
pub fn format_unix_time_hms_ms(unix_ms: i64) -> String {
    if unix_ms <= 0 {
        return "00:00:00.000".to_owned();
    }
    let ms_of_day = (unix_ms as u64) % 86_400_000;
    let hours = ms_of_day / 3_600_000;
    let minutes = (ms_of_day % 3_600_000) / 60_000;
    let seconds = (ms_of_day % 60_000) / 1_000;
    let millis = ms_of_day % 1_000;

    let buf = [
        b'0' + (hours / 10) as u8,
        b'0' + (hours % 10) as u8,
        b':',
        b'0' + (minutes / 10) as u8,
        b'0' + (minutes % 10) as u8,
        b':',
        b'0' + (seconds / 10) as u8,
        b'0' + (seconds % 10) as u8,
        b'.',
        b'0' + (millis / 100) as u8,
        b'0' + ((millis / 10) % 10) as u8,
        b'0' + (millis % 10) as u8,
    ];
    std::str::from_utf8(&buf)
        .expect("UTC timestamp bytes are always valid ASCII")
        .to_owned()
}

/// Formats a Unix timestamp in seconds as a UTC calendar date (`YYYY-MM-DD`).
pub fn format_unix_date(unix_secs: i64) -> String {
    let days = unix_secs.div_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Formats a Unix timestamp in seconds as a UTC date and time (`YYYY-MM-DD HH:MM`).
pub fn format_unix_datetime(unix_secs: i64) -> String {
    let days = unix_secs.div_euclid(86_400);
    let secs_of_day = unix_secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}")
}

/// Howard Hinnant's Euclidean civil-date algorithm converting days since `1970-01-01`
/// into `(year, month, day)` in the proleptic Gregorian calendar.
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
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
    fn formats_unix_dates_and_datetimes_utc() {
        assert_eq!(format_unix_date(0), "1970-01-01");
        assert_eq!(format_unix_datetime(0), "1970-01-01 00:00");

        // 2000-02-29 12:34:56 UTC (century leap year)
        assert_eq!(format_unix_date(951_827_696), "2000-02-29");
        assert_eq!(format_unix_datetime(951_827_696), "2000-02-29 12:34");

        // 2024-02-29 23:59:59 UTC (modern leap day)
        assert_eq!(format_unix_date(1_709_251_199), "2024-02-29");
        assert_eq!(format_unix_datetime(1_709_251_199), "2024-02-29 23:59");

        // 2026-11-26 08:05:00 UTC
        assert_eq!(format_unix_date(1_795_680_300), "2026-11-26");
        assert_eq!(format_unix_datetime(1_795_680_300), "2026-11-26 08:05");
    }

    #[test]
    fn formats_unix_time_hms_ms_utc_and_clamps_negative() {
        assert_eq!(format_unix_time_hms_ms(-1), "00:00:00.000");
        assert_eq!(format_unix_time_hms_ms(i64::MIN), "00:00:00.000");
        assert_eq!(format_unix_time_hms_ms(0), "00:00:00.000");
        assert_eq!(format_unix_time_hms_ms(3_661_005), "01:01:01.005");
        // 2024-02-29 23:59:59.123 UTC
        assert_eq!(format_unix_time_hms_ms(1_709_251_199_123), "23:59:59.123");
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
}
