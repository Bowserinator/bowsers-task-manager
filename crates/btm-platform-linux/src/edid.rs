//! The first detailed timing of a monitor's EDID: its preferred mode and physical size.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Edid {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: f32,
    /// Size of the visible area; `None` when the monitor does not report it (projectors).
    pub size_mm: Option<(u32, u32)>,
}

const FIRST_TIMING: usize = 54;
const HEADER: [u8; 8] = [0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0];

pub fn parse(bytes: &[u8]) -> Option<Edid> {
    if bytes.len() < FIRST_TIMING + 18 || bytes[..8] != HEADER {
        return None;
    }
    let d = &bytes[FIRST_TIMING..FIRST_TIMING + 18];
    let pixel_clock_hz = u32::from(u16::from_le_bytes([d[0], d[1]])) * 10_000;
    let pair = |low: u8, high: u8, shift: u32| u32::from(low) | (u32::from(high) >> shift & 0x0f) << 8;
    let (width, h_blank) = (pair(d[2], d[4], 4), pair(d[3], d[4], 0));
    let (height, v_blank) = (pair(d[5], d[7], 4), pair(d[6], d[7], 0));
    let total = (width + h_blank) * (height + v_blank);
    if pixel_clock_hz == 0 || total == 0 {
        return None;
    }
    let (w_mm, h_mm) = (pair(d[12], d[14], 4), pair(d[13], d[14], 0));
    Some(Edid { width, height, refresh_hz: pixel_clock_hz as f32 / total as f32, size_mm: (w_mm > 0 && h_mm > 0).then_some((w_mm, h_mm)) })
}

impl Edid {
    /// Diagonal of the visible area in inches.
    pub fn diagonal_inches(&self) -> Option<f32> {
        let (w, h) = self.size_mm?;
        Some((w as f32).hypot(h as f32) / 25.4)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_1080p_timing() {
        let mut edid = vec![0u8; 128];
        edid[..8].copy_from_slice(&HEADER);
        // 148.5 MHz, 1920+280 by 1080+45, 477 x 268 mm
        edid[54..72].copy_from_slice(&[0x02, 0x3a, 0x80, 0x18, 0x71, 0x38, 0x2d, 0x40, 0x58, 0x2c, 0x45, 0x00, 0xdd, 0x0c, 0x11, 0x00, 0x00, 0x1e]);
        let parsed = parse(&edid).unwrap();
        assert_eq!((parsed.width, parsed.height), (1920, 1080));
        assert_eq!(parsed.refresh_hz.round(), 60.0);
        assert_eq!(parsed.size_mm, Some((477, 268)));
    }

    #[test]
    fn rejects_other_data() {
        assert_eq!(parse(&[0u8; 128]), None);
    }
}
