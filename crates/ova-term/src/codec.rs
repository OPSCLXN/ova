//! Small, dependency-free byte codecs used by the graphics encoders.
//!
//! Standard Base64 (the payload encoding for the kitty and iTerm2 protocols)
//! and the CRC-32 / Adler-32 checksums the PNG container needs. These are
//! *encodings and checksums*, not media or cryptographic codecs, so writing
//! them by hand is consistent with the project policy ("never home-grow crypto
//! or media codecs"): there is no compression and no secret here. Being fully
//! deterministic, they also keep the graphics golden tests byte-stable across
//! toolchain and dependency versions. See docs/DECISIONS.md (ADR-0013).

/// The standard Base64 alphabet (RFC 4648, with `+` and `/`).
const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Base64-encode `data` with padding, appending to `out`.
pub fn base64_encode_into(data: &[u8], out: &mut String) {
    out.reserve(data.len().div_ceil(3) * 4);
    let (chunks, remainder) = data.as_chunks::<3>();
    for c in chunks {
        let n = (u32::from(c[0]) << 16) | (u32::from(c[1]) << 8) | u32::from(c[2]);
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(B64[(n >> 6) as usize & 63] as char);
        out.push(B64[n as usize & 63] as char);
    }
    match remainder {
        [a] => {
            let n = u32::from(*a) << 16;
            out.push(B64[(n >> 18) as usize & 63] as char);
            out.push(B64[(n >> 12) as usize & 63] as char);
            out.push('=');
            out.push('=');
        }
        [a, b] => {
            let n = (u32::from(*a) << 16) | (u32::from(*b) << 8);
            out.push(B64[(n >> 18) as usize & 63] as char);
            out.push(B64[(n >> 12) as usize & 63] as char);
            out.push(B64[(n >> 6) as usize & 63] as char);
            out.push('=');
        }
        _ => {}
    }
}

/// Base64-encode `data` with padding.
#[must_use]
pub fn base64_encode(data: &[u8]) -> String {
    let mut out = String::new();
    base64_encode_into(data, &mut out);
    out
}

/// CRC-32 lookup table (IEEE 802.3, reflected polynomial `0xEDB88320`), built
/// at compile time so there is no runtime initialization and no `unsafe`.
const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut n = 0usize;
    while n < 256 {
        let mut c = n as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        table[n] = c;
        n += 1;
    }
    table
};

/// CRC-32 (IEEE 802.3) of `data`, as PNG chunks require.
#[must_use]
pub fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c = CRC32_TABLE[((c ^ u32::from(b)) & 0xFF) as usize] ^ (c >> 8);
    }
    c ^ 0xFFFF_FFFF
}

/// Adler-32 checksum of `data`, as the zlib stream in a PNG requires.
#[must_use]
pub fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65521;
    // Largest run before `b` can overflow a u32; reduce modulo at each block.
    const NMAX: usize = 5552;
    let (mut a, mut b) = (1u32, 0u32);
    for block in data.chunks(NMAX) {
        for &byte in block {
            a += u32::from(byte);
            b += a;
        }
        a %= MOD;
        b %= MOD;
    }
    (b << 16) | a
}

/// Append the decimal digits of `n` to `out` without allocating.
pub(crate) fn push_u32(out: &mut Vec<u8>, mut n: u32) {
    let mut buf = [0u8; 10];
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    out.extend_from_slice(&buf[i..]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_rfc4648_vectors() {
        // The canonical RFC 4648 §10 test vectors.
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
        assert_eq!(base64_encode(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn base64_all_bytes_roundtrip_length() {
        let data: Vec<u8> = (0..=255).collect();
        let enc = base64_encode(&data);
        // 256 bytes → ceil(256/3)*4 = 344 chars, no padding (256 % 3 == 1 → 2 pad)
        assert_eq!(enc.len(), 344);
        assert!(enc.ends_with("=="));
    }

    #[test]
    fn crc32_known_vectors() {
        // Standard CRC-32 of the ASCII string "123456789".
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn adler32_known_vectors() {
        // Adler-32 of "Wikipedia" per the zlib/Adler reference.
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
        assert_eq!(adler32(b""), 1);
    }

    #[test]
    fn push_u32_formats_decimals() {
        let mut v = Vec::new();
        push_u32(&mut v, 0);
        push_u32(&mut v, 4096);
        assert_eq!(v, b"04096");
    }
}
