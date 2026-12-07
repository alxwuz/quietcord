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

/// Local "15:37", whatever the day (compact rows, hover times).
pub fn time(iso: &str) -> String {
    parse(iso)
        .map(local)
        .map(|t| format!("{:02}:{:02}", t.3, t.4))
        .unwrap_or_default()
}

const MONTHS: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September", "October",
    "November", "December",
];

/// Day-separator label: "Today", "Yesterday", else "7 December 2026".
pub fn day_label(iso: &str) -> String {
    let Some(t) = parse(iso).map(local) else {
        return String::new();
    };
    let now = local_now();
    let (dt, dn) = (days(t.0, t.1, t.2), days(now.0, now.1, now.2));
    match dn - dt {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        _ => format!("{} {} {}", t.2, MONTHS[usize::from(t.1.clamp(1, 12)) - 1], t.0),
    }
}

/// Local calendar day number (for "same day?").
pub fn day(iso: &str) -> Option<i64> {
    parse(iso).map(local).map(|t| days(t.0, t.1, t.2))
}

/// Minutes since an epoch, local time (for "within N minutes?").
pub fn minutes(iso: &str) -> Option<i64> {
    parse(iso)
        .map(local)
        .map(|t| days(t.0, t.1, t.2) * 1440 + i64::from(t.3) * 60 + i64::from(t.4))
}

/// Days since 1970-01-01 for a civil date (Howard Hinnant's days-from-civil).
fn days(y: u16, m: u16, d: u16) -> i64 {
    let (y, m, d) = (i64::from(y) - i64::from(m <= 2), i64::from(m), i64::from(d));
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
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
    fn days_and_minutes() {
        assert_eq!(days(1970, 1, 1), 0);
        assert_eq!(days(2000, 3, 1) - days(2000, 2, 28), 2, "leap day");
        assert_eq!(days(2027, 1, 1) - days(2026, 12, 31), 1, "across a year");
        let a = minutes("2026-12-04T23:58:00+00:00").unwrap();
        let b = minutes("2026-12-05T00:03:00+00:00").unwrap();
        assert_eq!(b - a, 5, "across midnight");
        assert!(day_label("2001-02-03T04:05:06+00:00").ends_with("2001"));
        assert_eq!(time("nope"), "");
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
