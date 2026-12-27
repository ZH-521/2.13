//! Texture atlases: several images on one square sheet, for a model that
//! must be one X-Plane object (one texture set), such as a jetway's art
//! (see `crate::objects`). The sheets are top row first, like every texture
//! written, and texture coordinates follow glTF's convention (v = 0 at the
//! top row) until the object writer flips them.

/// Where an image lies on a sheet: its top-left pixel and its size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cell {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// A packing: the sheet's side, each image's cell (in the order given), and
/// how many times every cell was halved to fit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub side: u32,
    pub cells: Vec<Cell>,
    pub halvings: u32,
}

/// The flat normal of the converter's normal maps (`texture::normal_metal_png`):
/// straight out of the surface, no metalness, half smooth.
pub const FLAT_NORMAL: [u8; 4] = [128, 128, 0, 128];

/// The night colour of a part that does not glow: black and clear. X-Plane
/// 12 adds a night texture's alpha to the day texture's (the rule
/// `model3d::obj8::emissive_colour` follows), so a part without a night
/// image of its own must add none, or blended and masked parts sharing the
/// lit sheet (a jetway's glass) are drawn solid at night.
pub const DARK: [u8; 4] = [0, 0, 0, 0];

/// How close to a whole repeat a texture coordinate counts as on it.
const TILE_TOLERANCE: f32 = 0.001;

/// Lay cells of `sizes` (width, height) in shelves, tallest first, on the
/// smallest power-of-two square that holds them, at most `max_side`; when
/// they do not fit at `max_side`, every cell is halved until they do.
pub fn pack(sizes: &[(u32, u32)], max_side: u32) -> Layout {
    let max_side = max_side.max(1).next_power_of_two();
    let mut sizes: Vec<(u32, u32)> = sizes.iter().map(|&(w, h)| (w.max(1), h.max(1))).collect();
    let mut halvings = 0;
    loop {
        let largest = sizes.iter().map(|&(w, h)| w.max(h)).max().unwrap_or(1);
        let mut side = largest.next_power_of_two();
        while side <= max_side {
            if let Some(cells) = shelves(&sizes, side) {
                return Layout { side, cells, halvings };
            }
            side *= 2;
        }
        sizes = sizes.iter().map(|&(w, h)| ((w / 2).max(1), (h / 2).max(1))).collect();
        halvings += 1;
    }
}

/// Cells of `sizes` in shelves on a square of `side`, tallest first, or
/// `None` when they do not fit.
fn shelves(sizes: &[(u32, u32)], side: u32) -> Option<Vec<Cell>> {
    let mut order: Vec<usize> = (0..sizes.len()).collect();
    order.sort_by_key(|&i| (std::cmp::Reverse(sizes[i].1), std::cmp::Reverse(sizes[i].0)));
    let mut cells = vec![Cell { x: 0, y: 0, w: 0, h: 0 }; sizes.len()];
    let (mut x, mut y, mut shelf) = (0u32, 0u32, 0u32);
    for i in order {
        let (w, h) = sizes[i];
        if w > side {
            return None;
        }
        if x + w > side {
            y += shelf;
            x = 0;
            shelf = 0;
        }
        if y + h > side {
            return None;
        }
        cells[i] = Cell { x, y, w, h };
        x += w;
        shelf = shelf.max(h);
    }
    Some(cells)
}

/// The sheet of `layout`, RGBA8 top row first: each image (width, height,
/// RGBA8) scaled to its cell, a cell without one filled with `fill`, the
/// rest of the sheet transparent black.
pub fn compose(layout: &Layout, images: &[Option<(u32, u32, Vec<u8>)>], fill: [u8; 4]) -> Vec<u8> {
    let side = layout.side as usize;
    let mut out = vec![0u8; side * side * 4];
    for (cell, image) in layout.cells.iter().zip(images) {
        let pixels: Vec<u8> = match image {
            Some((w, h, rgba)) if (*w, *h) == (cell.w, cell.h) && rgba.len() == (w * h * 4) as usize => rgba.clone(),
            Some((w, h, rgba)) => match image::RgbaImage::from_raw(*w, *h, rgba.clone()) {
                Some(img) => image::imageops::resize(&img, cell.w, cell.h, image::imageops::FilterType::Triangle).into_raw(),
                None => fill.repeat((cell.w * cell.h) as usize),
            },
            None => fill.repeat((cell.w * cell.h) as usize),
        };
        let row = cell.w as usize * 4;
        for r in 0..cell.h as usize {
            let at = ((cell.y as usize + r) * side + cell.x as usize) * 4;
            out[at..at + row].copy_from_slice(&pixels[r * row..(r + 1) * row]);
        }
    }
    out
}

/// The least side of a flat set's cell (see [`flat_cell`]).
pub const FLAT_CELL: u32 = 16;

