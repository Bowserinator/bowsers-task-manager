//! Annular SVG paths for the disk chart.
use btm_core::diskmap::Placed;
use std::fmt::Write;

pub fn path(out: &mut String, s: Placed, side: f32) {
    out.clear();
    let c = side / 2.0;
    let (sin0, cos0) = (s.a0 * std::f32::consts::TAU).sin_cos();
    let (sin1, cos1) = (s.a1 * std::f32::consts::TAU).sin_cos();
    let (r, i) = (s.r_out, s.r_in);
    if s.a1 - s.a0 >= 1.0 - 1e-6 {
        let _=write!(out,"M {c:.1} {:.1} A {r:.1} {r:.1} 0 1 1 {c:.1} {:.1} A {r:.1} {r:.1} 0 1 1 {c:.1} {:.1} L {c:.1} {:.1} A {i:.1} {i:.1} 0 1 0 {c:.1} {:.1} A {i:.1} {i:.1} 0 1 0 {c:.1} {:.1} Z",c-r,c+r,c-r,c-i,c+i,c-i);
    } else {
        let large = i32::from(s.a1 - s.a0 > 0.5);
        let _ = write!(
            out,
            "M {:.1} {:.1} A {r:.1} {r:.1} 0 {large} 1 {:.1} {:.1}",
            c + r * sin0,
            c - r * cos0,
            c + r * sin1,
            c - r * cos1
        );
        if i < 0.5 {
            let _ = write!(out, " L {c:.1} {c:.1} Z");
        } else {
            let _ = write!(
                out,
                " L {:.1} {:.1} A {i:.1} {i:.1} 0 {large} 0 {:.1} {:.1} Z",
                c + i * sin1,
                c - i * cos1,
                c + i * sin0,
                c - i * cos0
            );
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quarter_and_full_ring() {
        let mut out = String::new();
        let mut p = Placed { a0: 0.0, a1: 0.25, r_in: 10.0, r_out: 20.0, alpha: 1.0 };
        path(&mut out, p, 100.0);
        assert_eq!(
            out,
            "M 50.0 30.0 A 20.0 20.0 0 0 1 70.0 50.0 L 60.0 50.0 A 10.0 10.0 0 0 0 50.0 40.0 Z"
        );
        p.a1 = 1.0;
        path(&mut out, p, 100.0);
        assert_eq!(out.matches(" A ").count(), 4);
        assert!(out.ends_with("50.0 40.0 Z"));
    }
}
