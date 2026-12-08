//! Random-colour cover art for exported EPUBs.
//!
//! Cached works do not carry AO3 cover art, so each exported book gets a small
//! generated PNG: a random palette arranged as a book-cover banner (spine,
//! diagonal band, emblem and title bars). The PNG is an indexed-colour image
//! whose IDAT is a stored zlib stream — a few dozen kilobytes, no image crate,
//! and every reader understands it.
//!
//! Colours are random per export (the seed comes from the clock plus the work
//! and chapter ids), so refreshing a work produces a new banner.

use super::checksum::{adler32, crc32};

/// Cover dimensions; 2:3 is the usual book-cover ratio.
const WIDTH: u32 = 120;
const HEIGHT: u32 = 180;

/// Number of palette entries: deep background, mid background, accent, light,
/// shade and a secondary accent.
const PALETTE_LEN: usize = 6;

/// A deterministic PRNG for palette generation. The seed is mixed before use so
/// nearby clock values still produce different covers.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        let seed = seed ^ 0x9E37_79B9_7F4A_7C15;
        Self(if seed == 0 {
            0xA5A5_5A5A_1234_5678
        } else {
            seed
        })
    }

    fn next(&mut self) -> u64 {
        // xorshift64*: tiny, well-distributed, and dependency-free.
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Uniform in `[0, 1)`.
    fn unit(&mut self) -> f64 {
        ((self.next() >> 11) as f64) / ((1u64 << 53) as f64)
    }
}

/// Renders one random cover as PNG bytes.
pub(super) fn random_cover(seed: u64) -> Vec<u8> {
    let mut rng = Rng::new(seed);
    let hue = rng.unit() * 360.0;
    let palette = palette(hue, &mut rng);
    let pixels = draw(&mut rng);

    let mut png = Vec::with_capacity(pixels.len() + 1024);
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&WIDTH.to_be_bytes());
    ihdr.extend_from_slice(&HEIGHT.to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(3); // colour type: indexed palette
    ihdr.push(0); // compression
    ihdr.push(0); // filter
    ihdr.push(0); // interlace
    push_chunk(&mut png, b"IHDR", &ihdr);

    let mut plte = Vec::with_capacity(PALETTE_LEN * 3);
    for colour in &palette {
        plte.extend_from_slice(colour);
    }
    push_chunk(&mut png, b"PLTE", &plte);
    push_chunk(&mut png, b"IDAT", &zlib_stored(&pixels));
    push_chunk(&mut png, b"IEND", &[]);
    png
}

/// Six colours around one random hue.
fn palette(hue: f64, rng: &mut Rng) -> [[u8; 3]; PALETTE_LEN] {
    let shift = rng.unit() * 60.0 - 30.0;
    [
        hsl(hue, 0.52, 0.20),
        hsl(hue + shift, 0.46, 0.34),
        hsl(hue + 140.0, 0.62, 0.36),
        hsl(hue + 30.0, 0.32, 0.84),
        hsl(hue, 0.48, 0.12),
        hsl(hue + 215.0, 0.54, 0.30),
    ]
}

/// Paints the banner into 8-bit palette indices (one PNG scanline per row).
fn draw(rng: &mut Rng) -> Vec<u8> {
    let width = WIDTH as f64;
    let height = HEIGHT as f64;
    let spine = (width * 0.07).max(3.0);
    let band_phase = rng.unit() * width * 1.4;
    let emblem_x = width * (0.46 + rng.unit() * 0.08);
    let emblem_y = height * (0.46 + rng.unit() * 0.06);
    let emblem_r = width * (0.14 + rng.unit() * 0.04);
    let title_y = height * (0.12 + rng.unit() * 0.04);
    let title_widths = [
        width * (0.50 + rng.unit() * 0.10),
        width * (0.34 + rng.unit() * 0.10),
        width * (0.22 + rng.unit() * 0.08),
    ];

    let mut pixels = Vec::with_capacity((HEIGHT * (WIDTH + 1)) as usize);
    for y in 0..HEIGHT {
        pixels.push(0); // filter: none
        for x in 0..WIDTH {
            let mut colour = if y < HEIGHT * 38 / 100 {
                1 // upper field
            } else if y < HEIGHT * 72 / 100 {
                0 // main field
            } else {
                4 // lower shade
            };

            // A diagonal accent band, like a printed cover ribbon.
            let diagonal = f64::from(x) + f64::from(y) * 0.62;
            if (diagonal - band_phase).rem_euclid(width * 1.4) < width * 0.13 {
                colour = 2;
            }
            // Bottom band.
            if y >= HEIGHT * 84 / 100 {
                colour = 5;
            }
            // Spine, drawn last so it stays straight.
            if f64::from(x) < spine {
                colour = 4;
            }
            // Title bars near the top.
            let dx = (f64::from(x) - width * 0.5).abs();
            let dy = f64::from(y) - title_y;
            let in_title = (0.0..height * 0.035).contains(&dy) && dx < title_widths[0] / 2.0
                || (height * 0.05..height * 0.085).contains(&dy) && dx < title_widths[1] / 2.0
                || (height * 0.10..height * 0.125).contains(&dy) && dx < title_widths[2] / 2.0;
            if in_title {
                colour = 3;
            }
            // A simple emblem: circle with a darker ring.
            let ex = f64::from(x) - emblem_x;
            let ey = f64::from(y) - emblem_y;
            let distance = (ex * ex + ey * ey).sqrt();
            if (emblem_r * 0.82..emblem_r).contains(&distance) {
                colour = 3;
            } else if distance < emblem_r * 0.82 {
                colour = 2;
            }
            pixels.push(colour as u8);
        }
    }
    pixels
}

