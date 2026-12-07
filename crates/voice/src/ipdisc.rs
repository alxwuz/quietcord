//! UDP IP discovery: learn the external address and port the voice server sees, for Select Protocol.
//!
//! 74-byte packet, big-endian: type (0x1 request, 0x2 response, 2 B), length excluding type and length
//! (70, 2 B), SSRC (4 B), address (null-terminated string, 64 B), port (2 B).

pub const LEN: usize = 74;

pub fn request(ssrc: u32) -> [u8; LEN] {
    let mut p = [0u8; LEN];
    p[0..2].copy_from_slice(&1u16.to_be_bytes());
    p[2..4].copy_from_slice(&70u16.to_be_bytes());
    p[4..8].copy_from_slice(&ssrc.to_be_bytes());
    p
}

/// `(address, port)` from a response, or `None` if it is not one.
pub fn parse_response(p: &[u8]) -> Option<(String, u16)> {
    if p.len() < LEN || p[0..2] != 2u16.to_be_bytes() {
        return None;
    }
    let addr = &p[8..72];
    let end = addr.iter().position(|&b| b == 0).unwrap_or(addr.len());
    let addr = std::str::from_utf8(&addr[..end]).ok()?.to_owned();
    let port = u16::from_be_bytes([p[72], p[73]]);
    (!addr.is_empty()).then_some((addr, port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_and_response() {
        let r = request(0xA1B2_C3D4);
        assert_eq!(&r[..8], &[0, 1, 0, 70, 0xA1, 0xB2, 0xC3, 0xD4]);
        assert!(r[8..].iter().all(|&b| b == 0));

        let mut resp = r;
        resp[1] = 2;
        resp[8..8 + 11].copy_from_slice(b"203.0.113.5");
        resp[72..74].copy_from_slice(&50_000u16.to_be_bytes());
        assert_eq!(parse_response(&resp), Some(("203.0.113.5".into(), 50_000)));
        assert_eq!(parse_response(&r), None, "a request is not a response");
        assert_eq!(parse_response(&resp[..20]), None);
    }
}
