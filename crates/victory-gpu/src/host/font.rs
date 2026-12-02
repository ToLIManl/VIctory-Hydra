//! The dot letters the settings menu (`menu.rs`), startup notice and top-left
//! FPS line are written with, and the full-colour pixel canvas they are painted on.

use windows::Win32::Graphics::Dxgi::Common::*;

/// What a character without a picture is drawn as: an empty box.
const BOX: [u8; 7] = [0b11111, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11111];

/// Seven rows of five dots, the leftmost the highest bit.
#[rustfmt::skip]
pub(super) const fn glyph(c: u8) -> [u8; 7] {
    match c {
        b'0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        b'1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        b'2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        b'3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        b'4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        b'5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        b'6' => [0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110],
        b'7' => [0b11111, 0b00001, 0b00010, 0b00010, 0b00100, 0b00100, 0b00100],
        b'8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        b'9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100],
        b'A' => [0b00100, 0b01010, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001],
        b'B' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
        b'C' => [0b01111, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b01111],
        b'D' => [0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110],
        b'E' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        b'F' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
        b'G' => [0b01111, 0b10000, 0b10000, 0b10011, 0b10001, 0b10001, 0b01111],
        b'H' => [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        b'I' => [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        b'J' => [0b00111, 0b00010, 0b00010, 0b00010, 0b00010, 0b10010, 0b01100],
        b'K' => [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001],
        b'L' => [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
        b'M' => [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
        b'N' => [0b10001, 0b11001, 0b11001, 0b10101, 0b10011, 0b10011, 0b10001],
        b'O' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        b'P' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
        b'Q' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101],
        b'R' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
        b'S' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
        b'T' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        b'U' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        b'V' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100],
        b'W' => [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001],
        b'X' => [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001],
        b'Y' => [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100],
        b'Z' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111],
        b'.' => [0, 0, 0, 0, 0, 0b01100, 0b01100],
        b'/' => [0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000],
        b'-' => [0, 0, 0, 0b11111, 0, 0, 0],
        b'>' => [0b01000, 0b00100, 0b00010, 0b00001, 0b00010, 0b00100, 0b01000],
        b'<' => [0b00010, 0b00100, 0b01000, 0b10000, 0b01000, 0b00100, 0b00010],
        // A crisp five-pointed star.
        b'*' => [0b00100, 0b00100, 0b11111, 0b01110, 0b01110, 0b01010, 0b10001],
        b':' => [0, 0b01100, 0b01100, 0, 0b01100, 0b01100, 0],
        b'_' => [0, 0, 0, 0, 0, 0, 0b11111],
        b'=' => [0, 0, 0b11111, 0, 0b11111, 0, 0],
        b'(' => [0b00010, 0b00100, 0b01000, 0b01000, 0b01000, 0b00100, 0b00010],
        b')' => [0b01000, 0b00100, 0b00010, 0b00010, 0b00010, 0b00100, 0b01000],
        b'+' => [0, 0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0],
        b',' => [0, 0, 0, 0, 0b01100, 0b00100, 0b01000],
        b'!' => [0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0, 0b00100],
        b'?' => [0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0, 0b00100],
        b'[' => [0b01110, 0b01000, 0b01000, 0b01000, 0b01000, 0b01000, 0b01110],
        b']' => [0b01110, 0b00010, 0b00010, 0b00010, 0b00010, 0b00010, 0b01110],
        b'%' => [0b11001, 0b11010, 0b00010, 0b00100, 0b01000, 0b01011, 0b10011],
        b'~' => [0, 0, 0b01000, 0b10101, 0b00010, 0, 0],
        b'|' => [0b00100; 7],
        b'#' => [0b01010, 0b01010, 0b11111, 0b01010, 0b11111, 0b01010, 0b01010],
        b'^' => [0b00100, 0b01010, 0b10001, 0, 0, 0, 0],
        b';' => [0, 0b01100, 0b01100, 0, 0b01100, 0b00100, 0b01000],
        b'\'' => [0b00100, 0b00100, 0b01000, 0, 0, 0, 0],
        b'"' => [0b01010, 0b01010, 0b01010, 0, 0, 0, 0],
        b'&' => [0b01100, 0b10010, 0b10100, 0b01000, 0b10101, 0b10010, 0b01101],
        b' ' => [0; 7],
        _ => BOX,
    }
}