/// Whether a texture set's images (day, night, normal: width, height,
/// RGBA8) are each absent or one colour: then every point of its cell looks
/// the same, and its triangles can all sample the cell's centre (see
/// [`centre`]) whatever their texture coordinates. A set with a one-colour
/// day image and a patterned night or normal image is not flat.
pub fn is_flat(images: &[Option<&(u32, u32, Vec<u8>)>]) -> bool {
    images.iter().flatten().all(|(_, _, rgba)| rgba.chunks_exact(4).all(|t| t == &rgba[..4]))
}

/// A flat set's cell: its size, at least [`FLAT_CELL`] each way, so that a
/// sheet loaded three halvings down still holds a texel of the set's colour
/// alone around the cell's centre.
pub fn flat_cell((w, h): (u32, u32)) -> (u32, u32) {
    (w.max(FLAT_CELL), h.max(FLAT_CELL))
}

/// The centre of `cell` on a sheet of `side`, as a texture coordinate (v = 0
/// at the top row).
pub fn centre(cell: Cell, side: u32) -> [f32; 2] {
    let s = side.max(1) as f32;
    [(cell.x as f32 + cell.w as f32 / 2.0) / s, (cell.y as f32 + cell.h as f32 / 2.0) / s]
}

/// One axis of a triangle's texture coordinates brought into one repeat
/// [0, 1]: shifted by the repeat all three lie in (tolerance
/// `TILE_TOLERANCE`), or, when they span more than one, by the floor of the
/// smallest and clamped (squashed). Returns the values and whether squashed.
fn wrap(v: [f32; 3]) -> ([f32; 3], bool) {
    let lo = v.iter().copied().fold(f32::INFINITY, f32::min);
    let hi = v.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    if !lo.is_finite() || !hi.is_finite() {
        return ([0.0; 3], true);
    }
    let n = (lo + TILE_TOLERANCE).floor();
    let (shift, squashed) = if hi <= n + 1.0 + TILE_TOLERANCE { (n, false) } else { (lo.floor(), true) };
    (v.map(|c| (c - shift).clamp(0.0, 1.0)), squashed)
}

