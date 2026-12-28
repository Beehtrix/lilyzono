//! A frame as a picture file, for the parts of Studio that take files. It is not compressed:
//! WebP took about a tenth of a second to write and was read four times over.

/// Bytes before the pixels.
pub const HEADER: usize = 14 + 108;

/// The start of a BMP file (BITMAPV4HEADER, with alpha) that continues with the RGBA bytes as
/// they are, from the top row down. None when the picture does not fit in such a file.
pub fn header(width: u32, height: u32) -> Option<[u8; HEADER]> {
    let pixels = width.checked_mul(height)?.checked_mul(4)?;
    let size = pixels.checked_add(HEADER as u32)?;
    let rows = 0i32.checked_sub_unsigned(height)?;
    i32::try_from(width).ok()?;
    if pixels == 0 {
        return None;
    }
    let mut out = [0; HEADER];
    let mut put = |at: usize, bytes: &[u8]| out[at..at + bytes.len()].copy_from_slice(bytes);
    put(0, b"BM");
    put(2, &size.to_le_bytes());
    put(10, &(HEADER as u32).to_le_bytes());
    put(14, &108u32.to_le_bytes());
    put(18, &width.to_le_bytes());
    put(22, &rows.to_le_bytes());
    put(26, &1u16.to_le_bytes()); // planes
    put(28, &32u16.to_le_bytes()); // bits per pixel
    put(30, &3u32.to_le_bytes()); // BI_BITFIELDS: the masks below
    put(34, &pixels.to_le_bytes());
    for (i, mask) in [0xffu32, 0xff00, 0xff_0000, 0xff00_0000].iter().enumerate() {
        put(54 + i * 4, &mask.to_le_bytes());
    }
    put(70, b"BGRs"); // LCS_sRGB, little-endian
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixels_follow_the_header_top_row_first() {
        let header = header(3, 2).unwrap();
        let number = |at: usize| i32::from_le_bytes(header[at..at + 4].try_into().unwrap());
        assert_eq!(&header[..2], b"BM");
        assert_eq!(number(2), 122 + 24);
        assert_eq!((number(10), number(18), number(22)), (122, 3, -2));
        assert_eq!((number(54), number(58)), (0xff, 0xff00));
        assert_eq!(super::header(0, 5), None);
        assert_eq!(super::header(1 << 16, 1 << 16), None);
    }
}
