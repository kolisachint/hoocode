//! The pixel size of a PNG, GIF, JPEG or WebP, read from its header only.
//!
//! The `image` crate is a volatile dependency owned by `hoocode-code-media`, so this crate
//! reads the few header fields it needs. Nothing is decoded.

/// Width and height of the image in `bytes`, or `None` when the header does not say.
pub fn dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        png(bytes)
    } else if bytes.starts_with(b"GIF8") {
        gif(bytes)
    } else if bytes.starts_with(&[0xFF, 0xD8]) {
        jpeg(bytes)
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        webp(bytes)
    } else {
        None
    }
}

fn u32_be(bytes: &[u8], at: usize) -> Option<u32> {
    let raw = bytes.get(at..at + 4)?;
    Some(u32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]))
}

fn u16_le(bytes: &[u8], at: usize) -> Option<u32> {
    let raw = bytes.get(at..at + 2)?;
    Some(u32::from(u16::from_le_bytes([raw[0], raw[1]])))
}

fn u24_le(bytes: &[u8], at: usize) -> Option<u32> {
    let raw = bytes.get(at..at + 3)?;
    Some(u32::from(raw[0]) | u32::from(raw[1]) << 8 | u32::from(raw[2]) << 16)
}

/// The IHDR chunk comes first: width and height are the 4-byte fields at 16 and 20.
fn png(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.get(12..16) != Some(b"IHDR") {
        return None;
    }
    Some((u32_be(bytes, 16)?, u32_be(bytes, 20)?))
}

/// The logical screen descriptor: width and height, 2 bytes each, little-endian.
fn gif(bytes: &[u8]) -> Option<(u32, u32)> {
    Some((u16_le(bytes, 6)?, u16_le(bytes, 8)?))
}

/// Walks the marker segments to the first start-of-frame marker (SOF0..SOF15, minus the
/// DHT, JPG and DAC codes that share the range).
fn jpeg(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut at = 2;
    loop {
        // Fill bytes may pad a marker: skip the 0xFF run to the code byte.
        while bytes.get(at) == Some(&0xFF) {
            at += 1;
        }
        let code = *bytes.get(at)?;
        at += 1;
        // Markers with no length field: restart markers, SOI, EOI, TEM.
        if code == 0x01 || code == 0xD8 || code == 0xD9 || (0xD0..=0xD7).contains(&code) {
            continue;
        }
        let length = usize::from(u16::from_be_bytes([*bytes.get(at)?, *bytes.get(at + 1)?]));
        let is_frame = (0xC0..=0xCF).contains(&code) && !matches!(code, 0xC4 | 0xC8 | 0xCC);
        if is_frame {
            // Segment: length (2), precision (1), height (2), width (2).
            let height = u32::from(u16::from_be_bytes([
                *bytes.get(at + 3)?,
                *bytes.get(at + 4)?,
            ]));
            let width = u32::from(u16::from_be_bytes([
                *bytes.get(at + 5)?,
                *bytes.get(at + 6)?,
            ]));
            return Some((width, height));
        }
        if length < 2 {
            return None;
        }
        at += length;
    }
}

/// The three WebP containers: lossy `VP8 `, lossless `VP8L`, and extended `VP8X`.
fn webp(bytes: &[u8]) -> Option<(u32, u32)> {
    match bytes.get(12..16)? {
        b"VP8 " => {
            // Frame tag (3 bytes), start code 9d 01 2a, then 14-bit width and height.
            if bytes.get(23..26)? != [0x9D, 0x01, 0x2A] {
                return None;
            }
            Some((u16_le(bytes, 26)? & 0x3FFF, u16_le(bytes, 28)? & 0x3FFF))
        }
        b"VP8L" => {
            // Signature byte 0x2F, then width-1 and height-1 as 14-bit fields.
            if bytes.get(20) != Some(&0x2F) {
                return None;
            }
            let bits = u24_le(bytes, 21)? | u32::from(*bytes.get(24)?) << 24;
            Some(((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1))
        }
        b"VP8X" => {
            // Flags and reserved bytes (8), then canvas width-1 and height-1 (3 bytes each).
            Some((u24_le(bytes, 24)? + 1, u24_le(bytes, 27)? + 1))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_size_comes_from_ihdr() {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.extend_from_slice(&[0, 0, 0, 13]);
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&1024u32.to_be_bytes());
        bytes.extend_from_slice(&1536u32.to_be_bytes());
        assert_eq!(dimensions(&bytes), Some((1024, 1536)));
    }

    #[test]
    fn gif_size_is_little_endian() {
        let mut bytes = b"GIF89a".to_vec();
        bytes.extend_from_slice(&300u16.to_le_bytes());
        bytes.extend_from_slice(&200u16.to_le_bytes());
        assert_eq!(dimensions(&bytes), Some((300, 200)));
    }

    #[test]
    fn jpeg_size_is_read_from_the_frame_marker_after_other_segments() {
        let mut bytes = vec![0xFF, 0xD8];
        // APP0 with a 4-byte payload, then SOF0: precision 8, height 10, width 20.
        bytes.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x06, 1, 2, 3, 4]);
        bytes.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 0x08, 0x00, 0x0A, 0x00, 0x14, 0x03]);
        assert_eq!(dimensions(&bytes), Some((20, 10)));
    }

    #[test]
    fn webp_sizes_for_lossy_lossless_and_extended() {
        let riff = |chunk: &[u8], payload: &[u8]| {
            let mut bytes = b"RIFF\0\0\0\0WEBP".to_vec();
            bytes.extend_from_slice(chunk);
            bytes.extend_from_slice(&[0; 4]);
            bytes.extend_from_slice(payload);
            bytes
        };
        // Lossy: 3-byte tag, start code, then 14-bit width and height (here 640 x 480).
        let lossy = riff(
            b"VP8 ",
            &[0, 0, 0, 0x9D, 0x01, 0x2A, 0x80, 0x02, 0xE0, 0x01],
        );
        assert_eq!(dimensions(&lossy), Some((640, 480)));
        // Lossless: signature, then width-1 = 99 and height-1 = 49 in 14-bit fields.
        let bits: u32 = 99 | (49 << 14);
        let mut payload = vec![0x2F];
        payload.extend_from_slice(&bits.to_le_bytes());
        let lossless = riff(b"VP8L", &payload);
        assert_eq!(dimensions(&lossless), Some((100, 50)));
        // Extended: canvas width-1 and height-1 as 24-bit fields at 24 and 27.
        let mut extended = riff(b"VP8X", &[0; 10]);
        extended[24..27].copy_from_slice(&[0x9F, 0x00, 0x00]);
        extended[27..30].copy_from_slice(&[0x3F, 0x00, 0x00]);
        assert_eq!(dimensions(&extended), Some((160, 64)));
    }

    #[test]
    fn unknown_or_truncated_data_has_no_size() {
        assert_eq!(dimensions(b"hello"), None);
        assert_eq!(dimensions(b"\x89PNG\r\n\x1a\n"), None);
        assert_eq!(dimensions(&[0xFF, 0xD8, 0xFF]), None);
    }
}
