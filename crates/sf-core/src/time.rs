use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime,
    TzSpecificLocalTimeToSystemTime,
};

const EPOCH_DIFF_SECS: i64 = 11_644_473_600;

/// Converts a Windows FILETIME (100-ns intervals since 1601-01-01) to Unix seconds.
#[inline]
pub fn filetime_to_unix_secs(ft: i64) -> i64 {
    if ft <= 0 {
        return 0;
    }
    (ft / 10_000_000) - EPOCH_DIFF_SECS
}

#[inline]
fn unix_secs_to_filetime(secs: i64) -> FILETIME {
    let ticks = (secs.saturating_add(EPOCH_DIFF_SECS)).saturating_mul(10_000_000);
    FILETIME {
        dwLowDateTime: (ticks as u64 & 0xFFFF_FFFF) as u32,
        dwHighDateTime: ((ticks as u64 >> 32) & 0xFFFF_FFFF) as u32,
    }
}

/// Formats a Unix timestamp in the system's local Windows timezone as `YYYY-MM-DD HH:MM`.
pub fn format_unix_secs(secs: i64) -> String {
    if secs <= 0 {
        return String::from("-");
    }
    let ft = unix_secs_to_filetime(secs);
    let mut utc_st = SYSTEMTIME::default();
    let mut local_st = SYSTEMTIME::default();
    unsafe {
        if FileTimeToSystemTime(&ft, &mut utc_st).is_ok()
            && SystemTimeToTzSpecificLocalTime(None, &utc_st, &mut local_st).is_ok()
        {
            return format!(
                "{:04}-{:02}-{:02} {:02}:{:02}",
                local_st.wYear, local_st.wMonth, local_st.wDay, local_st.wHour, local_st.wMinute
            );
        }
    }
    format_unix_secs_utc(secs)
}

/// Formats a Unix timestamp in UTC as `YYYY-MM-DD HH:MM`.
pub fn format_unix_secs_utc(secs: i64) -> String {
    if secs <= 0 {
        return String::from("-");
    }
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;

    // Howard Hinnant's civil-from-days algorithm
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };

    format!("{year:04}-{m:02}-{d:02} {hour:02}:{minute:02}")
}

/// Returns the Unix UTC timestamp corresponding to local midnight (`00:00:00`) for the
/// local calendar date containing `now_unix_secs`.
pub fn local_midnight_unix(now_unix_secs: i64) -> i64 {
    if now_unix_secs <= 0 {
        return 0;
    }
    let ft = unix_secs_to_filetime(now_unix_secs);
    let mut utc_st = SYSTEMTIME::default();
    let mut local_st = SYSTEMTIME::default();
    unsafe {
        if FileTimeToSystemTime(&ft, &mut utc_st).is_ok()
            && SystemTimeToTzSpecificLocalTime(None, &utc_st, &mut local_st).is_ok()
        {
            return local_ymd_to_unix(
                local_st.wYear as i64,
                local_st.wMonth as i64,
                local_st.wDay as i64,
            );
        }
    }
    now_unix_secs - now_unix_secs.rem_euclid(86_400)
}

/// Converts a local `(year, month, day)` at `00:00:00` into Unix UTC seconds.
pub fn local_ymd_to_unix(y: i64, m: i64, d: i64) -> i64 {
    let local_st = SYSTEMTIME {
        wYear: y.clamp(1601, 9999) as u16,
        wMonth: m.clamp(1, 12) as u16,
        wDay: d.clamp(1, 31) as u16,
        wHour: 0,
        wMinute: 0,
        wSecond: 0,
        wMilliseconds: 0,
        wDayOfWeek: 0,
    };
    let mut utc_st = SYSTEMTIME::default();
    let mut ft = FILETIME::default();
    unsafe {
        if TzSpecificLocalTimeToSystemTime(None, &local_st, &mut utc_st).is_ok()
            && SystemTimeToFileTime(&utc_st, &mut ft).is_ok()
        {
            let raw = ((ft.dwHighDateTime as i64) << 32) | (ft.dwLowDateTime as u32 as i64);
            return filetime_to_unix_secs(raw);
        }
    }
    ymd_to_unix_utc(y, m, d)
}

fn ymd_to_unix_utc(y: i64, m: i64, d: i64) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    days * 86_400
}

/// Returns `(total_bytes, free_bytes)` reported by Windows `GetDiskFreeSpaceExW` for a volume or directory.
pub fn query_volume_space_bytes(root: &str) -> Option<(u64, u64)> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let mut path_str = root.trim().to_string();
    if path_str.is_empty() {
        return None;
    }
    if path_str.len() == 2 && path_str.ends_with(':') {
        path_str.push('\\');
    } else if !path_str.ends_with('\\') {
        path_str.push('\\');
    }
    let wide: Vec<u16> = OsStr::new(&path_str).encode_wide().chain(Some(0)).collect();
    let mut avail_caller = 0u64;
    let mut total_bytes = 0u64;
    let mut total_free = 0u64;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(wide.as_ptr()),
            Some(&mut avail_caller),
            Some(&mut total_bytes),
            Some(&mut total_free),
        )
    }
    .is_ok();
    if ok && total_bytes > 0 {
        Some((total_bytes, total_free))
    } else {
        None
    }
}

/// Formats byte sizes concisely for dense tabular display.
pub fn format_size(bytes: u64, is_dir: bool) -> String {
    if is_dir {
        return String::new();
    }
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    const TB: f64 = GB * 1024.0;

    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if b < MB {
        format!("{:.1} KB", b / KB)
    } else if b < GB {
        format!("{:.1} MB", b / MB)
    } else if b < TB {
        format!("{:.2} GB", b / GB)
    } else {
        format!("{:.2} TB", b / TB)
    }
}
