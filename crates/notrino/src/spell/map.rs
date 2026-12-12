//! UTF-16 <-> UTF-8 offset maps. NSString ranges count UTF-16 code units; Slint offsets are UTF-8 bytes.
use std::ops::Range;

/// Maps a UTF-16 code unit range to the byte range of the same text. `None` when the range is
/// reversed, past the end, or splits a surrogate pair.
pub fn utf16_to_utf8(text: &str, r: Range<usize>) -> Option<Range<usize>> {
    if r.start > r.end {
        return None;
    }
    let (mut start, mut end, mut units) = (None, None, 0usize);
    for (byte, c) in text.char_indices() {
        if units == r.start {
            start = Some(byte);
        }
        if units == r.end {
            end = Some(byte);
        }
        units += c.len_utf16();
    }
    if units == r.start {
        start = Some(text.len());
    }
    if units == r.end {
        end = Some(text.len());
    }
    Some(start?..end?)
}

/// Maps a byte range (on char boundaries) to the UTF-16 code unit range of the same text.
pub fn utf8_to_utf16(text: &str, r: Range<usize>) -> Option<Range<usize>> {
    let head = text.get(..r.start)?;
    let body = text.get(r)?;
    let a = head.encode_utf16().count();
    Some(a..a + body.encode_utf16().count())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_ranges_survive_emoji_cjk_crlf() {
        let t = "a😀 Ths 日本 wrogn\r\nok";
        // UTF-16 units: a(1) 😀(2) space(1) => "Ths" at 4..7; space; 日本 (2) space; "wrogn".
        let ths = utf16_to_utf8(t, 4..7).unwrap();
        assert_eq!(&t[ths], "Ths");
        let wrogn = utf16_to_utf8(t, 11..16).unwrap();
        assert_eq!(&t[wrogn], "wrogn");
        // The end of the text is a valid end.
        let total = t.encode_utf16().count();
        assert_eq!(utf16_to_utf8(t, total - 2..total).map(|r| &t[r]), Some("ok"));
        // Out of range, reversed, or inside a surrogate pair: None, never a panic.
        assert_eq!(utf16_to_utf8(t, 0..total + 1), None);
        assert_eq!(utf16_to_utf8(t, total + 5..total + 6), None);
        #[allow(clippy::reversed_empty_ranges, reason = "a reversed range is the input under test")]
        let reversed = 7..4;
        assert_eq!(utf16_to_utf8(t, reversed), None);
        assert_eq!(utf16_to_utf8(t, 2..3), None);
    }

    #[test]
    fn utf8_ranges_map_back() {
        let t = "a😀 Ths";
        assert_eq!(utf8_to_utf16(t, 6..9), Some(4..7));
        assert_eq!(utf8_to_utf16(t, 2..3), None, "inside the emoji");
        assert_eq!(utf8_to_utf16(t, 6..99), None);
    }
}