/// A triangle's texture coordinates `uv` (glTF's: v = 0 at the top row)
/// moved into `cell` of a sheet of `side`: `u' = (x + wrap(u) w) / side`,
/// `v' = (y + wrap(v) h) / side`. Returns the new coordinates and whether
/// the triangle was squashed into one repeat (see [`wrap`]).
pub fn remap(uv: [[f32; 2]; 3], cell: Cell, side: u32) -> ([[f32; 2]; 3], bool) {
    let s = side.max(1) as f32;
    let (u, su) = wrap([uv[0][0], uv[1][0], uv[2][0]]);
    let (v, sv) = wrap([uv[0][1], uv[1][1], uv[2][1]]);
    let at = |k: usize| [(cell.x as f32 + u[k] * cell.w as f32) / s, (cell.y as f32 + v[k] * cell.h as f32) / s];
    ([at(0), at(1), at(2)], su || sv)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn overlaps(a: &Cell, b: &Cell) -> bool {
        a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
    }

    fn check(layout: &Layout) {
        for (i, a) in layout.cells.iter().enumerate() {
            assert!(a.x + a.w <= layout.side && a.y + a.h <= layout.side, "{a:?} off a {} sheet", layout.side);
            for b in &layout.cells[i + 1..] {
                assert!(!overlaps(a, b), "{a:?} {b:?}");
            }
        }
    }

    #[test]
    fn cells_go_on_the_smallest_power_of_two_square() {
        // Heathrow's Jetway1: eight 512 sets and a 4x4 solid colour.
        let mut sizes = vec![(512, 512); 8];
        sizes.push((4, 4));
        let l = pack(&sizes, 4096);
        assert_eq!((l.side, l.halvings), (2048, 0));
        check(&l);
        assert!(l.cells.iter().zip(&sizes).all(|(c, s)| (c.w, c.h) == *s));
        // Sides that are not powers of two still get a power-of-two sheet.
        let l = pack(&[(300, 200), (100, 50)], 4096);
        assert_eq!(l.side, 512);
        check(&l);
    }

    #[test]
    fn cells_that_do_not_fit_are_halved() {
        let l = pack(&[(1024, 1024); 5], 2048);
        assert_eq!((l.side, l.halvings), (2048, 1));
        assert!(l.cells.iter().all(|c| (c.w, c.h) == (512, 512)));
        check(&l);
    }

    #[test]
    fn tallest_cells_go_first() {
        let l = pack(&[(4, 4), (8, 8)], 16);
        assert_eq!(l.side, 8 + 8);
        assert_eq!((l.cells[1].x, l.cells[1].y), (0, 0), "the taller cell starts the first shelf");
        assert_eq!((l.cells[0].x, l.cells[0].y), (8, 0));
    }

    #[test]
    fn a_sheet_holds_each_image_in_its_cell() {
        let layout = Layout {
            side: 4,
            cells: vec![Cell { x: 0, y: 0, w: 2, h: 2 }, Cell { x: 2, y: 2, w: 2, h: 2 }],
            halvings: 0,
        };
        let red = (2, 2, [255, 0, 0, 255].repeat(4));
        let sheet = compose(&layout, &[Some(red), None], [0, 255, 0, 255]);
        let px = |x: usize, y: usize| sheet[(y * 4 + x) * 4..(y * 4 + x) * 4 + 4].to_vec();
        assert_eq!(px(1, 1), [255, 0, 0, 255]);
        assert_eq!(px(3, 3), [0, 255, 0, 255], "a missing image fills its cell");
        assert_eq!(px(3, 0), [0, 0, 0, 0], "outside every cell");
        // An image of another size is scaled to its cell.
        let big = (4, 4, [0, 0, 255, 255].repeat(16));
        let sheet = compose(&layout, &[Some(big), None], [0; 4]);
        assert_eq!(sheet[0..4], [0, 0, 255, 255]);
    }

    #[test]
    fn a_triangle_within_one_repeat_moves_into_its_cell() {
        let cell = Cell { x: 4, y: 0, w: 4, h: 4 };
        let (uv, squashed) = remap([[2.25, 0.25], [2.5, 0.5], [2.75, 0.75]], cell, 8);
        assert!(!squashed);
        assert_eq!(uv, [[0.625, 0.125], [0.75, 0.25], [0.875, 0.375]]);
        // Within the tolerance of a repeat's edge counts as inside it.
        let (_, squashed) = remap([[-0.0005, 0.0], [1.0005, 0.0], [0.5, 1.0]], cell, 8);
        assert!(!squashed);
    }

    #[test]
    fn a_triangle_spanning_repeats_is_squashed() {
        let cell = Cell { x: 0, y: 0, w: 8, h: 8 };
        let (uv, squashed) = remap([[0.5, 0.0], [1.5, 0.0], [1.25, 0.5]], cell, 8);
        assert!(squashed);
        assert_eq!(uv, [[0.5, 0.0], [1.0, 0.0], [1.0, 0.5]], "shifted by the floor of the smallest and clamped");
        let (uv, squashed) = remap([[-0.12, 0.0], [0.3, 0.0], [0.2, 0.5]], cell, 8);
        assert!(squashed);
        assert!((uv[0][0] - 0.88).abs() < 1e-6 && uv[1][0] == 1.0, "{uv:?}");
    }

    #[test]
    fn a_set_of_one_colour_or_absent_images_is_flat() {
        let red = (2u32, 2u32, [200u8, 0, 0, 255].repeat(4));
        let mut patterned = red.clone();
        patterned.2[4] = 10; // the second texel differs
        assert!(is_flat(&[Some(&red), None, None]));
        assert!(is_flat(&[None, None, None]), "no image at all");
        assert!(is_flat(&[Some(&red), Some(&red), Some(&red)]));
        assert!(!is_flat(&[Some(&patterned), None, None]), "a patterned day image");
        assert!(!is_flat(&[Some(&red), Some(&patterned), None]), "a one-colour day image with a patterned night image");
        assert!(!is_flat(&[Some(&red), None, Some(&patterned)]), "a one-colour day image with a patterned normal map");
    }

    #[test]
    fn a_flat_cell_is_at_least_sixteen_texels_each_way() {
        assert_eq!(flat_cell((4, 4)), (16, 16));
        assert_eq!(flat_cell((8, 8)), (16, 16));
        assert_eq!(flat_cell((64, 4)), (64, 16), "a larger side is kept");
    }

    #[test]
    fn a_one_colour_image_fills_a_larger_cell_with_its_colour() {
        let layout = Layout { side: 32, cells: vec![Cell { x: 16, y: 0, w: 16, h: 16 }], halvings: 0 };
        let grey = (4, 4, [45, 45, 45, 255].repeat(16));
        let sheet = compose(&layout, &[Some(grey)], [255; 4]);
        for y in 0..16 {
            for x in 16..32 {
                let at = (y * 32 + x) * 4;
                assert_eq!(sheet[at..at + 4], [45, 45, 45, 255], "texel {x},{y}");
            }
        }
    }

    #[test]
    fn the_centre_of_a_cell_on_the_sheet() {
        assert_eq!(centre(Cell { x: 16, y: 32, w: 16, h: 16 }, 64), [0.375, 0.625]);
    }

    #[test]
    fn v_counts_rows_from_the_top() {
        // A cell in the sheet's bottom half: v = 0 (its top row) is half way down.
        let cell = Cell { x: 0, y: 4, w: 4, h: 4 };
        let (uv, _) = remap([[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]], cell, 8);
        assert_eq!(uv, [[0.0, 0.5], [0.5, 0.5], [0.0, 1.0]]);
    }
}
