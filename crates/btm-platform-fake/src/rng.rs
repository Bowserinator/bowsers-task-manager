//! Tiny deterministic generators (no `rand` dependency; fake data must be reproducible).

pub fn splitmix(x: u64) -> u64 {
    let mut z = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Deterministic value in `[0, 1)` from two keys.
pub fn hash01(a: u64, b: u64) -> f32 {
    (splitmix(a ^ splitmix(b)) >> 40) as f32 / (1u64 << 24) as f32
}

/// Smooth-ish signal in `[0, 1]`: a slow sine plus half-second value noise.
pub fn signal01(seed: u64, key: u64, t: f32, period: f32) -> f32 {
    let phase = hash01(seed, key) * std::f32::consts::TAU;
    let sine = 0.5 + 0.5 * (std::f32::consts::TAU * t / period.max(0.1) + phase).sin();
    let noise = hash01(seed ^ key.rotate_left(17), (t * 2.0).floor() as i64 as u64);
    (0.65 * sine + 0.35 * noise).clamp(0.0, 1.0)
}

pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(splitmix(seed))
    }
    pub fn next_u64(&mut self) -> u64 {
        self.0 = splitmix(self.0);
        self.0
    }
    pub fn next_f32(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 / (1u64 << 24) as f32
    }
    /// Uniform in `0..n` (`n > 0`).
    pub fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n.max(1) as u64) as usize
    }
    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_and_in_range() {
        assert_eq!(hash01(1, 2), hash01(1, 2));
        assert_ne!(hash01(1, 2), hash01(1, 3));
        for i in 0..1000 {
            let v = signal01(7, i, i as f32 * 0.37, 30.0);
            assert!((0.0..=1.0).contains(&v));
        }
        let mut a = Rng::new(5);
        let mut b = Rng::new(5);
        assert_eq!(a.next_u64(), b.next_u64());
        assert!(a.below(10) < 10);
    }
}
