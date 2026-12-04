//! Message timestamps in the user's local time zone.

/// "15:37" for today, "2026-12-04 15:37" otherwise. `iso` is Discord's ISO 8601 UTC timestamp.
pub fn short(iso: &str) -> String {
    let Some(utc) = parse(iso) else {
        return String::new();
    };
    let (t, today) = (local(utc), local_now());
    if (t.0, t.1, t.2) == (today.0, today.1, today.2) {
        format!("{:02}:{:02}", t.3, t.4)
    } else {
        format!("{:04}-{:02}-{:02} {:02}:{:02}", t.0, t.1, t.2, t.3, t.4)
    }
}

type Stamp = (u16, u16, u16, u16, u16); // year, month, day, hour, minute

fn parse(iso: &str) -> Option<Stamp> {
    let n = |r: std::ops::Range<usize>| iso.get(r)?.parse::<u16>().ok();
    // YYYY-MM-DDTHH:MM
    (iso.get(4..5)? == "-" && iso.get(10..11)? == "T").then_some((
        n(0..4)?,
        n(5..7)?,
        n(8..10)?,
        n(11..13)?,
        n(14..16)?,
    ))
}

#[cfg(windows)]
fn local(t: Stamp) -> Stamp {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::Time::SystemTimeToTzSpecificLocalTime;
    let utc = SYSTEMTIME {
        wYear: t.0,
        wMonth: t.1,
        wDayOfWeek: 0,
        wDay: t.2,
        wHour: t.3,
        wMinute: t.4,
        wSecond: 0,
        wMilliseconds: 0,
    };
    let mut out = utc;
    // SAFETY: both pointers are valid SYSTEMTIMEs; a null zone means the current one.
    if unsafe { SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut out) } == 0 {
        return t;
    }
    (out.wYear, out.wMonth, out.wDay, out.wHour, out.wMinute)
}

#[cfg(windows)]
fn local_now() -> Stamp {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let mut t: SYSTEMTIME = unsafe { std::mem::zeroed() };
    // SAFETY: `t` is a valid out pointer.
    unsafe { GetLocalTime(&mut t) };
    (t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute)
}

// shortcut: off Windows (tests, Linux builds) times stay in UTC; the product is Windows-only.
#[cfg(not(windows))]
fn local(t: Stamp) -> Stamp {
    t
}

#[cfg(not(windows))]
fn local_now() -> Stamp {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    // civil-from-days (Howard Hinnant)
    let days = (secs / 86_400) as i64 + 719_468;
    let era = days / 146_097;
    let doe = days - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (
        y as u16,
        m as u16,
        d as u16,
        ((secs / 3600) % 24) as u16,
        ((secs / 60) % 60) as u16,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_discord_timestamps() {
        assert_eq!(
            parse("2026-12-04T15:37:01.123000+00:00"),
            Some((2026, 12, 4, 15, 37))
        );
        assert_eq!(parse(""), None);
        assert_eq!(parse("garbage-garbage"), None);
    }

    #[test]
    fn old_dates_show_the_date() {
        assert_eq!(
            short("2001-02-03T04:05:06+00:00").len(),
            "2001-02-03 04:05".len()
        );
        assert_eq!(short("nope"), "");
    }
}
