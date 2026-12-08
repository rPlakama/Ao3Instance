//! Checksums the EPUB writer needs: ZIP CRC-32 and zlib Adler-32.
//!
//! Both are implemented here rather than pulled from a crate: the writer only
//! emits stored (uncompressed) ZIP entries and a stored zlib stream, so these
//! two few-dozen-line algorithms are the whole requirement.

/// CRC-32 (IEEE 802.3, the polynomial ZIP uses).
pub(super) fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// Adler-32 over the uncompressed bytes, as zlib's trailer requires.
pub(super) fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65_521;
    let mut a = 1u32;
    let mut b = 0u32;
    for byte in data {
        a = (a + u32::from(*byte)) % MOD;
        b = (b + a) % MOD;
    }
    (b << 16) | a
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_crc32_values() {
        assert_eq!(crc32(b""), 0);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        // The EPUB container's required first entry.
        assert_eq!(crc32(b"application/epub+zip"), 0x2CAB_616F);
    }

    #[test]
    fn known_adler32_values() {
        assert_eq!(adler32(b""), 1);
        assert_eq!(adler32(b"123456789"), 0x091E_01DE);
    }
}