/// HSL (hue degrees, saturation and lightness in `[0, 1]`) to sRGB bytes.
fn hsl(hue: f64, saturation: f64, lightness: f64) -> [u8; 3] {
    let hue = hue.rem_euclid(360.0) / 360.0;
    let saturation = saturation.clamp(0.0, 1.0);
    let lightness = lightness.clamp(0.0, 1.0);
    let chroma = (1.0 - (2.0 * lightness - 1.0).abs()) * saturation;
    let sector = hue * 6.0;
    let secondary = chroma * (1.0 - (sector.rem_euclid(2.0) - 1.0).abs());
    let (red, green, blue) = match sector as u32 {
        0 => (chroma, secondary, 0.0),
        1 => (secondary, chroma, 0.0),
        2 => (0.0, chroma, secondary),
        3 => (0.0, secondary, chroma),
        4 => (secondary, 0.0, chroma),
        _ => (chroma, 0.0, secondary),
    };
    let match_lightness = lightness - chroma / 2.0;
    [
        to_byte(red + match_lightness),
        to_byte(green + match_lightness),
        to_byte(blue + match_lightness),
    ]
}

fn to_byte(value: f64) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Appends one PNG chunk (length, type, data, CRC over type+data).
fn push_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc_input = Vec::with_capacity(kind.len() + data.len());
    crc_input.extend_from_slice(kind);
    crc_input.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
}

/// Wraps bytes in a zlib stream made of stored DEFLATE blocks.
fn zlib_stored(data: &[u8]) -> Vec<u8> {
    // CMF=0x78, FLG=0x01: deflate, 32K window, no dictionary, valid FCHECK.
    let mut out = vec![0x78, 0x01];
    let mut offset = 0usize;
    if data.is_empty() {
        out.extend_from_slice(&[0x01, 0x00, 0x00, 0xFF, 0xFF]);
    }
    while offset < data.len() {
        let chunk = (data.len() - offset).min(65_535);
        let final_block = offset + chunk == data.len();
        out.push(u8::from(final_block)); // BFINAL, BTYPE=00 (stored)
        out.extend_from_slice(&(chunk as u16).to_le_bytes());
        out.extend_from_slice(&(!(chunk as u16)).to_le_bytes());
        out.extend_from_slice(&data[offset..offset + chunk]);
        offset += chunk;
    }
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk<'a>(png: &'a [u8], kind: &[u8; 4]) -> &'a [u8] {
        let mut at = 8;
        while at + 12 <= png.len() {
            let len = u32::from_be_bytes([png[at], png[at + 1], png[at + 2], png[at + 3]]) as usize;
            if &png[at + 4..at + 8] == kind {
                return &png[at + 8..at + 8 + len];
            }
            at += 12 + len;
        }
        panic!("missing PNG chunk");
    }

    /// Decodes our stored-zlib IDAT back into the scanline bytes.
    fn inflate_stored(stream: &[u8]) -> Vec<u8> {
        assert_eq!(&stream[..2], &[0x78, 0x01], "zlib header");
        let mut at = 2;
        let mut out = Vec::new();
        loop {
            let header = stream[at];
            at += 1;
            let len = u16::from_le_bytes([stream[at], stream[at + 1]]) as usize;
            let nlen = u16::from_le_bytes([stream[at + 2], stream[at + 3]]);
            at += 4;
            assert_eq!(!(len as u16), nlen, "stored block complement");
            out.extend_from_slice(&stream[at..at + len]);
            at += len;
            if header & 1 == 1 {
                break;
            }
        }
        let expected =
            u32::from_be_bytes([stream[at], stream[at + 1], stream[at + 2], stream[at + 3]]);
        assert_eq!(expected, adler32(&out), "zlib adler trailer");
        out
    }

    #[test]
    fn cover_is_a_valid_indexed_png() {
        let png = random_cover(42);
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");

        let ihdr = chunk(&png, b"IHDR");
        assert_eq!(&ihdr[..8], &[0, 0, 0, WIDTH as u8, 0, 0, 0, HEIGHT as u8]);
        assert_eq!(&ihdr[8..], &[8, 3, 0, 0, 0]);

        assert_eq!(chunk(&png, b"PLTE").len(), PALETTE_LEN * 3);

        let raw = inflate_stored(chunk(&png, b"IDAT"));
        assert_eq!(raw.len(), (HEIGHT * (WIDTH + 1)) as usize);
        assert!(raw.iter().step_by(WIDTH as usize + 1).all(|f| *f == 0));
        assert!(
            raw.iter()
                .skip(1)
                .all(|index| (*index as usize) < PALETTE_LEN),
            "every pixel uses a palette entry"
        );
        assert!(chunk(&png, b"IEND").is_empty());
    }

    #[test]
    fn covers_are_deterministic_per_seed_and_random_across_seeds() {
        assert_eq!(random_cover(7), random_cover(7));
        assert_ne!(random_cover(7), random_cover(8));
    }

    #[test]
    fn hsl_primary_hues_match_srgb() {
        assert_eq!(hsl(0.0, 0.0, 1.0), [255, 255, 255]);
        assert_eq!(hsl(0.0, 0.0, 0.0), [0, 0, 0]);
        assert_eq!(hsl(0.0, 1.0, 0.5), [255, 0, 0]);
        assert_eq!(hsl(120.0, 1.0, 0.5), [0, 255, 0]);
        assert_eq!(hsl(240.0, 1.0, 0.5), [0, 0, 255]);
        // Negative and over-360 hues wrap like their canonical value.
        assert_eq!(hsl(-135.0, 0.6, 0.4), hsl(225.0, 0.6, 0.4));
    }
}
