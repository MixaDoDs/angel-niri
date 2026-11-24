//! angel-niri: magnetic edges. A floating window dragged with an edge near the screen's working
//! area (the bars left out) clings to it, a gap in from it as tiled windows stand; let go there,
//! it stays. Within `REACH` logical pixels: KDE's border snap zone, Windows' feel. Its own window
//! edges only (the shell's mini island, 24.11: "no magnetism to the edges").

use smithay::utils::{Logical, Point, Rectangle};

/// How near an edge pulls (logical pixels).
pub const REACH: f64 = 20.;

/// The pull on a window at `win` within `area` (both on the output), `gap` in from its edges.
pub fn pull(
    win: Rectangle<f64, Logical>,
    area: Rectangle<f64, Logical>,
    gap: f64,
) -> Point<f64, Logical> {
    let axis = |lo: f64, len: f64, a_lo: f64, a_len: f64| {
        let (to_lo, to_hi) = (a_lo + gap - lo, a_lo + a_len - gap - (lo + len));
        // too big for the gaps: no pull either way
        if len > a_len - 2. * gap {
            0.
        } else if to_lo.abs() < REACH && to_lo.abs() <= to_hi.abs() {
            to_lo
        } else if to_hi.abs() < REACH {
            to_hi
        } else {
            0.
        }
    };
    Point::from((
        axis(win.loc.x, win.size.w, area.loc.x, area.size.w),
        axis(win.loc.y, win.size.h, area.loc.y, area.size.h),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: f64, y: f64, w: f64, h: f64) -> Rectangle<f64, Logical> {
        Rectangle::new(Point::from((x, y)), (w, h).into())
    }

    #[test]
    fn near_edges_pull_far_ones_dont() {
        let area = r(0., 40., 1920., 1000.);
        // 12 px off the left gap, 5 px off the bottom one
        assert_eq!(pull(r(28., 500., 400., 300.), area, 16.), Point::from((-12., 0.)));
        assert_eq!(pull(r(800., 500., 400., 519.), area, 16.), Point::from((0., 5.)));
        // in the middle: nothing
        assert_eq!(pull(r(800., 400., 400., 300.), area, 16.), Point::from((0., 0.)));
        // past the right edge a little: back to it
        assert_eq!(pull(r(1510., 400., 400., 300.), area, 16.), Point::from((-6., 0.)));
        // wider than the room: no pull
        assert_eq!(pull(r(10., 400., 1910., 300.), area, 16.), Point::from((0., 0.)));
    }
}
