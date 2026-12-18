//! Helpers between UTF-8 and UTF-16 (TSF offsets are UTF-16 units). Pure functions, testable on Linux.

pub fn widen(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// UTF-8 byte offset → UTF-16 unit offset. Out-of-range offsets, or offsets inside a character, are handled leniently (the C++ version likewise does not report an error).
pub fn utf16_offset(utf8: &str, byte_offset: u32) -> i32 {
    let bytes = utf8.as_bytes();
    let end = (byte_offset as usize).min(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).encode_utf16().count() as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets() {
        assert_eq!(utf16_offset("nihao", 3), 3);
        assert_eq!(utf16_offset("你好ma", 6), 2); // Two CJK characters, each 3 bytes and 1 UTF-16 unit
        assert_eq!(utf16_offset("你好ma", 999), 4); // Out of range: clamps to the end
        assert_eq!(utf16_offset("😀a", 4), 2); // Supplementary-plane characters are 2 UTF-16 units
        assert_eq!(utf16_offset("", 5), 0);
    }

    #[test]
    fn widen_surrogates() {
        assert_eq!(widen("😀").len(), 2);
        assert_eq!(widen("拼说"), vec![0x62fc, 0x8bf4]);
    }
}
