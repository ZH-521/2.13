//! Key tables of the parts MSFS moves by itself.
//!
//! From one node's keys, already taken relative to its rest pose, to the
//! motion X-Plane is given: one fixed axis, angles unwrapped, tables thinned,
//! and the length of the loop; or no motion when the keys do not fit.

/// A rotation channel that turns less than this from its first key, in
/// degrees, is constant.
pub const STILL_DEG: f64 = 0.05;
/// A translation channel that moves less than this from its first key, in
/// the channel's own units, is constant.
pub const STILL_M: f64 = 0.001;
/// A scale channel that changes less than this from its first key is constant.
pub const STILL_SCALE: f64 = 0.001;
/// The most, in degrees, a key may turn off the one axis of its table.
pub const AXIS_DEG: f64 = 0.1;
/// Two neighbouring rotation keys this far apart, in degrees, give no
/// direction: the turn could run either way.
pub const STEP_MAX_DEG: f64 = 170.0;
/// How far, in degrees, a thinned turn may stray from the keys dropped.
pub const THIN_DEG: f32 = 0.25;
/// How far, in model metres, a thinned slide may stray from the keys dropped.
pub const THIN_M: f32 = 0.005;
/// The longest table written: 28 keys is the longest in Laminar's own
/// objects (`TUG_660.obj`); longer ones are untested in X-Plane.
pub const MAX_KEYS: usize = 28;

/// Seconds closer than this are one time.
const SAME_S: f32 = 1e-4;

fn unit(q: [f64; 4]) -> [f64; 4] {
    let n = q.iter().map(|c| c * c).sum::<f64>().sqrt();
    if n > 1e-12 && n.is_finite() {
        q.map(|c| c / n)
    } else {
        [0.0, 0.0, 0.0, 1.0]
    }
}

/// The angle of a unit quaternion's rotation, in degrees from 0 to 180.
fn angle_deg(q: [f64; 4]) -> f64 {
    let v = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2]).sqrt();
    2.0 * v.atan2(q[3].abs()).to_degrees()
}

/// An angle in degrees brought into (-180, 180].
fn wrap_deg(a: f64) -> f64 {
    a - 360.0 * ((a - 180.0) / 360.0).ceil()
}

/// A unit axis and the (seconds, degrees) keys of a turn about it.
pub type AxisTurn = ([f64; 3], Vec<(f32, f32)>);

/// Unit axis and unwrapped degrees of rotation keys `(seconds, quaternion x y z w)`,
/// each already relative to the rest pose. `None` when the keys are not turns
/// about one fixed axis or two neighbours are STEP_MAX_DEG or more apart.
///
/// `q` and `-q` are one rotation. The axis is that of the key turned
/// furthest; each key's angle is its signed turn about it (its twist), and
/// what is left (its swing) may be at most [`AXIS_DEG`]. The first angle is
/// in (-180, 180], and each next one the one within 180 degrees of the key
/// before, so angles run past 360 on a turn that goes on.
pub fn one_axis(keys: &[(f32, [f64; 4])]) -> Option<AxisTurn> {
    let qs: Vec<[f64; 4]> = keys.iter().map(|k| unit(k.1)).collect();
    let mut furthest: Option<([f64; 4], f64)> = None;
    for &q in &qs {
        let a = angle_deg(q);
        if a > furthest.map_or(STILL_DEG, |f| f.1) {
            furthest = Some((q, a));
        }
    }
    let Some((q, _)) = furthest else {
        return Some(([0.0, 1.0, 0.0], Vec::new()));
    };
    let sign = if q[3] < 0.0 { -1.0 } else { 1.0 };
    let v = [q[0] * sign, q[1] * sign, q[2] * sign];
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    let u = v.map(|c| c / len);
    let mut table = Vec::with_capacity(keys.len());
    let mut prev: Option<f64> = None;
    for (k, q) in keys.iter().zip(&qs) {
        let along = q[0] * u[0] + q[1] * u[1] + q[2] * u[2];
        let off = [q[0] - along * u[0], q[1] - along * u[1], q[2] - along * u[2]];
        let off = (off[0] * off[0] + off[1] * off[1] + off[2] * off[2]).sqrt();
        let swing = 2.0 * off.atan2((along * along + q[3] * q[3]).sqrt()).to_degrees();
        if swing > AXIS_DEG {
            return None;
        }
        let twist = 2.0 * along.atan2(q[3]).to_degrees();
        let a = match prev {
            None => wrap_deg(twist),
            Some(p) => twist + 360.0 * ((p - twist) / 360.0).round(),
        };
        if prev.is_some_and(|p| (a - p).abs() >= STEP_MAX_DEG) {
            return None;
        }
        table.push((k.0, a as f32));
        prev = Some(a);
    }
    // A key turned half way round gives its axis either way; the axis is
    // taken the way the table runs, so the angles mostly rise.
    let (first, last) = (table[0].1, table[table.len() - 1].1);
    let widest = table.iter().map(|k| k.1).fold(0.0f32, |w, a| if a.abs() > w.abs() { a } else { w });
    if last < first || (last == first && widest < 0.0) {
        for k in &mut table {
            k.1 = -k.1 + 0.0;
        }
        return Some((u.map(|c| -c + 0.0), table));
    }
    Some((u, table))
}

