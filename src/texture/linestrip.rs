//! What a painted-line texture draws ACROSS the line, read from its colours.
//!
//! MSFS paints a line by tiling a strip texture along it: the strip runs the
//! length of the image and its profile across the line is the image's columns
//! (the road-edge line of one airport pack is white | dark red | white, about
//! 33:64:36 px of 2048). This reads those columns, so a rule can follow what
//! the texture shows and never what the material is called. The red of such a
//! strip is dark (about 110, 50, 45), so a colour is told by hue and chroma,
//! not by a strict red threshold.

/// The across-line profile a line texture draws, when it is one X-Plane has a
/// line of its own for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineStrip {
    /// A white stripe, a red core, a white stripe (X-Plane's `stand_safety.lin`).
    WhiteRedWhite,
}

/// The longer side the texture is read at; the strip's columns keep their order.
const READ_SIDE: u32 = 512;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    White,
    Red,
    Other,
}

fn class_of(r: u8, g: u8, b: u8) -> Class {
    let (r, g, b) = (r as i32, g as i32, b as i32);
    let (mx, mn) = (r.max(g).max(b), r.min(g).min(b));
    if mn >= 170 && mx - mn <= 45 {
        Class::White
    } else if r >= 70 && r - g >= 35 && r - b >= 30 && (g - b).abs() <= 40 {
        // Dark red by hue: red clearly over both other channels, which stay
        // near each other (an orange or a yellow has green far over blue or
        // red barely over green).
        Class::Red
    } else {
        Class::Other
    }
}

/// The strip an RGBA8 image (`w` x `h`, top row first) draws across its
/// columns, or `None`. The white | red | white test needs: the opaque columns
/// in one run; in it the red core opaque and red along the whole length (a
/// dashed or patterned core is not taken), the white stripes white along at
/// least half of it (the outer edge of a stripe may be ragged); a white
/// stripe, the core, a white stripe, each wide enough to be a stripe; and no
/// more than 8 % of the strip's columns that are neither (the blended pixels
/// at the stripe edges).
pub fn classify_rgba(w: u32, h: u32, rgba: &[u8]) -> Option<LineStrip> {
    let (w, h) = (w as usize, h as usize);
    if w < 8 || h < 8 || rgba.len() < w * h * 4 {
        return None;
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Col {
        Clear,
        White,
        Red,
        Other,
    }
    let mut cols = Vec::with_capacity(w);
    for x in 0..w {
        let (mut white, mut red, mut other) = (0usize, 0usize, 0usize);
        for y in 0..h {
            let i = (y * w + x) * 4;
            if rgba[i + 3] < 128 {
                continue;
            }
            match class_of(rgba[i], rgba[i + 1], rgba[i + 2]) {
                Class::White => white += 1,
                Class::Red => red += 1,
                Class::Other => other += 1,
            }
        }
        let opaque = white + red + other;
        let frac = |n: usize| n as f64 / h as f64;
        cols.push(if frac(opaque) < 0.5 {
            Col::Clear
        } else if frac(red) >= 0.9 {
            Col::Red
        } else if red == 0 && other * 10 <= opaque {
            Col::White
        } else {
            Col::Other
        });
    }
    // The opaque columns must be one run.
    let first = cols.iter().position(|&c| c != Col::Clear)?;
    let last = cols.iter().rposition(|&c| c != Col::Clear)?;
    let strip = &cols[first..=last];
    if strip.contains(&Col::Clear) {
        return None;
    }
    let width = strip.len();
    if width < 6 {
        return None;
    }
    if strip.iter().filter(|&&c| c == Col::Other).count() * 100 > width * 8 {
        return None;
    }
    // Runs of white and red, the blended columns between them left out.
    let mut runs: Vec<(Col, usize)> = Vec::new();
    for &c in strip.iter().filter(|&&c| c != Col::Other) {
        match runs.last_mut() {
            Some((k, n)) if *k == c => *n += 1,
            _ => runs.push((c, 1)),
        }
    }
    let share = |n: usize| n as f64 / width as f64;
    match runs.as_slice() {
        [(Col::White, a), (Col::Red, r), (Col::White, b)] if share(*a) >= 0.15 && share(*b) >= 0.15 && share(*r) >= 0.25 => {
            Some(LineStrip::WhiteRedWhite)
        }
        _ => None,
    }
}

/// The strip a texture file draws across its line: PNG, DDS or KTX2.
pub fn classify_file(path: &std::path::Path) -> Option<LineStrip> {
    let (_, w, h, rgba) = super::read_and_decode_image_file_with_timeout(path, READ_SIDE).ok()?;
    classify_rgba(w, h, &rgba)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHITE: [u8; 4] = [240, 240, 240, 255];
    const RED: [u8; 4] = [110, 50, 45, 255];
    const YELLOW: [u8; 4] = [235, 190, 30, 255];
    const CLEAR: [u8; 4] = [255, 255, 255, 0];

    /// A 64 x 64 image whose columns 20..52 are the strip `cols` (8 px each
    /// unless given), `pixel(column kind, row)` choosing every pixel.
    fn strip(parts: &[([u8; 4], usize)], row: impl Fn([u8; 4], usize) -> [u8; 4]) -> Option<LineStrip> {
        let (w, h) = (64usize, 64usize);
        let mut img = vec![0u8; w * h * 4];
        for y in 0..h {
            let mut x = 20;
            for &(c, n) in parts {
                for _ in 0..n {
                    img[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&row(c, y));
                    x += 1;
                }
            }
            for xx in (0..20).chain(x..w) {
                img[(y * w + xx) * 4..(y * w + xx) * 4 + 4].copy_from_slice(&CLEAR);
            }
        }
        classify_rgba(w as u32, h as u32, &img)
    }

    fn plain(c: [u8; 4], _y: usize) -> [u8; 4] {
        c
    }

    #[test]
    fn a_white_dark_red_white_strip_is_taken() {
        assert_eq!(strip(&[(WHITE, 8), (RED, 16), (WHITE, 9)], plain), Some(LineStrip::WhiteRedWhite));
    }

    #[test]
    fn plain_white_and_yellow_strips_are_not() {
        assert_eq!(strip(&[(WHITE, 32)], plain), None);
        assert_eq!(strip(&[(YELLOW, 32)], plain), None);
        assert_eq!(strip(&[(WHITE, 8), (YELLOW, 16), (WHITE, 8)], plain), None, "a yellow core is not red");
    }

    #[test]
    fn a_red_core_that_is_red_along_half_the_length_only_is_not() {
        let dashed = |c: [u8; 4], y: usize| if c == RED && y % 32 >= 16 { CLEAR } else { c };
        assert_eq!(strip(&[(WHITE, 8), (RED, 16), (WHITE, 8)], dashed), None);
        let patched = |c: [u8; 4], y: usize| if c == RED && y % 32 >= 16 { WHITE } else { c };
        assert_eq!(strip(&[(WHITE, 8), (RED, 16), (WHITE, 8)], patched), None);
    }

    #[test]
    fn a_red_edge_is_not_a_white_red_white_strip() {
        assert_eq!(strip(&[(WHITE, 12), (RED, 20)], plain), None, "white | red only");
        assert_eq!(strip(&[(RED, 32)], plain), None);
    }
}