/// Whether `c` (any case) has a real picture rather than the fallback box.
pub(super) fn known(c: u8) -> bool {
    glyph(c.to_ascii_uppercase()) != BOX
}

/// Pixels across one character cell: five dots and one gap.
pub(super) const ADVANCE: i32 = 6;

/// How many bytes one pixel of a swap chain's format takes, if the menu can paint it.
/// The bytes of a black and a white pixel of a swap chain's format (used by `panel.rs`).
pub(super) fn colours(format: DXGI_FORMAT) -> Option<[&'static [u8]; 2]> {
    Some(match format {
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM => [&[0, 0, 0, 0xFF], &[0xFF; 4]],
        DXGI_FORMAT_R10G10B10A2_UNORM => [&[0, 0, 0, 0xC0], &[0xFF; 4]],
        DXGI_FORMAT_R16G16B16A16_FLOAT => [
            &[0, 0, 0, 0, 0, 0, 0, 0x3C],
            &[0, 0x3C, 0, 0x3C, 0, 0x3C, 0, 0x3C],
        ],
        _ => return None,
    })
}

pub(super) fn bytes_per_pixel(format: DXGI_FORMAT) -> Option<usize> {
    match format {
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_R10G10B10A2_UNORM => Some(4),
        DXGI_FORMAT_R16G16B16A16_FLOAT => Some(8),
        _ => None,
    }
}

/// An IEEE half from an `f32` between 0 and 1 (rounded to nearest, no NaN or infinity input).
pub(super) fn f16_bits(v: f32) -> u16 {
    let b = v.to_bits();
    let sign = ((b >> 16) & 0x8000) as u16;
    let exp = ((b >> 23) & 0xFF) as i32 - 127 + 15;
    let man = b & 0x007F_FFFF;
    if exp <= 0 {
        if exp < -10 {
            return sign;
        }
        let m = (man | 0x0080_0000) >> (1 - exp);
        return sign | ((m + 0x1000) >> 13) as u16;
    }
    if exp >= 31 {
        return sign | 0x7C00;
    }
    sign | (((exp as u32) << 10) + ((man + 0x1000) >> 13)) as u16
}