/// Keep the first key; from the last key kept, reach as far as every key in
/// between lies within the line to it (`fits`); keep that key, and so on.
/// The last key is always kept.
fn thin<T: Copy>(keys: &[(f32, T)], fits: impl Fn(&T, &T, f32, &T) -> bool) -> Vec<(f32, T)> {
    let Some(&first) = keys.first() else {
        return Vec::new();
    };
    let mut out = vec![first];
    let mut i = 0;
    while i + 1 < keys.len() {
        let mut j = i + 1;
        while j + 1 < keys.len() {
            let (a, b) = (keys[i], keys[j + 1]);
            let span = b.0 - a.0;
            let on_line = keys[i + 1..=j].iter().all(|k| {
                let f = if span > 0.0 { (k.0 - a.0) / span } else { 0.0 };
                fits(&a.1, &b.1, f, &k.1)
            });
            if !on_line {
                break;
            }
            j += 1;
        }
        out.push(keys[j]);
        i = j;
    }
    out
}

/// Drop keys greedily while linear interpolation stays within `tol_deg` of
/// every original key.
pub fn thin_turn(keys: &[(f32, f32)], tol_deg: f32) -> Vec<(f32, f32)> {
    thin(keys, |a, b, f, k| (a + (b - a) * f - k).abs() <= tol_deg)
}

/// Drop keys greedily while linear interpolation stays within `tol_m` (the
/// straight distance) of every original key.
pub fn thin_slide(keys: &[(f32, [f32; 3])], tol_m: f32) -> Vec<(f32, [f32; 3])> {
    thin(keys, |a, b, f, k| distance(std::array::from_fn(|c| a[c] + (b[c] - a[c]) * f), *k) <= tol_m)
}

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

/// How far apart two angles are as poses, in degrees: whole turns do not count.
fn pose_gap_deg(a: f32, b: f32) -> f32 {
    wrap_deg(f64::from(a) - f64::from(b)).abs() as f32
}

/// Where a table goes one `step` past its last key, along its last pair.
fn past_end<T: Copy>(table: &[(f32, T)], step: f32, along: impl Fn(&T, &T, f32) -> T) -> Option<T> {
    let [.., (t0, v0), (t1, v1)] = table else {
        return None;
    };
    let dt = t1 - t0;
    Some(if dt > 0.0 { along(v0, v1, 1.0 + step / dt) } else { *v1 })
}

