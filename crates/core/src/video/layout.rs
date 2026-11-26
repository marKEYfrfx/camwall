/// A rectangle in display pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// The whole display.
pub fn full(display: (u32, u32)) -> Rect {
    Rect {
        x: 0,
        y: 0,
        w: display.0 as i32,
        h: display.1 as i32,
    }
}

/// Tile for camera `index` of `camera_count`: one camera fills the display,
/// otherwise a 2x2 grid. The right/bottom tiles absorb any odd leftover pixel
/// so the tiles exactly cover the display.
///
/// Panics if `index >= 4` or `index >= camera_count` (config caps cameras at 4).
pub fn grid_tile(index: usize, camera_count: usize, display: (u32, u32)) -> Rect {
    assert!(
        index < 4 && index < camera_count,
        "tile index {index} out of range for {camera_count} camera(s) (max 4)"
    );
    if camera_count == 1 {
        return full(display);
    }
    let (dw, dh) = (display.0 as i32, display.1 as i32);
    let (tw, th) = (dw / 2, dh / 2);
    let (col, row) = ((index % 2) as i32, (index / 2) as i32);
    Rect {
        x: col * tw,
        y: row * th,
        w: if col == 1 { dw - tw } else { tw },
        h: if row == 1 { dh - th } else { th },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quadrants_on_1600x900() {
        let d = (1600, 900);
        assert_eq!(
            grid_tile(0, 4, d),
            Rect {
                x: 0,
                y: 0,
                w: 800,
                h: 450
            }
        );
        assert_eq!(
            grid_tile(1, 4, d),
            Rect {
                x: 800,
                y: 0,
                w: 800,
                h: 450
            }
        );
        assert_eq!(
            grid_tile(2, 4, d),
            Rect {
                x: 0,
                y: 450,
                w: 800,
                h: 450
            }
        );
        assert_eq!(
            grid_tile(3, 4, d),
            Rect {
                x: 800,
                y: 450,
                w: 800,
                h: 450
            }
        );
    }
    #[test]
    fn single_camera_fills_display() {
        assert_eq!(grid_tile(0, 1, (1600, 900)), full((1600, 900)));
    }
    #[test]
    fn two_or_three_cameras_still_use_quadrants() {
        assert_eq!(
            grid_tile(1, 2, (1600, 900)),
            Rect {
                x: 800,
                y: 0,
                w: 800,
                h: 450
            }
        );
    }
    #[test]
    fn odd_display_tiles_cover_exactly() {
        assert_eq!(
            grid_tile(3, 4, (1601, 901)),
            Rect {
                x: 800,
                y: 450,
                w: 801,
                h: 451
            }
        );
        assert_eq!(
            grid_tile(0, 4, (1601, 901)),
            Rect {
                x: 0,
                y: 0,
                w: 800,
                h: 450
            }
        );
    }
    #[test]
    #[should_panic(expected = "tile index")]
    fn index_out_of_range_panics() {
        grid_tile(2, 2, (1600, 900));
    }
    #[test]
    #[should_panic(expected = "tile index")]
    fn index_over_four_panics() {
        grid_tile(4, 9, (1600, 900));
    }
}
