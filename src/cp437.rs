//! Code page 437. 0x00-0x7F are plain ASCII (like iconv), 0x80-0xFF the standard glyphs.

use std::sync::OnceLock;

const HIGH: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒáíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}";

fn high() -> &'static [char; 128] {
    static TABLE: OnceLock<[char; 128]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = ['?'; 128];
        for (slot, c) in t.iter_mut().zip(HIGH.chars()) {
            *slot = c;
        }
        t
    })
}

/// The character of a byte.
#[allow(dead_code)]
pub fn decode_byte(b: u8) -> char {
    if b < 0x80 { b as char } else { high()[usize::from(b - 0x80)] }
}

/// Decodes CP437 bytes.
#[allow(dead_code)]
pub fn decode(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| decode_byte(b)).collect()
}

/// The CP437 byte of a character.
fn byte_of(c: char) -> Option<u8> {
    if (c as u32) < 0x80 {
        return Some(c as u8);
    }
    high().iter().position(|&h| h == c).map(|i| 0x80 + i as u8)
}

/// Encodes text; returns the bytes and the number of unmappable characters (written as `?`).
#[allow(dead_code)]
pub fn encode(s: &str) -> (Vec<u8>, usize) {
    let mut bad = 0;
    let bytes = s
        .chars()
        .map(|c| {
            byte_of(c).unwrap_or_else(|| {
                bad += 1;
                b'?'
            })
        })
        .collect();
    (bytes, bad)
}

/// Whether the character exists in CP437.
#[allow(dead_code)]
pub fn is_cp437(c: char) -> bool {
    byte_of(c).is_some()
}

/// Valid UTF-8 (BOM stripped) is used as it is, anything else is CP437.
#[allow(dead_code)]
pub fn decode_nfo(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => decode(bytes),
    }
}
