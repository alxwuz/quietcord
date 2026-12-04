//! Client identification sent on IDENTIFY and as `X-Super-Properties` on REST.
//!
//! These mirror the official Windows desktop client. They go stale as Discord
//! ships builds; a mismatched build number is an easy anti-abuse signal, so
//! `CLIENT_BUILD_NUMBER` must be refreshed periodically (see ARCHITECTURE.md).

use base64::Engine;
use serde_json::json;

// shortcut: hardcoded build identifiers, unverified for the current release; refresh from the official client before every release.
pub const CLIENT_VERSION: &str = "1.0.9200";
pub const CLIENT_BUILD_NUMBER: u64 = 400000;
pub const NATIVE_BUILD_NUMBER: u64 = 65000;
pub const ELECTRON_VERSION: &str = "35.3.0";
pub const CHROME_VERSION: &str = "134.0.6998.205";
pub const OS_VERSION: &str = "10.0.22631";

pub fn user_agent() -> String {
    format!(
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) \
         discord/{CLIENT_VERSION} Chrome/{CHROME_VERSION} Electron/{ELECTRON_VERSION} Safari/537.36"
    )
}

pub fn properties() -> serde_json::Value {
    json!({
        "os": "Windows",
        "browser": "Discord Client",
        "release_channel": "stable",
        "client_version": CLIENT_VERSION,
        "os_version": OS_VERSION,
        "os_arch": "x64",
        "app_arch": "x64",
        "system_locale": "en-US",
        "browser_user_agent": user_agent(),
        "browser_version": ELECTRON_VERSION,
        "client_build_number": CLIENT_BUILD_NUMBER,
        "native_build_number": NATIVE_BUILD_NUMBER,
        "client_event_source": null,
    })
}

/// Base64 of `properties()`, for the `X-Super-Properties` header.
pub fn super_properties() -> String {
    base64::engine::general_purpose::STANDARD.encode(properties().to_string())
}

/// IDENTIFY `capabilities` bitfield. Bit meanings come from community protocol
/// docs, not an official spec:
/// 1<<0 LAZY_USER_NOTES, 1<<4 DEDUPE_USER_OBJECTS (users listed once in READY
/// instead of repeated per guild: the largest READY size saving).
pub const CAPABILITIES: u64 = (1 << 0) | (1 << 4);
