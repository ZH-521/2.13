//! Rooms behind the panes of MSFS parallax windows.
//!
//! MSFS draws a material with `ASOBO_material_parallax_window` as rooms seen
//! through its window texture, with depth, from a texture of room views (the
//! behind-window texture). X-Plane has no parallax shader, and planes set
//! behind the panes would z-fight and double the triangles, so the rooms are
//! drawn into a copy of the window texture instead, as office windows were
//! drawn before parallax shaders: a room shows where the window texture's
//! alpha is low, the window where it is high.
//!
//! Measured on EDDF's 193 parallax materials: the behind-window texture is
//! an atlas of N x N room views (N is `roomNumberXY`: OFFICE_PARALLAX_001 is
//! 4 x 4 rooms of 512 x 256, PARALLAX-OFFICE_SMALL 2 x 2, HANGAR1 one), and
//! a room spans `roomSizeXScale` by `roomSizeYScale` UV units of the window
//! texture (0.25 on the office windows: 5.3 by 4.7 m on EDDF_S03_C, one room
//! a pane of OFFICEBUILDINGS_TILE_WINDOWS_001's 4 x 4). The material's own
//! emissive texture is the atlas's night twin (179 of the 193 are
//! `<behind>_EMIS`), in the same layout.

use super::{decode_pot_within, load, night_lit_png, pot_within, rgb_png, Converted, SourceFormat, TextureError};

/// The most rooms a side, of the atlas or across a UV unit, taken from a
/// material: EDDF's go to 4; more would be texels, not rooms.
const MAX_ROOMS: u32 = 64;

/// How a parallax window's rooms lie over one UV unit of its window texture,
/// which the composite covers and repeats as the window texture does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RoomLayout {
    /// Rooms across one UV unit of the window texture, in U and V: the
    /// inverse of the room size, rounded so the composite repeats seamlessly
    /// where the window's UVs wrap. EDDF's off-grid sizes (0.4 to 1.79, a
    /// few thousand triangles) come out up to about 1.4 times larger or
    /// smaller than MSFS draws them.
    pub per_uv: [u32; 2],
    /// Rooms on a side of the room texture (`roomNumberXY`), in U and V.
    pub atlas: [u32; 2],
}

impl RoomLayout {
    /// The layout of rooms `room_size` UV units of the window texture each
    /// way, from a room texture of `rooms` rooms a side; at least one room,
    /// and at most [`MAX_ROOMS`], each way.
    pub fn new(room_size: [f32; 2], rooms: [f32; 2]) -> RoomLayout {
        let count = |v: f32| if v.is_finite() { v.round().clamp(1.0, MAX_ROOMS as f32) as u32 } else { 1 };
        let per = |size: f32| if size > 0.0 { count(1.0 / size) } else { 1 };
        RoomLayout {
            per_uv: [per(room_size[0]), per(room_size[1])],
            atlas: [count(rooms[0]), count(rooms[1])],
        }
    }

    /// Whether the room texture lies exactly once over a UV unit of the
    /// window texture (a room size times the rooms a side of 1, as on 74 %
    /// of EDDF's parallax triangles), so a texture in its layout, such as
    /// the material's own night texture, already sits right on the window's
    /// UVs.
    pub fn is_identity(&self) -> bool {
        self.per_uv == self.atlas
    }

    /// The layout in a file name: rooms across, `x`, rooms down, `n` and the
    /// room texture's rooms a side (`4x4n4`; `1x1n2x1` when they differ).
    pub fn label(&self) -> String {
        let [u, v] = self.per_uv;
        match self.atlas {
            [a, b] if a == b => format!("{u}x{v}n{a}"),
            [a, b] => format!("{u}x{v}n{a}x{b}"),
        }
    }
}

/// An RGBA8 image, top row first.
struct Image {
    w: u32,
    h: u32,
    rgba: Vec<u8>,
}

