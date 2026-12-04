//! The user token is a full account credential. On Windows it is stored
//! encrypted with DPAPI (bound to the Windows user account) in
//! `%APPDATA%\quietcord\token.bin`. Elsewhere (development only) nothing is
//! written to disk; set `QUIETCORD_TOKEN` instead.

pub fn load() -> Option<String> {
    if let Ok(t) = std::env::var("QUIETCORD_TOKEN") {
        return Some(t);
    }
    imp::load()
}

pub fn save(token: &str) -> Result<(), String> {
    imp::save(token)
}

pub fn clear() {
    imp::clear()
}

#[cfg(windows)]
mod imp {
    use std::path::PathBuf;
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };

    fn path() -> Option<PathBuf> {
        Some(
            PathBuf::from(std::env::var_os("APPDATA")?)
                .join("quietcord")
                .join("token.bin"),
        )
    }

    fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: data.as_ptr() as *mut u8,
        }
    }

    /// Copies DPAPI's LocalAlloc'd output and frees it.
    unsafe fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
        let v = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec();
        unsafe { LocalFree(out.pbData.cast()) };
        v
    }

    pub fn load() -> Option<String> {
        let enc = std::fs::read(path()?).ok()?;
        let mut out = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: null_mut(),
        };
        let ok = unsafe {
            CryptUnprotectData(
                &blob(&enc),
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        if ok == 0 {
            return None;
        }
        String::from_utf8(unsafe { take(out) }).ok()
    }

    pub fn save(token: &str) -> Result<(), String> {
        let p = path().ok_or("APPDATA is not set")?;
        let mut out = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: null_mut(),
        };
        let ok = unsafe {
            CryptProtectData(
                &blob(token.as_bytes()),
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        if ok == 0 {
            return Err(format!(
                "CryptProtectData failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        let enc = unsafe { take(out) };
        std::fs::create_dir_all(p.parent().unwrap()).map_err(|e| e.to_string())?;
        std::fs::write(&p, enc).map_err(|e| e.to_string())
    }

    pub fn clear() {
        if let Some(p) = path() {
            let _ = std::fs::remove_file(p);
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn load() -> Option<String> {
        None
    }
    pub fn save(_: &str) -> Result<(), String> {
        Err("token storage needs Windows (DPAPI); set QUIETCORD_TOKEN instead".into())
    }
    pub fn clear() {}
}
