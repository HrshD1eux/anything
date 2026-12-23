#[cfg(windows)]
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
#[cfg(windows)]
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

#[cfg(windows)]
#[inline]
fn unix_secs_to_filetime(secs: i64) -> FILETIME {
    let ticks = (secs.saturating_add(EPOCH_DIFF_SECS)).saturating_mul(10_000_000);
    FILETIME {
        dwLowDateTime: (ticks as u64 & 0xFFFF_FFFF) as u32,
        dwHighDateTime: ((ticks as u64 >> 32) & 0xFFFF_FFFF) as u32,
    }
}

/// Formats a Unix timestamp in the system's local timezone as `YYYY-MM-DD HH:MM`.
pub fn format_unix_secs(secs: i64) -> String {
    if secs <= 0 {
        return String::from("-");
    }
    #[cfg(windows)]
    {
        let ft = unix_secs_to_filetime(secs);
        let mut utc_st = SYSTEMTIME::default();
        let mut local_st = SYSTEMTIME::default();
        unsafe {
            if FileTimeToSystemTime(&ft, &mut utc_st).is_ok()
                && SystemTimeToTzSpecificLocalTime(None, &utc_st, &mut local_st).is_ok()
            {
                return format!(
                    "{:04}-{:02}-{:02} {:02}:{:02}",
                    local_st.wYear,
                    local_st.wMonth,
                    local_st.wDay,
                    local_st.wHour,
                    local_st.wMinute
                );
            }
        }
    }
    #[cfg(unix)]
    {
        let t = secs as libc::time_t;
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        let res = unsafe { libc::localtime_r(&t, &mut tm) };
        if !res.is_null() {
            return format!(
                "{:04}-{:02}-{:02} {:02}:{:02}",
                tm.tm_year + 1900,
                tm.tm_mon + 1,
                tm.tm_mday,
                tm.tm_hour,
                tm.tm_min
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
    #[cfg(windows)]
    {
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
    }
    #[cfg(unix)]
    {
        let t = now_unix_secs as libc::time_t;
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        if !unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
            return local_ymd_to_unix(
                (tm.tm_year + 1900) as i64,
                (tm.tm_mon + 1) as i64,
                tm.tm_mday as i64,
            );
        }
    }
    now_unix_secs - now_unix_secs.rem_euclid(86_400)
}

/// Converts a local `(year, month, day)` at `00:00:00` into Unix UTC seconds.
pub fn local_ymd_to_unix(y: i64, m: i64, d: i64) -> i64 {
    #[cfg(windows)]
    {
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
    }
    #[cfg(unix)]
    {
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        tm.tm_year = (y - 1900) as libc::c_int;
        tm.tm_mon = (m.clamp(1, 12) - 1) as libc::c_int;
        tm.tm_mday = d.clamp(1, 31) as libc::c_int;
        tm.tm_isdst = -1;
        let t = unsafe { libc::mktime(&mut tm) };
        if t != -1 {
            return t as i64;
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

/// Returns `(total_bytes, free_bytes)` reported by the OS for a volume or directory.
pub fn query_volume_space_bytes(root: &str) -> Option<(u64, u64)> {
    #[cfg(windows)]
    {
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
    #[cfg(unix)]
    {
        use std::ffi::CString;
        let trimmed = root.trim();
        let path_str = if trimmed.is_empty() { "/" } else { trimmed };
        let c_path = CString::new(path_str).ok()?;
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(c_path.as_ptr(), &mut st) } == 0 {
            let block = st.f_frsize as u64;
            let total = (st.f_blocks as u64).saturating_mul(block);
            let free = (st.f_bavail as u64).saturating_mul(block);
            if total > 0 {
                return Some((total, free));
            }
        }
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SizeDisplayUnit {
    #[default]
    AutoBytes,
    AutoBits,
    Bits,
    Bytes,
    Kilobits,
    Kilobytes,
    Megabits,
    Megabytes,
    Gigabits,
    Gigabytes,
    Terabits,
    Terabytes,
    Petabits,
    Petabytes,
    Exabits,
    Exabytes,
}

impl SizeDisplayUnit {
    pub const ALL: [SizeDisplayUnit; 16] = [
        SizeDisplayUnit::AutoBytes,
        SizeDisplayUnit::AutoBits,
        SizeDisplayUnit::Bits,
        SizeDisplayUnit::Bytes,
        SizeDisplayUnit::Kilobits,
        SizeDisplayUnit::Kilobytes,
        SizeDisplayUnit::Megabits,
        SizeDisplayUnit::Megabytes,
        SizeDisplayUnit::Gigabits,
        SizeDisplayUnit::Gigabytes,
        SizeDisplayUnit::Terabits,
        SizeDisplayUnit::Terabytes,
        SizeDisplayUnit::Petabits,
        SizeDisplayUnit::Petabytes,
        SizeDisplayUnit::Exabits,
        SizeDisplayUnit::Exabytes,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::AutoBytes => "Auto (B..EB+)",
            Self::AutoBits => "Auto Bits (b..Eb+)",
            Self::Bits => "b (bits)",
            Self::Bytes => "B (Bytes)",
            Self::Kilobits => "Kb",
            Self::Kilobytes => "KB",
            Self::Megabits => "Mb",
            Self::Megabytes => "MB",
            Self::Gigabits => "Gb",
            Self::Gigabytes => "GB",
            Self::Terabits => "Tb",
            Self::Terabytes => "TB",
            Self::Petabits => "Pb",
            Self::Petabytes => "PB",
            Self::Exabits => "Eb",
            Self::Exabytes => "EB",
        }
    }

    pub fn id_str(self) -> &'static str {
        match self {
            Self::AutoBytes => "auto_bytes",
            Self::AutoBits => "auto_bits",
            Self::Bits => "b",
            Self::Bytes => "B",
            Self::Kilobits => "Kb",
            Self::Kilobytes => "KB",
            Self::Megabits => "Mb",
            Self::Megabytes => "MB",
            Self::Gigabits => "Gb",
            Self::Gigabytes => "GB",
            Self::Terabits => "Tb",
            Self::Terabytes => "TB",
            Self::Petabits => "Pb",
            Self::Petabytes => "PB",
            Self::Exabits => "Eb",
            Self::Exabytes => "EB",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim() {
            "auto_bits" => Self::AutoBits,
            "b" => Self::Bits,
            "B" => Self::Bytes,
            "Kb" | "kb" => Self::Kilobits,
            "KB" => Self::Kilobytes,
            "Mb" | "mb" => Self::Megabits,
            "MB" => Self::Megabytes,
            "Gb" | "gb" => Self::Gigabits,
            "GB" => Self::Gigabytes,
            "Tb" | "tb" => Self::Terabits,
            "TB" => Self::Terabytes,
            "Pb" | "pb" => Self::Petabits,
            "PB" => Self::Petabytes,
            "Eb" | "eb" => Self::Exabits,
            "EB" => Self::Exabytes,
            _ => Self::AutoBytes,
        }
    }
}

/// Formats byte sizes concisely across B, KB, MB, GB, TB, PB, EB and above.
pub fn format_size(bytes: u64, is_dir: bool) -> String {
    format_size_with_unit(bytes, is_dir, SizeDisplayUnit::AutoBytes)
}

/// Formats byte sizes either automatically (Bytes/Bits from `b`/`B` past `PB`/`EB`+) or in a fixed unit.
pub fn format_size_with_unit(bytes: u64, is_dir: bool, unit: SizeDisplayUnit) -> String {
    if is_dir {
        return String::new();
    }
    const K: f64 = 1024.0;
    const UNITS_BYTES: [&str; 9] = ["B", "KB", "MB", "GB", "TB", "PB", "EB", "ZB", "YB"];
    const UNITS_BITS: [&str; 9] = ["b", "Kb", "Mb", "Gb", "Tb", "Pb", "Eb", "Zb", "Yb"];

    match unit {
        SizeDisplayUnit::AutoBytes => {
            if bytes < 1024 {
                return format!("{bytes} B");
            }
            let mut val = bytes as f64;
            let mut idx = 0usize;
            while val >= K && idx + 1 < UNITS_BYTES.len() {
                val /= K;
                idx += 1;
            }
            let prec = if idx >= 3 { 2 } else { 1 };
            format!("{val:.prec$} {}", UNITS_BYTES[idx])
        }
        SizeDisplayUnit::AutoBits => {
            let bits = (bytes as u128).saturating_mul(8);
            if bits < 1024 {
                return format!("{bits} b");
            }
            let mut val = bits as f64;
            let mut idx = 0usize;
            while val >= K && idx + 1 < UNITS_BITS.len() {
                val /= K;
                idx += 1;
            }
            let prec = if idx >= 3 { 2 } else { 1 };
            format!("{val:.prec$} {}", UNITS_BITS[idx])
        }
        SizeDisplayUnit::Bits => format!("{} b", (bytes as u128).saturating_mul(8)),
        SizeDisplayUnit::Bytes => format!("{bytes} B"),
        SizeDisplayUnit::Kilobits => format!("{:.2} Kb", (bytes as f64 * 8.0) / K),
        SizeDisplayUnit::Kilobytes => format!("{:.2} KB", bytes as f64 / K),
        SizeDisplayUnit::Megabits => format!("{:.2} Mb", (bytes as f64 * 8.0) / K.powi(2)),
        SizeDisplayUnit::Megabytes => format!("{:.2} MB", bytes as f64 / K.powi(2)),
        SizeDisplayUnit::Gigabits => format!("{:.2} Gb", (bytes as f64 * 8.0) / K.powi(3)),
        SizeDisplayUnit::Gigabytes => format!("{:.2} GB", bytes as f64 / K.powi(3)),
        SizeDisplayUnit::Terabits => format!("{:.2} Tb", (bytes as f64 * 8.0) / K.powi(4)),
        SizeDisplayUnit::Terabytes => format!("{:.2} TB", bytes as f64 / K.powi(4)),
        SizeDisplayUnit::Petabits => format!("{:.3} Pb", (bytes as f64 * 8.0) / K.powi(5)),
        SizeDisplayUnit::Petabytes => format!("{:.3} PB", bytes as f64 / K.powi(5)),
        SizeDisplayUnit::Exabits => format!("{:.4} Eb", (bytes as f64 * 8.0) / K.powi(6)),
        SizeDisplayUnit::Exabytes => format!("{:.4} EB", bytes as f64 / K.powi(6)),
    }
}