impl Image {
    /// Decoded at its written size (see `pot_within`), then shrunk to at
    /// most `w` x `h` when larger, so sampling it smaller does not alias.
    fn decode(data: &[u8], w: u32, h: u32) -> Result<Image, TextureError> {
        let (iw, ih, rgba) = decode_pot_within(data, u32::MAX)?;
        let (nw, nh) = (iw.min(w.max(1)), ih.min(h.max(1)));
        if (nw, nh) == (iw, ih) {
            return Ok(Image { w: iw, h: ih, rgba });
        }
        let img = image::RgbaImage::from_raw(iw, ih, rgba)
            .ok_or_else(|| TextureError::Unsupported("pixel data does not match its size".into()))?;
        let small = image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Triangle);
        Ok(Image { w: nw, h: nh, rgba: small.into_raw() })
    }

    fn texel(&self, x: u32, y: u32) -> [f32; 4] {
        let i = ((y * self.w + x) * 4) as usize;
        [0, 1, 2, 3].map(|k| self.rgba[i + k] as f32)
    }

    /// Bilinear at texel coordinates (`x`, `y`) (texel centres at .5),
    /// within columns `x0..x1` and rows `y0..y1`: wrapped around them when
    /// `wrap`, else held at their edges (so a room never bleeds into its
    /// neighbour in the atlas).
    fn sample(&self, x: f32, y: f32, [x0, x1, y0, y1]: [u32; 4], wrap: bool) -> [f32; 4] {
        let fix = |p: i64, lo: u32, hi: u32| {
            let (lo, n) = (lo as i64, (hi - lo).max(1) as i64);
            let p = if wrap { lo + (p - lo).rem_euclid(n) } else { p.clamp(lo, lo + n - 1) };
            p as u32
        };
        let (fx, fy) = (x - 0.5, y - 0.5);
        let (bx, by) = (fx.floor(), fy.floor());
        let (tx, ty) = (fx - bx, fy - by);
        let (bx, by) = (bx as i64, by as i64);
        let (xa, xb) = (fix(bx, x0, x1), fix(bx + 1, x0, x1));
        let (ya, yb) = (fix(by, y0, y1), fix(by + 1, y0, y1));
        let (p, q, r, s) = (self.texel(xa, ya), self.texel(xb, ya), self.texel(xa, yb), self.texel(xb, yb));
        [0, 1, 2, 3].map(|k| (p[k] * (1.0 - tx) + q[k] * tx) * (1.0 - ty) + (r[k] * (1.0 - tx) + s[k] * tx) * ty)
    }
}

/// A texture file's size as stored, `None` when it cannot be read.
fn size_of(data: &[u8]) -> Option<(u32, u32)> {
    if super::detect(data) == SourceFormat::Png {
        let reader = image::ImageReader::with_format(std::io::Cursor::new(data), image::ImageFormat::Png);
        return reader.into_dimensions().ok();
    }
    load(data).ok().map(|img| (img.width, img.height))
}

/// Whether two texture files are the same size: a material's own night
/// texture is laid out as its rooms only when it is the room texture's
/// size, the mark of its night twin.
pub fn same_size(a: &[u8], b: &[u8]) -> bool {
    matches!((size_of(a), size_of(b)), (Some(x), Some(y)) if x == y)
}