/// Shift times to start at 0 and settle the loop: its length, and a closing key
/// when the loop is open. `turn` and `slide` share one clock; either may be empty.
/// `None` when both are empty.
///
/// The loop is the last time after the shift, the time MSFS plays to before
/// it starts the clip again. It is open when the last pose differs from the
/// first and one more key step, at the median step and the last pair's rate,
/// lands on the first pose (a turn on it plus whole turns): Heathrow's ground
/// radar keys 79 frames from one frame in, so its loop is one frame longer
/// and ends on a closing key at the first pose (the turn a whole turn on, so
/// the table keeps turning one way). In every other case X-Plane's wrap
/// jumps from the last key to the first, as MSFS does at the end of a clip.
///
/// The two tables are expected to span the same times: the reader holds the
/// channels of one animation out to its span, and leaves a model still when
/// its animations span different times.
pub fn settle_loop(turn: &mut Vec<(f32, f32)>, slide: &mut Vec<(f32, [f32; 3])>) -> Option<f32> {
    let start = match (turn.first(), slide.first()) {
        (None, None) => return None,
        (Some(a), None) => a.0,
        (None, Some(b)) => b.0,
        (Some(a), Some(b)) => a.0.min(b.0),
    };
    for k in turn.iter_mut() {
        k.0 -= start;
    }
    for k in slide.iter_mut() {
        k.0 -= start;
    }
    let mut end = turn.last().map_or(0.0f32, |k| k.0).max(slide.last().map_or(0.0, |k| k.0));

    let mut steps: Vec<f32> = turn
        .windows(2)
        .map(|w| w[1].0 - w[0].0)
        .chain(slide.windows(2).map(|w| w[1].0 - w[0].0))
        .filter(|&s| s > SAME_S)
        .collect();
    steps.sort_by(f32::total_cmp);
    let Some(&step) = steps.get(steps.len() / 2) else {
        return Some(end);
    };
    let turn_past = past_end(turn, step, |a, b, f| a + (b - a) * f);
    let slide_past = past_end(slide, step, |a, b, f| std::array::from_fn(|c| a[c] + (b[c] - a[c]) * f));
    let (turn_ends, slide_ends) = (
        turn.first().zip(turn.last()).map(|(a, b)| (a.1, b.1)),
        slide.first().zip(slide.last()).map(|(a, b)| (a.1, b.1)),
    );
    let moved = turn_ends.is_some_and(|(a, b)| pose_gap_deg(a, b) > THIN_DEG)
        || slide_ends.is_some_and(|(a, b)| distance(a, b) > THIN_M);
    let turn_lands = match (turn_ends, turn_past) {
        (Some((first, _)), Some(past)) => pose_gap_deg(past, first) <= THIN_DEG,
        _ => true,
    };
    let slide_lands = match (slide_ends, slide_past) {
        (Some((first, _)), Some(past)) => distance(past, first) <= THIN_M,
        _ => true,
    };
    if moved && turn_lands && slide_lands {
        let close = end + step;
        if let (Some((first, last)), Some(past)) = (turn_ends, turn_past) {
            if pose_gap_deg(first, last) > THIN_DEG || (past - last).abs() > THIN_DEG {
                // The first pose, the whole turns the table has run on.
                let turns = ((past - first) / 360.0).round();
                turn.push((close, first + 360.0 * turns));
            }
        }
        if let (Some((first, last)), Some(past)) = (slide_ends, slide_past) {
            // Also when it ends near its start still moving: past its last
            // key X-Plane carries on along the last pair.
            if distance(first, last) > THIN_M || distance(past, last) > THIN_M {
                slide.push((close, first));
            }
        }
        end = close;
    }
    Some(end)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A turn of `deg` degrees about the unit axis `u`, as x y z w.
    fn about(u: [f64; 3], deg: f64) -> [f64; 4] {
        let h = (deg / 2.0).to_radians();
        [u[0] * h.sin(), u[1] * h.sin(), u[2] * h.sin(), h.cos()]
    }

    fn mul(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
        [
            a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
            a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
            a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
            a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
        ]
    }

    const H: f64 = std::f64::consts::FRAC_1_SQRT_2;

    fn whole_turn(sign: f64) -> Vec<(f32, [f64; 4])> {
        let q = [[0.0, 0.0, 0.0, 1.0], [0.0, H, 0.0, H], [0.0, 1.0, 0.0, 0.0], [0.0, H, 0.0, -H], [0.0, 0.0, 0.0, -1.0]];
        q.iter().enumerate().map(|(i, q)| (i as f32, [q[0], q[1] * sign, q[2], q[3]])).collect()
    }

    fn angles(table: &[(f32, f32)]) -> Vec<f32> {
        table.iter().map(|k| k.1).collect()
    }

    fn times(table: &[(f32, f32)]) -> Vec<f32> {
        table.iter().map(|k| k.0).collect()
    }

    fn near(a: &[f32], b: &[f32], tol: f32) -> bool {
        a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x - y).abs() <= tol)
    }

    #[test]
    fn a_whole_turn_given_with_a_sign_flip_is_one_axis() {
        let (axis, table) = one_axis(&whole_turn(1.0)).unwrap();
        assert!((0..3).all(|k| (axis[k] - [0.0, 1.0, 0.0][k]).abs() < 1e-6), "{axis:?}");
        assert!(near(&angles(&table), &[0.0, 90.0, 180.0, 270.0, 360.0], 1e-3), "{table:?}");
    }

    #[test]
    fn a_turn_the_other_way_runs_negative() {
        let (axis, table) = one_axis(&whole_turn(-1.0)).unwrap();
        assert!((axis[1] as f32 * table[4].1 + 360.0).abs() < 1e-3, "{axis:?} {table:?}");
        assert!(axis[0].abs() < 1e-6 && axis[2].abs() < 1e-6, "{axis:?}");
    }

    #[test]
    fn a_half_turn_key_does_not_decide_the_direction() {
        // f32 keys write the half turn with a w a hair below zero, which
        // names the axis the other way.
        let mut keys = whole_turn(1.0);
        keys[2].1 = [0.0, 1.0, 0.0, -4.4e-8];
        let (axis, table) = one_axis(&keys).unwrap();
        assert!((axis[1] - 1.0).abs() < 1e-6, "{axis:?}");
        assert!(near(&angles(&table), &[0.0, 90.0, 180.0, 270.0, 360.0], 1e-3), "{table:?}");
    }

    #[test]
    fn two_axes_are_not_one_axis() {
        let keys = [(0.0, [0.0, 0.0, 0.0, 1.0]), (1.0, about([1.0, 0.0, 0.0], 90.0)), (2.0, about([0.0, 1.0, 0.0], 90.0))];
        assert_eq!(one_axis(&keys), None);
    }

    #[test]
    fn a_wobble_under_a_tenth_of_a_degree_passes() {
        let wobbled = mul(about([0.0, 1.0, 0.0], 90.0), about([1.0, 0.0, 0.0], 0.05));
        let keys = [(0.0, [0.0, 0.0, 0.0, 1.0]), (1.0, about([0.0, 1.0, 0.0], 90.0)), (2.0, wobbled)];
        let (_, table) = one_axis(&keys).expect("one axis");
        assert!((table[2].1 - 90.0).abs() < 0.1, "{table:?}");
    }

    #[test]
    fn a_step_of_170_degrees_has_no_direction() {
        let keys = [(0.0, [0.0, 0.0, 0.0, 1.0]), (1.0, about([0.0, 1.0, 0.0], 175.0))];
        assert_eq!(one_axis(&keys), None);
    }

    #[test]
    fn keys_that_never_turn_give_an_empty_table() {
        let keys = [(0.0, [0.0, 0.0, 0.0, 1.0]); 3];
        let (axis, table) = one_axis(&keys).unwrap();
        assert!(table.is_empty());
        assert_eq!(axis, [0.0, 1.0, 0.0]);
    }

    /// Heathrow's tower radar: 111 keys, 0 to 359 degrees over 4.5833 s.
    fn a_degree_short() -> Vec<(f32, f32)> {
        (0..111).map(|i| (i as f32 * 4.5833 / 110.0, i as f32 * 359.0 / 110.0)).collect()
    }

    #[test]
    fn a_steady_turn_thins_to_two_keys() {
        let table = thin_turn(&a_degree_short(), THIN_DEG);
        assert!(near(&times(&table), &[0.0, 4.5833], 1e-4), "{table:?}");
        assert!(near(&angles(&table), &[0.0, 359.0], 1e-3), "{table:?}");
    }

    #[test]
    fn an_uneven_turn_keeps_the_keys_it_needs() {
        let keys = [(0.0, 0.0), (1.0, 10.0), (2.0, 20.0), (3.0, 60.0), (4.0, 100.0)];
        assert_eq!(times(&thin_turn(&keys, THIN_DEG)), vec![0.0, 2.0, 4.0]);
    }

    /// Dubai's wig-wag lens: held for a second, then over one frame 2 cm on.
    fn hold_then_jump() -> Vec<(f32, [f32; 3])> {
        (0..=60)
            .map(|i| (i as f32 / 30.0, [0.0, 0.0, if i < 30 { 0.0895 } else { 0.0687 }]))
            .collect()
    }

    #[test]
    fn a_hold_then_jump_slide_keeps_four_keys() {
        let table = thin_slide(&hold_then_jump(), THIN_M);
        let t: Vec<f32> = table.iter().map(|k| k.0).collect();
        assert!(near(&t, &[0.0, 29.0 / 30.0, 1.0, 2.0], 1e-6), "{table:?}");
    }

    #[test]
    fn a_closed_loop_is_last_minus_first() {
        // Zvartnots' air conditioner fan: 30 keys a 24th of a second apart
        // from 0.0417 s, one whole turn back.
        let mut turn: Vec<(f32, f32)> = (1..=30).map(|k| (k as f32 / 24.0, -360.0 * (k - 1) as f32 / 29.0)).collect();
        let mut slide = Vec::new();
        let l = settle_loop(&mut turn, &mut slide).unwrap();
        assert!((l - 1.2083).abs() < 1e-3, "{l}");
        assert_eq!(turn.len(), 30, "no key added");
        assert_eq!(turn[0].0, 0.0);
        assert!((turn[29].0 - l).abs() < 1e-6);
    }

    #[test]
    fn an_open_loop_gets_a_closing_key() {
        let mut turn = vec![(0.25, 90.0), (0.5, 180.0), (0.75, 270.0), (1.0, 360.0)];
        let l = settle_loop(&mut turn, &mut Vec::new()).unwrap();
        assert!(near(&times(&turn), &[0.0, 0.25, 0.5, 0.75, 1.0], 1e-6), "{turn:?}");
        assert!(near(&angles(&turn), &[90.0, 180.0, 270.0, 360.0, 450.0], 1e-4), "{turn:?}");
        assert!((l - 1.0).abs() < 1e-6, "{l}");
    }

    #[test]
    fn a_loop_that_jumps_at_its_end_is_left_alone() {
        let mut slide = hold_then_jump();
        let l = settle_loop(&mut Vec::new(), &mut slide).unwrap();
        assert!((l - 2.0).abs() < 1e-6, "{l}");
        assert_eq!(slide.len(), 61);
    }

    #[test]
    fn a_turn_a_degree_short_is_not_open() {
        let mut turn = a_degree_short();
        let l = settle_loop(&mut turn, &mut Vec::new()).unwrap();
        assert_eq!(turn.len(), 111, "no key added");
        assert!((l - 4.5833).abs() < 1e-4, "{l}");
    }

    #[test]
    fn a_rest_pose_at_the_last_key_starts_off_zero() {
        // Heathrow's ground radar: 79 keys a frame apart from one frame in,
        // the last of them the rest pose, a whole turn in 79 steps counting
        // the one from the last key back to the first.
        let step = 360.0 / 79.0;
        let keys: Vec<(f32, [f64; 4])> = (1..=79)
            .map(|k| (k as f32 / 30.0, about([0.0, -1.0, 0.0], step * k as f64)))
            .collect();
        let (axis, mut turn) = one_axis(&keys).unwrap();
        let first = turn[0].1 * axis[1] as f32;
        assert!((first.abs() - step as f32).abs() < 1e-3, "{turn:?}");
        let l = settle_loop(&mut turn, &mut Vec::new()).unwrap();
        assert!((l - 79.0 / 30.0).abs() < 1e-4, "one frame longer: {l}");
        let (a, z) = (turn[0], turn[turn.len() - 1]);
        assert_eq!(turn.len(), 80, "a closing key");
        assert!(((z.1 - a.1).abs() - 360.0).abs() < 1e-3, "a whole turn on: {a:?} {z:?}");
    }

    #[test]
    fn no_tables_have_no_loop() {
        assert_eq!(settle_loop(&mut Vec::new(), &mut Vec::new()), None);
    }

    #[test]
    fn an_open_loop_closes_a_slide_that_ends_near_its_start_still_moving() {
        // The turn makes the loop open. The slide ends 1 mm from its start
        // but still moving 5.5 mm a step: past its last key X-Plane would
        // carry on along that pair, so it closes on its first place too.
        let mut turn = vec![(0.0, 90.0), (0.25, 180.0), (0.5, 270.0), (0.75, 360.0)];
        let mut slide = vec![(0.0, [0.0; 3]), (0.25, [0.05, 0.0, 0.0]), (0.5, [0.0065, 0.0, 0.0]), (0.75, [0.001, 0.0, 0.0])];
        let l = settle_loop(&mut turn, &mut slide).unwrap();
        assert!((l - 1.0).abs() < 1e-6, "{l}");
        assert_eq!(turn.len(), 5, "{turn:?}");
        assert_eq!(slide.len(), 5, "{slide:?}");
        assert_eq!(slide[4], (1.0, [0.0; 3]));
    }
}
