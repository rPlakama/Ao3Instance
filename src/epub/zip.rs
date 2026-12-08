//! Minimal ZIP writer for EPUB containers.
//!
//! EPUB requires `mimetype` to be the first entry, stored without compression
//! and without extra fields. Every entry here is stored; the payloads are small
//! text documents plus one palette PNG, so compression would buy little and
//! would add a DEFLATE implementation or a dependency.
//!
//! The writer emits a conventional local-header/central-directory/EOCD archive
//! that `unzip`, Calibre and EPUB readers all accept.

use super::checksum::crc32;

/// A valid MS-DOS date (1 January 1980) rather than the invalid all-zero date.
/// EPUB readers do not need the timestamp; they should not see a bogus one.
const DOS_DATE_1980_01_01: u16 = 0x0021;

/// One uncompressed archive entry, in write order.
pub(super) struct Entry<'a> {
    pub name: &'a str,
    pub data: &'a [u8],
}

/// Builds a complete ZIP archive from `entries`.
pub(super) fn store_archive(entries: &[Entry<'_>]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();

    for entry in entries {
        let offset = out.len() as u32;
        let name = entry.name.as_bytes();
        let crc = crc32(entry.data);

        // Local file header.
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&0u16.to_le_bytes()); // method: stored
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&DOS_DATE_1980_01_01.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(entry.data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(entry.data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra length
        out.extend_from_slice(name);
        out.extend_from_slice(entry.data);

        // Central directory header (same fields plus metadata).
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central.extend_from_slice(&0u16.to_le_bytes()); // flags
        central.extend_from_slice(&0u16.to_le_bytes()); // method: stored
        central.extend_from_slice(&0u16.to_le_bytes()); // mod time
        central.extend_from_slice(&DOS_DATE_1980_01_01.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&(entry.data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(entry.data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra length
        central.extend_from_slice(&0u16.to_le_bytes()); // comment length
        central.extend_from_slice(&0u16.to_le_bytes()); // disk number
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attributes
        central.extend_from_slice(&0u32.to_le_bytes()); // external attributes
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name);
    }

    let central_offset = out.len() as u32;
    let central_size = central.len() as u32;
    out.extend_from_slice(&central);

    // End of central directory.
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // this disk
    out.extend_from_slice(&0u16.to_le_bytes()); // central directory disk
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&central_size.to_le_bytes());
    out.extend_from_slice(&central_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // archive comment length
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Independent little-endian reader for the archive we just wrote.
    fn u16_at(bytes: &[u8], at: usize) -> u16 {
        u16::from_le_bytes([bytes[at], bytes[at + 1]])
    }

    fn u32_at(bytes: &[u8], at: usize) -> u32 {
        u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
    }

    #[test]
    fn archive_lists_entries_in_order_with_valid_headers() {
        let archive = store_archive(&[
            Entry {
                name: "mimetype",
                data: b"application/epub+zip",
            },
            Entry {
                name: "META-INF/container.xml",
                data: b"<container/>",
            },
        ]);

        assert_eq!(u32_at(&archive, 0), 0x0403_4b50);
        let name_len = u16_at(&archive, 26) as usize;
        assert_eq!(&archive[30..30 + name_len], b"mimetype");
        assert_eq!(u16_at(&archive, 8), 0, "mimetype is stored");

        // Central directory follows both local entries; entry count is 2.
        let eocd = archive.len() - 22;
        assert_eq!(u32_at(&archive, eocd), 0x0605_4b50);
        assert_eq!(u16_at(&archive, eocd + 10), 2);
        let central_offset = u32_at(&archive, eocd + 16) as usize;
        assert_eq!(u32_at(&archive, central_offset), 0x0201_4b50);
    }

    #[test]
    fn entry_payloads_are_byte_exact() {
        let archive = store_archive(&[Entry {
            name: "a.txt",
            data: b"hello",
        }]);
        let name_len = u16_at(&archive, 26) as usize;
        let start = 30 + name_len;
        assert_eq!(&archive[start..start + 5], b"hello");
        // The stored CRC is the real CRC of the payload.
        assert_eq!(u32_at(&archive, 14), crc32(b"hello"));
    }
}