/// Lay the rooms of the room texture `rooms` behind the window texture
/// `window` by `layout`, and give each texel `mix(window, room, window
/// alpha)` (all 0 to 255). The composite covers one UV unit of the window
/// texture, at the larger of the window texture's size and the size that
/// keeps the room cells' resolution, written as [`pot_within`] sizes
/// textures, at most `max_side`. Room (i, j) of the UV unit shows atlas cell
/// (i mod N, j mod N), counted from the top left in both textures.
fn lay_out(
    window: &[u8],
    rooms: &[u8],
    layout: RoomLayout,
    max_side: u32,
    mix: impl Fn([f32; 4], [f32; 4], f32) -> [u8; 3],
) -> Result<Converted, TextureError> {
    let [pu, pv] = layout.per_uv.map(|n| n.max(1));
    let [au, av] = layout.atlas.map(|n| n.max(1));
    let (ww, wh) = size_of(window).ok_or_else(|| TextureError::Unsupported("window texture unreadable".into()))?;
    let (aw, ah) = size_of(rooms).ok_or_else(|| TextureError::Unsupported("room texture unreadable".into()))?;
    let want = |w: u32, a: u32, per: u32, n: u32| w.max((a as u64 * per as u64 / n as u64).min(u32::MAX as u64) as u32);
    let (w, h) = pot_within(want(ww, aw, pu, au), want(wh, ah, pv, av), max_side);
    let window = Image::decode(window, w, h)?;
    let rooms = Image::decode(rooms, w * au / pu, h * av / pv)?;
    // Cell edges in the room texture, in texels.
    let edge = |n: u32, cells: u32, side: u32| n * side / cells;
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        let v = (y as f32 + 0.5) / h as f32;
        let wy = v * window.h as f32;
        let j = ((v * pv as f32) as u32).min(pv - 1);
        let fv = v * pv as f32 - j as f32;
        let cj = j % av;
        let (y0, y1) = (edge(cj, av, rooms.h), edge(cj + 1, av, rooms.h));
        for x in 0..w {
            let u = (x as f32 + 0.5) / w as f32;
            let win = window.sample(u * window.w as f32, wy, [0, window.w, 0, window.h], true);
            let i = ((u * pu as f32) as u32).min(pu - 1);
            let fu = u * pu as f32 - i as f32;
            let ci = i % au;
            let (x0, x1) = (edge(ci, au, rooms.w), edge(ci + 1, au, rooms.w));
            let rx = x0 as f32 + fu * (x1 - x0) as f32;
            let ry = y0 as f32 + fv * (y1 - y0) as f32;
            let room = rooms.sample(rx, ry, [x0, x1, y0, y1], false);
            rgb.extend_from_slice(&mix(win, room, win[3] / 255.0));
        }
    }
    rgb_png(&rgb, w, h)
}

/// The day texture of a parallax window: its rooms (from the
/// behind-window texture `behind`, laid out by `layout`) seen through the
/// window texture `window`, `window.rgb x a + room.rgb x (1 - a)` with `a`
/// the window texture's alpha, and opaque (RGB). MSFS takes the window
/// texture's alpha as how much the window covers the rooms, not as a
/// cut-out: EDDF's 81 masked parallax windows have alpha 0.30 under the 0.5
/// cutoff, and came out as holes when it cut them. Source RGB is preserved;
/// the material's glTF base colour factor is not baked into either image.
/// Sized as [`lay_out`] says.
pub fn compose(
    window: &[u8],
    behind: &[u8],
    layout: RoomLayout,
    max_side: u32,
) -> Result<Converted, TextureError> {
    compose_with_window_factor(window, behind, layout, [255; 3], max_side)
}

/// Compose a parallax window with a material RGB factor applied only to the
/// window's own texels. The behind-window room atlas is deliberately left
/// untouched. This is required because the composite replaces the original
/// window shader; it is not the removed general-purpose textured-image tint.
pub fn compose_with_window_factor(
    window: &[u8],
    behind: &[u8],
    layout: RoomLayout,
    window_factor: [u8; 3],
    max_side: u32,
) -> Result<Converted, TextureError> {
    lay_out(window, behind, layout, max_side, |win, room, a| {
        [0, 1, 2].map(|k| {
            let window_rgb = win[k] * window_factor[k] as f32 / 255.0;
            (window_rgb * a + room[k] * (1.0 - a)).round().clamp(0.0, 255.0) as u8
        })
    })
}

#[cfg(test)]
mod window_factor_tests {
    use super::*;