/// The bytes of one opaque `0xRRGGBB` pixel in a swap chain's format, and how many are used.
pub(super) fn pack(format: DXGI_FORMAT, rgb: u32) -> Option<([u8; 8], usize)> {
    let (r, g, b) = ((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8);
    let mut out = [0u8; 8];
    match format {
        DXGI_FORMAT_R8G8B8A8_UNORM => out[..4].copy_from_slice(&[r, g, b, 0xFF]),
        DXGI_FORMAT_B8G8R8A8_UNORM => out[..4].copy_from_slice(&[b, g, r, 0xFF]),
        DXGI_FORMAT_R10G10B10A2_UNORM => {
            let ten = |v: u8| (u32::from(v) * 1023 + 127) / 255;
            let word = ten(r) | (ten(g) << 10) | (ten(b) << 20) | (3 << 30);
            out[..4].copy_from_slice(&word.to_le_bytes());
        }
        DXGI_FORMAT_R16G16B16A16_FLOAT => {
            for (i, v) in [r, g, b].into_iter().enumerate() {
                let half = f16_bits(f32::from(v) / 255.0);
                out[i * 2..i * 2 + 2].copy_from_slice(&half.to_le_bytes());
            }
            out[6..8].copy_from_slice(&0x3C00u16.to_le_bytes());
        }
        _ => return None,
    }
    Some((out, bytes_per_pixel(format)?))
}

/// A CPU picture of `0xRRGGBB` pixels, drawn with rectangles and the dot letters,
/// then scaled up and packed into a swap chain's format by [`Canvas::render`].
#[derive(Default)]
pub(super) struct Canvas {
    pub(super) w: u32,
    pub(super) h: u32,
    px: Vec<u32>,
    /// Characters drawn that have no picture (tests insist on none).
    pub(super) missing: u32,
}

impl Canvas {
    pub(super) fn new(w: u32, h: u32) -> Canvas {
        Canvas { w, h, px: vec![0; (w * h) as usize], missing: 0 }
    }

    pub(super) fn clear(&mut self, c: u32) {
        self.px.fill(c);
        self.missing = 0;
    }

    #[cfg(test)]
    pub(super) fn get(&self, x: i32, y: i32) -> Option<u32> {
        (x >= 0 && y >= 0 && (x as u32) < self.w && (y as u32) < self.h)
            .then(|| self.px[y as usize * self.w as usize + x as usize])
    }

    pub(super) fn dot(&mut self, x: i32, y: i32, c: u32) {
        if x >= 0 && y >= 0 && (x as u32) < self.w && (y as u32) < self.h {
            self.px[y as usize * self.w as usize + x as usize] = c;
        }
    }

    pub(super) fn fill(&mut self, x: i32, y: i32, w: i32, h: i32, c: u32) {
        let (x0, y0) = (x.max(0), y.max(0));
        let (x1, y1) = ((x + w).min(self.w as i32), (y + h).min(self.h as i32));
        for yy in y0..y1 {
            let row = yy as usize * self.w as usize;
            self.px[row + x0 as usize..row + x1.max(x0) as usize].fill(c);
        }
    }

    /// A one-pixel outline just inside the rectangle.
    pub(super) fn frame(&mut self, x: i32, y: i32, w: i32, h: i32, c: u32) {
        self.fill(x, y, w, 1, c);
        self.fill(x, y + h - 1, w, 1, c);
        self.fill(x, y, 1, h, c);
        self.fill(x + w - 1, y, 1, h, c);
    }

    /// A rectangle with its four corner pixels left out.
    pub(super) fn pill(&mut self, x: i32, y: i32, w: i32, h: i32, c: u32) {
        self.fill(x + 1, y, w - 2, h, c);
        self.fill(x, y + 1, w, h - 2, c);
    }

    pub(super) fn text_width(s: &str) -> i32 {
        (s.chars().count() as i32 * ADVANCE - 1).max(0)
    }

    /// Writes `s` (any case) with its top-left at `(x, y)`; returns where the next character would go.
    pub(super) fn text(&mut self, x: i32, y: i32, s: &str, c: u32) -> i32 {
        let mut at = x;
        for ch in s.chars() {
            let byte = if ch.is_ascii() { ch as u8 } else { b'?' };
            if byte != b' ' && !known(byte) {
                self.missing += 1;
            }
            let rows = glyph(byte.to_ascii_uppercase());
            for (dy, bits) in rows.into_iter().enumerate() {
                for dx in 0..5 {
                    if (bits >> (4 - dx)) & 1 != 0 {
                        self.dot(at + dx, y + dy as i32, c);
                    }
                }
            }
            at += ADVANCE;
        }
        at
    }

    /// Writes `s` with its left edge at `x + (width - text) / 2`.
    pub(super) fn text_centred(&mut self, x: i32, width: i32, y: i32, s: &str, c: u32) {
        let at = x + (width - Self::text_width(s)) / 2;
        self.text(at, y, s, c);
    }

    /// Paints the picture at `scale` times its size into `out` (rows `pitch` bytes apart);
    /// returns how many bytes of `out` hold picture.
    pub(super) fn render(&self, format: DXGI_FORMAT, scale: u32, pitch: usize, out: &mut Vec<u8>) -> usize {
        let Some(bytes) = bytes_per_pixel(format) else {
            return 0;
        };
        let rows = (self.h * scale) as usize;
        out.clear();
        out.resize(pitch * rows, 0);
        let mut last = (u32::MAX, [0u8; 8]);
        for y in 0..self.h {
            let top = pitch * (y * scale) as usize;
            for x in 0..self.w {
                let c = self.px[(y * self.w + x) as usize];
                if c != last.0 {
                    last = (c, pack(format, c).map(|p| p.0).unwrap_or_default());
                }
                for i in 0..scale {
                    let at = top + (x * scale + i) as usize * bytes;
                    out[at..at + bytes].copy_from_slice(&last.1[..bytes]);
                }
            }
            for i in 1..scale as usize {
                out.copy_within(top..top + pitch, top + i * pitch);
            }
        }
        pitch * rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_symbols_have_pictures() {
        let wanted = b"[]%~|#^;'\"*&+-=()/:<>!?_,.";
        for &c in wanted {
            assert!(known(c), "{}", c as char);
        }
        assert!(!known(b'@'));
        // The star is a picture of its own.
        assert_ne!(glyph(b'*'), glyph(b'+'));
        assert_ne!(glyph(b'*'), glyph(b'#'));
    }

    #[test]
    fn colours_pack_per_format() {
        let c = 0x38BDF8;
        assert_eq!(pack(DXGI_FORMAT_R8G8B8A8_UNORM, c), Some(([0x38, 0xBD, 0xF8, 0xFF, 0, 0, 0, 0], 4)));
        assert_eq!(pack(DXGI_FORMAT_B8G8R8A8_UNORM, c), Some(([0xF8, 0xBD, 0x38, 0xFF, 0, 0, 0, 0], 4)));
        let ten = pack(DXGI_FORMAT_R10G10B10A2_UNORM, 0xFFFFFF).unwrap().0;
        assert_eq!(u32::from_le_bytes([ten[0], ten[1], ten[2], ten[3]]), 0xFFFF_FFFF);
        let half = pack(DXGI_FORMAT_R16G16B16A16_FLOAT, 0xFF0000).unwrap();
        assert_eq!(half.1, 8);
        assert_eq!(&half.0, &[0, 0x3C, 0, 0, 0, 0, 0, 0x3C]);
        assert!(pack(DXGI_FORMAT_UNKNOWN, c).is_none());
    }

    #[test]
    fn halves_match_ieee() {
        assert_eq!(f16_bits(0.0), 0);
        assert_eq!(f16_bits(1.0), 0x3C00);
        assert_eq!(f16_bits(0.5), 0x3800);
        assert_eq!(f16_bits(0.25), 0x3400);
        // The smallest normal half and a subnormal one.
        assert_eq!(f16_bits(6.103_515_6e-5), 0x0400);
        assert_eq!(f16_bits(5.960_464_5e-8), 0x0001);
    }

    #[test]
    fn canvas_scales_and_clips() {
        let mut canvas = Canvas::new(4, 2);
        canvas.clear(0x000000);
        canvas.fill(-5, -1, 7, 2, 0xFFFFFF);
        assert_eq!(canvas.get(1, 0), Some(0xFFFFFF));
        assert_eq!(canvas.get(2, 0), Some(0));
        assert_eq!(canvas.get(4, 0), None);
        let mut out = Vec::new();
        let used = canvas.render(DXGI_FORMAT_R8G8B8A8_UNORM, 2, 64, &mut out);
        assert_eq!(used, 64 * 4);
        assert_eq!(&out[0..4], &[0xFF; 4]);
        assert_eq!(&out[4..8], &[0xFF; 4], "scaled pixel is two wide");
        assert_eq!(&out[64..68], &[0xFF; 4], "and two high");
        assert_eq!(&out[16..20], &[0, 0, 0, 0xFF]);
        canvas.text(0, 0, "A?@", 0x123456);
        assert_eq!(canvas.missing, 1, "only @ lacks a picture");
    }
}
