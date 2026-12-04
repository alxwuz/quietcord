//! Open a link from a message in the default browser. Only plain http(s) URLs are ever passed on.

pub fn is_safe(url: &str) -> bool {
    (url.starts_with("https://") || url.starts_with("http://"))
        && url.len() <= 2048
        && !url.chars().any(|c| c.is_control() || c == ' ' || c == '"')
}

#[cfg(windows)]
pub fn url(url: &str) {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    if !is_safe(url) {
        return;
    }
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let (verb, target) = (wide("open"), wide(url));
    // SAFETY: both strings are NUL-terminated and outlive the call; the other pointers are optional.
    unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        );
    }
}

#[cfg(not(windows))]
pub fn url(url: &str) {
    if is_safe(url) {
        println!("open: {url}");
    }
}

#[cfg(test)]
mod tests {
    use super::is_safe;

    #[test]
    fn only_plain_http_links() {
        assert!(is_safe("https://example.com/a?b=c#d"));
        assert!(is_safe("http://example.com"));
        for bad in [
            "file:///c:/windows/system32/calc.exe",
            "javascript:alert(1)",
            "ms-msdt:/id",
            "https://a b",
            "https://a\"b",
            "https://a\nb",
            "calc.exe",
            "",
        ] {
            assert!(!is_safe(bad), "{bad}");
        }
    }
}