    #[test]
    fn window_factor_changes_window_texels_but_not_room_atlas_texels() {
        let rgba = |pixels: &[[u8; 4]]| {
            let image = image::RgbaImage::from_raw(2, 2, pixels.concat()).unwrap();
            let mut out = Vec::new();
            image.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
            out
        };
        let clear = [90, 90, 90, 0];
        let frame = [40, 50, 60, 255];
        let window = rgba(&[clear, frame, frame, clear]);
        let room = rgba(&[[255, 0, 0, 255], [0, 0, 255, 255], [0, 255, 0, 255], [255; 4]]);
        let layout = RoomLayout::new([1.0, 1.0], [1.0, 1.0]);
        let out = compose_with_window_factor(&window, &room, layout, [130; 3], 64).unwrap();
        let image = image::load_from_memory(&out.bytes).unwrap().to_rgba8();
        let pixels: Vec<[u8; 4]> = image.as_raw().chunks_exact(4).map(|p| [p[0], p[1], p[2], p[3]]).collect();
        assert_eq!(pixels, [[255, 0, 0, 255], [20, 25, 31, 255], [20, 25, 31, 255], [255; 4]]);
    }
}

/// The night texture of a parallax window from the material's own night
/// texture `lit`, the room texture's night twin: its rooms laid out by
/// `layout` as [`compose`] lays the day rooms, seen through the window,
/// `room.rgb x (1 - a)`, black where the window texture is opaque. RGB.
///
/// `night` is the night brightness and the material's emissive factor (an
/// 8-bit colour) when the night texture is drawn other than as it is
/// (the factor is not 1, or `super::night_dim_scale` says it is dimmed to
/// X-Plane's level): its texels are then made by [`night_lit_png`] itself,
/// at that factor and at `max_side` as the plain night texture is (so
/// whether it is dimmed, and how, is decided exactly as there), before they
/// are laid out, so the rooms glow as the dimmed night texture does on the
/// windows whose rooms lie as it does. One facade must not mix two night
/// looks. The rooms' lit copy is dimmed like any scenery night texture, and
/// Heathrow's rooms now come out dimmed (75 / 19 in the test) rather than cut
/// (INI_PARALLAX_ROOMS_EMIS goes out dimmed, as `_litffffff`). A texture that needs neither is laid
/// out as it is, as `night_lit_png` keeps it.
pub fn compose_lit(
    window: &[u8],
    lit: &[u8],
    layout: RoomLayout,
    night: Option<(f64, [u8; 3])>,
    max_side: u32,
) -> Result<Converted, TextureError> {
    let dimmed = match night {
        Some((brightness, factor)) => Some(night_lit_png(lit, max_side, brightness, factor)?.0.bytes),
        None => None,
    };
    lay_out(window, dimmed.as_deref().unwrap_or(lit), layout, max_side, |_, room, a| {
        [0, 1, 2].map(|k| (room[k] * (1.0 - a)).round().clamp(0.0, 255.0) as u8)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A PNG of `w` x `h` texels, top row first.
    fn png(w: u32, h: u32, texels: &[[u8; 4]]) -> Vec<u8> {
        let img = image::RgbaImage::from_raw(w, h, texels.concat()).unwrap();
        let mut out = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
        out
    }

    /// A written texture as its size and RGBA8 texels.
    fn texels(c: &Converted) -> (u32, u32, Vec<[u8; 4]>) {
        let img = image::load_from_memory(&c.bytes).unwrap().to_rgba8();
        let (w, h) = img.dimensions();
        (w, h, img.into_raw().chunks_exact(4).map(|p| [p[0], p[1], p[2], p[3]]).collect())
    }

    const RED: [u8; 4] = [255, 0, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];
    const GREEN: [u8; 4] = [0, 255, 0, 255];
    const WHITE: [u8; 4] = [255; 4];
    /// A clear window texel: any colour, alpha 0.
    const CLEAR: [u8; 4] = [90, 90, 90, 0];

    #[test]
    fn room_layouts_round_to_whole_rooms() {
        // EDDF's office windows: rooms a quarter UV unit, a 4 x 4 atlas.
        let office = RoomLayout::new([0.25, 0.25], [4.0, 4.0]);
        assert_eq!(office, RoomLayout { per_uv: [4, 4], atlas: [4, 4] });
        assert!(office.is_identity());
        assert_eq!(office.label(), "4x4n4");
        // 0.7 is 1.43 rooms a UV unit: one; 0.44 is 2.27: two.
        let off_grid = RoomLayout::new([0.7, 0.44], [4.0, 4.0]);
        assert_eq!(off_grid.per_uv, [1, 2]);
        assert!(!off_grid.is_identity());
        // Nonsense stays one room.
        assert_eq!(RoomLayout::new([0.0, f32::NAN], [0.0, 1e9]), RoomLayout { per_uv: [1, 1], atlas: [1, 64] });
    }

    #[test]
    fn rooms_show_through_the_windows_clear_texels() {
        let grey = [100, 120, 140, 255];
        let window = png(2, 2, &[CLEAR, grey, grey, CLEAR]);
        let behind = png(1, 1, &[RED]);
        let one = RoomLayout::new([1.0, 1.0], [1.0, 1.0]);
        let (w, h, out) = texels(&compose(&window, &behind, one, 4096).unwrap());
        assert_eq!((w, h), (2, 2));
        assert_eq!(out, vec![RED, grey, grey, RED], "opaque throughout");
        // Half covered: half window, half room.
        let half = png(1, 1, &[[0, 0, 200, 128]]);
        let (_, _, out) = texels(&compose(&half, &behind, one, 4096).unwrap());
        assert_eq!(out, vec![[127, 0, 100, 255]]);
    }

    #[test]
    fn composite_preserves_the_window_texture_rgb() {
        let window = png(2, 1, &[CLEAR, [200, 200, 200, 255]]);
        let behind = png(1, 1, &[[0, 0, 200, 255]]);
        let one = RoomLayout::new([1.0, 1.0], [1.0, 1.0]);
        let (_, _, out) = texels(&compose(&window, &behind, one, 4096).unwrap());
        assert_eq!(out, vec![[0, 0, 200, 255], [200, 200, 200, 255]]);
    }

    #[test]
    fn rooms_tile_across_the_window() {
        // A 2 x 2 atlas of one-texel rooms: red, blue over green, white.
        let atlas = png(2, 2, &[RED, BLUE, GREEN, WHITE]);
        let window = png(4, 2, &[CLEAR; 8]);
        // Rooms a quarter UV unit across and half down: four across a UV
        // unit, cells 0, 1, 0, 1, then the atlas's second row.
        let quarter = RoomLayout::new([0.25, 0.5], [2.0, 2.0]);
        let (w, h, out) = texels(&compose(&window, &atlas, quarter, 4096).unwrap());
        assert_eq!((w, h), (4, 2));
        assert_eq!(out, vec![RED, BLUE, RED, BLUE, GREEN, WHITE, GREEN, WHITE]);
        // Half a UV unit each way: the atlas once, each room two texels wide.
        let half = RoomLayout::new([0.5, 0.5], [2.0, 2.0]);
        let (_, _, out) = texels(&compose(&window, &atlas, half, 4096).unwrap());
        assert_eq!(out, vec![RED, RED, BLUE, BLUE, GREEN, GREEN, WHITE, WHITE]);
    }

    #[test]
    fn the_composite_keeps_the_room_cells_resolution() {
        // A 4 x 4 atlas of 4 x 2 texel rooms (16 x 8) behind a 4 x 4 pane
        // window (4 x 2 texels): written at the atlas's size, capped.
        let atlas = png(16, 8, &[RED; 128]);
        let window = png(4, 2, &[CLEAR; 8]);
        let office = RoomLayout::new([0.25, 0.25], [4.0, 4.0]);
        let (w, h, _) = texels(&compose(&window, &atlas, office, 4096).unwrap());
        assert_eq!((w, h), (16, 8));
        let (w, h, _) = texels(&compose(&window, &atlas, office, 8).unwrap());
        assert_eq!((w, h), (8, 4));
    }

    #[test]
    fn rooms_glow_at_night_only_where_clear() {
        // The night atlas laid out as the day rooms: cells 0, 1, 0, 1.
        let lit = png(2, 1, &[[250, 200, 100, 255], [50, 60, 70, 255]]);
        let window = png(4, 1, &[CLEAR, CLEAR, [10, 10, 10, 255], [10, 10, 10, 128]]);
        let layout = RoomLayout::new([0.25, 1.0], [2.0, 1.0]);
        let (w, h, out) = texels(&compose_lit(&window, &lit, layout, None, 4096).unwrap());
        assert_eq!((w, h), (4, 1));
        assert_eq!(out, vec![[250, 200, 100, 255], [50, 60, 70, 255], [0, 0, 0, 255], [25, 30, 35, 255]]);
    }

    /// An 8 x 8 night texture, grey: 26 texels black, 32 dim (50) and 6
    /// bright (200). It lights 59 % of its surface, more than X-Plane's
    /// share, and its mean (43.75) is over X-Plane's, so it is dimmed.
    fn over_lit_night() -> Vec<u8> {
        let grey = |v: u8| [v, v, v, 255];
        let texels: Vec<[u8; 4]> = (0..64).map(|i| grey(if i < 26 { 0 } else if i < 58 { 50 } else { 200 })).collect();
        png(8, 8, &texels)
    }

    #[test]
    fn dimmed_night_rooms_glow_as_the_dimmed_night_texture() {
        let lit = over_lit_night();
        assert!(super::super::night_dim_scale(&lit, [255; 3], super::super::NIGHT_BRIGHTNESS_FACTOR).unwrap().is_some());
        let window = png(8, 8, &[CLEAR; 64]);
        let one = RoomLayout::new([1.0, 1.0], [1.0, 1.0]);
        let factor = super::super::NIGHT_BRIGHTNESS_FACTOR;
        // Dimmed: exactly what the night texture is written as on its own,
        // every texel by the one scalar 16.38 / 43.75 (50 -> 19, 200 -> 75).
        let (_, _, out) = texels(&compose_lit(&window, &lit, one, Some((factor, [255; 3])), 4096).unwrap());
        let (dimmed, dim) = night_lit_png(&lit, 4096, factor, [255; 3]).unwrap();
        assert!(dim.is_some());
        assert_eq!(out, texels(&dimmed).2);
        assert_eq!((out[0], out[30], out[63]), ([0, 0, 0, 255], [19, 19, 19, 255], [75, 75, 75, 255]));
        // Not asked: the texture as it is.
        let (_, _, out) = texels(&compose_lit(&window, &lit, one, None, 4096).unwrap());
        assert_eq!((out[0], out[30], out[63]), ([0, 0, 0, 255], [50, 50, 50, 255], [200, 200, 200, 255]));
        // The material's emissive factor goes through the same function: a
        // sign lit all over at 200 times 128/255 is 100.
        let sign = png(8, 8, &[[200, 200, 200, 255]; 64]);
        let (_, _, out) = texels(&compose_lit(&window, &sign, one, Some((factor, [128; 3])), 4096).unwrap());
        assert!(out.iter().all(|&p| p == [100, 100, 100, 255]), "{:?}", out[0]);
        // Asked, but within X-Plane's share and at a factor of 1: as it is.
        let dark = png(8, 8, &[[0, 0, 0, 255]; 64]);
        let (_, _, out) = texels(&compose_lit(&window, &dark, one, Some((factor, [255; 3])), 4096).unwrap());
        assert!(out.iter().all(|&p| p == [0, 0, 0, 255]));
    }

    #[test]
    fn night_twins_are_told_by_their_size() {
        let a = png(2, 1, &[RED, BLUE]);
        assert!(same_size(&a, &png(2, 1, &[GREEN, WHITE])));
        assert!(!same_size(&a, &png(1, 2, &[GREEN, WHITE])));
        assert!(!same_size(&a, b"not a texture"));
    }
}
