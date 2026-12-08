//! UTF-8 与 UTF-16 之间的小工具(TSF 的偏移是 UTF-16 单元)。纯函数,能在 Linux 上测。

pub fn widen(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// UTF-8 字节偏移 → UTF-16 单元偏移。偏移超出或落在字符中间时按 lossy 处理(与 C++ 版同样不报错)。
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
        assert_eq!(utf16_offset("你好ma", 6), 2); // 两个汉字,每个 3 字节、1 个 UTF-16 单元
        assert_eq!(utf16_offset("你好ma", 999), 4); // 越界收到末尾
        assert_eq!(utf16_offset("😀a", 4), 2); // 补充平面字符是 2 个 UTF-16 单元
        assert_eq!(utf16_offset("", 5), 0);
    }

    #[test]
    fn widen_surrogates() {
        assert_eq!(widen("😀").len(), 2);
        assert_eq!(widen("拼说"), vec![0x62fc, 0x8bf4]);
    }
}
