//! Fast O(W*H) separable Gaussian blur (3-pass W3C SVG box approximation +
//! 3-tap small-sigma fallback), vector geometry helpers, and soft drop-shadow
//! rasterization.

use typst::layout::{Abs, Point};
use typst::visualize::{Curve, CurveItem};

/// Cubic Bezier control-point factor for a 90-degree circular/elliptical arc:
/// `4 * (sqrt(2) - 1) / 3`.
const KAPPA_F32: f32 = 0.55228475;
const KAPPA_F64: f64 = 0.55228475;

/// Computes the 3 box-blur radii approximating a Gaussian with standard
/// deviation `sigma` (W3C SVG `feGaussianBlur` / Kutskir 3-pass formula).
fn gauss_box_radii(sigma: f32) -> [usize; 3] {
    let s = sigma.min(100_000.0);
    let w_ideal = ((12.0 * s * s / 3.0) + 1.0).sqrt();
    let mut wl = w_ideal.floor() as i64;
    if wl % 2 == 0 {
        wl -= 1;
    }
    wl = wl.max(1);
    let wu = wl + 2;
    let wl_f = wl as f32;
    let m_ideal =
        (12.0 * s * s - 3.0 * wl_f * wl_f - 12.0 * wl_f - 9.0) / (-4.0 * wl_f - 4.0);
    let m = (m_ideal.round() as i64).clamp(0, 3) as usize;
    let rl = ((wl - 1) / 2) as usize;
    let ru = ((wu - 1) / 2) as usize;
    let mut radii = [ru; 3];
    for r in radii.iter_mut().take(m) {
        *r = rl;
    }
    radii
}

/// 3-pass separable box blur approximating a Gaussian with standard deviation
/// `sigma` on a single-channel alpha mask (`w * h` bytes), zero-padded outside
/// `[0..w, 0..h]` so shadows fade smoothly to transparent at the edges.
pub fn blur_alpha_zero_pad(alpha: &mut [u8], w: usize, h: usize, sigma: f32) {
    let Some(len) = w.checked_mul(h) else { return };
    if w == 0 || h == 0 || alpha.len() < len || !sigma.is_finite() || sigma <= 1e-3 {
        return;
    }

    let mut buf_a: Vec<f32> = alpha[..len].iter().map(|&v| v as f32).collect();
    let mut buf_b: Vec<f32> = vec![0.0; len];

    let radii = gauss_box_radii(sigma);
    if sigma < 0.4 || radii.iter().all(|&r| r == 0) {
        let k = (0.5 * sigma * sigma).min(0.25);
        blur_alpha_3tap_h_zero(&buf_a, &mut buf_b, w, h, k);
        blur_alpha_3tap_v_zero(&buf_b, &mut buf_a, w, h, k);
    } else {
        let mut col_acc = vec![0.0f64; w];
        for r in radii {
            if r == 0 {
                continue;
            }
            box_alpha_h_zero(&buf_a, &mut buf_b, w, h, r);
            box_alpha_v_zero(&buf_b, &mut buf_a, &mut col_acc, w, h, r);
        }
    }

    for (dst, &src) in alpha[..len].iter_mut().zip(buf_a.iter()) {
        *dst = src.round().clamp(0.0, 255.0) as u8;
    }
}

fn blur_alpha_3tap_h_zero(src: &[f32], dst: &mut [f32], w: usize, h: usize, k: f32) {
    let center = 1.0 - 2.0 * k;
    for y in 0..h {
        let srow = &src[y * w..(y + 1) * w];
        let drow = &mut dst[y * w..(y + 1) * w];
        for x in 0..w {
            let left = if x > 0 { srow[x - 1] } else { 0.0 };
            let right = if x + 1 < w { srow[x + 1] } else { 0.0 };
            drow[x] = k * left + center * srow[x] + k * right;
        }
    }
}

fn blur_alpha_3tap_v_zero(src: &[f32], dst: &mut [f32], w: usize, h: usize, k: f32) {
    let center = 1.0 - 2.0 * k;
    for y in 0..h {
        let mid = &src[y * w..(y + 1) * w];
        let drow = &mut dst[y * w..(y + 1) * w];
        let up = if y > 0 { Some(&src[(y - 1) * w..y * w]) } else { None };
        let dn = if y + 1 < h { Some(&src[(y + 1) * w..(y + 2) * w]) } else { None };
        for x in 0..w {
            let u = up.map_or(0.0, |r| r[x]);
            let d = dn.map_or(0.0, |r| r[x]);
            drow[x] = k * u + center * mid[x] + k * d;
        }
    }
}

fn box_alpha_h_zero(src: &[f32], dst: &mut [f32], w: usize, h: usize, r: usize) {
    let inv_d = 1.0 / (2 * r + 1) as f64;
    let init_end = r.min(w - 1);
    for y in 0..h {
        let srow = &src[y * w..(y + 1) * w];
        let drow = &mut dst[y * w..(y + 1) * w];
        let mut acc = 0.0f64;
        for &v in &srow[..=init_end] {
            acc += v as f64;
        }
        drow[0] = (acc * inv_d) as f32;
        for x in 1..w {
            if x > r {
                acc -= srow[x - r - 1] as f64;
            }
            if x + r < w {
                acc += srow[x + r] as f64;
            }
            drow[x] = (acc * inv_d) as f32;
        }
    }
}

fn box_alpha_v_zero(
    src: &[f32],
    dst: &mut [f32],
    acc: &mut [f64],
    w: usize,
    h: usize,
    r: usize,
) {
    let inv_d = 1.0 / (2 * r + 1) as f64;
    let init_end = r.min(h - 1);
    acc.fill(0.0);
    for ky in 0..=init_end {
        let row = &src[ky * w..(ky + 1) * w];
        for (a, &v) in acc.iter_mut().zip(row.iter()) {
            *a += v as f64;
        }
    }
    for (d, &a) in dst[..w].iter_mut().zip(acc.iter()) {
        *d = (a * inv_d) as f32;
    }
    for y in 1..h {
        if y > r {
            let leave = &src[(y - r - 1) * w..(y - r) * w];
            for (a, &v) in acc.iter_mut().zip(leave.iter()) {
                *a -= v as f64;
            }
        }
        if y + r < h {
            let enter = &src[(y + r) * w..(y + r + 1) * w];
            for (a, &v) in acc.iter_mut().zip(enter.iter()) {
                *a += v as f64;
            }
        }
        let drow = &mut dst[y * w..(y + 1) * w];
        for (d, &a) in drow.iter_mut().zip(acc.iter()) {
            *d = (a * inv_d) as f32;
        }
    }
}

/// 3-pass separable box blur approximating a Gaussian with standard deviation
/// `sigma` on premultiplied RGBA bytes (`w * h * 4`), using clamp-to-edge
/// boundary handling so frosted-glass backdrop blurs never bleed dark or
/// transparent fringes near edges.
///
/// For large `sigma` on large buffers, automatically downsamples by 2× or 4×
/// (area-box average), blurs at the reduced scale with variance-matched sigma,
/// and bilinearly upsamples back. Because a Gaussian of `sigma >= 5 px` has
/// negligible high-frequency energy, this matches full-resolution blur while
/// running up to 16× faster and using 16× less temporary memory.
pub fn blur_rgba_premul_clamp(rgba: &mut [u8], w: usize, h: usize, sigma: f32) {
    let Some(len) = w.checked_mul(h).and_then(|n| n.checked_mul(4)) else { return };
    if w == 0 || h == 0 || rgba.len() < len || !sigma.is_finite() || sigma <= 1e-3 {
        return;
    }

    let ds = if sigma >= 16.0 && w >= 128 && h >= 128 {
        4usize
    } else if sigma >= 5.0 && w >= 64 && h >= 64 {
        2usize
    } else {
        1usize
    };

    if ds > 1 {
        let sw = w.div_ceil(ds);
        let sh = h.div_ceil(ds);
        let mut small = downsample_rgba_box(&rgba[..len], w, h, ds, sw, sh);
        let box_var = ((ds * ds - 1) as f32) / 12.0;
        let sigma_small = (sigma * sigma - box_var).max(0.0).sqrt() / (ds as f32);
        blur_rgba_premul_clamp_direct(&mut small, sw, sh, sigma_small);
        upsample_rgba_bilinear(&small, sw, sh, &mut rgba[..len], w, h, ds);
        return;
    }

    blur_rgba_premul_clamp_direct(&mut rgba[..len], w, h, sigma);
}

/// The mean of every `ds` by `ds` pixels, or of as many as the last row and column have.
fn downsample_rgba_box(src: &[u8], w: usize, h: usize, ds: usize, sw: usize, sh: usize) -> Vec<u8> {
    let mut dst = vec![0u8; sw * sh * 4];
    let mut columns = vec![0u16; w * 4];
    for (sy, small) in dst.chunks_exact_mut(sw * 4).enumerate() {
        let tall = ds.min(h - sy * ds);
        columns.fill(0);
        for row in src[sy * ds * w * 4..].chunks_exact(w * 4).take(tall) {
            for (sum, &v) in columns.iter_mut().zip(row) {
                *sum += v as u16;
            }
        }
        for (px, cells) in small.as_chunks_mut::<4>().0.iter_mut().zip(columns.as_chunks::<4>().0.chunks(ds)) {
            let count = (tall * cells.len()) as u32;
            let mut sum = [count / 2; 4];
            for cell in cells {
                for (sum, &v) in sum.iter_mut().zip(cell) {
                    *sum += v as u32;
                }
            }
            let [r, g, b, a] = match count {
                16 => sum.map(|v| (v >> 4) as u8),
                4 => sum.map(|v| (v >> 2) as u8),
                _ => sum.map(|v| (v / count) as u8),
            };
            *px = [r.min(a), g.min(a), b.min(a), a];
        }
    }
    dst
}

/// Spreads a picture made `ds` times smaller, by 2 or 4, back over `w` by `h` pixels, mixing
/// each from the four around it. They have whole eighths of a part in it either way, so
/// that whole numbers hold the sums as they are.
fn upsample_rgba_bilinear(src: &[u8], sw: usize, sh: usize, dst: &mut [u8], w: usize, h: usize, ds: usize) {
    debug_assert!(ds == 2 || ds == 4);
    let stride = sw * 4;
    // The two rows around, in eighths, and the last pixel twice.
    let mut mixed = vec![[0u16; 4]; sw + 1];
    for (y, row) in dst.chunks_exact_mut(w * 4).take(h).enumerate() {
        let eighths = ((2 * y + 1) * 4 / ds).saturating_sub(4).min((sh - 1) * 8);
        let (top, down) = (eighths / 8, (eighths % 8) as u16);
        let above = &src[top * stride..][..stride];
        let below = &src[(top + 1).min(sh - 1) * stride..][..stride];
        for ((mixed, &a), &b) in mixed.as_flattened_mut().iter_mut().zip(above).zip(below) {
            *mixed = a as u16 * (8 - down) + b as u16 * down;
        }
        mixed[sw] = mixed[sw - 1];

        let (first, rest) = row.split_at_mut((ds / 2).min(w) * 4);
        for px in first.as_chunks_mut::<4>().0 {
            *px = mixed[0].map(|v| ((v * 8 + 32) >> 6) as u8);
        }
        if ds == 2 { spread::<2, 8>(&mixed, rest) } else { spread::<4, 16>(&mixed, rest) }
    }
}

/// `DS` pixels, of `BYTES` in all, between each two of `mixed`.
fn spread<const DS: usize, const BYTES: usize>(mixed: &[[u16; 4]], row: &mut [u8]) {
    let between = |left: &[u16; 4], right: &[u16; 4]| -> [u8; BYTES] {
        std::array::from_fn(|i| {
            let part = ((2 * (i / 4) + 1) * 4 / DS) as u16;
            ((left[i % 4] * (8 - part) + right[i % 4] * part + 32) >> 6) as u8
        })
    };
    let (whole, last) = row.as_chunks_mut::<BYTES>();
    for ((out, left), right) in whole.iter_mut().zip(mixed).zip(&mixed[1..]) {
        *out = between(left, right);
    }
    if !last.is_empty() {
        let len = last.len();
        last.copy_from_slice(&between(&mixed[whole.len()], &mixed[whole.len() + 1])[..len]);
    }
}

fn blur_rgba_premul_clamp_direct(rgba: &mut [u8], w: usize, h: usize, sigma: f32) {
    let len = w * h * 4;
    let mut buf_a: Vec<f32> = rgba[..len].iter().map(|&v| v as f32).collect();
    let mut buf_b: Vec<f32> = vec![0.0; len];

    let radii = gauss_box_radii(sigma);
    if sigma < 0.4 || radii.iter().all(|&r| r == 0) {
        let k = (0.5 * sigma * sigma).min(0.25);
        blur_rgba_3tap_h_clamp(&buf_a, &mut buf_b, w, h, k);
        blur_rgba_3tap_v_clamp(&buf_b, &mut buf_a, w, h, k);
    } else {
        let mut col_acc = vec![0.0f64; w * 4];
        for r in radii {
            if r == 0 {
                continue;
            }
            box_rgba_h_clamp(&buf_a, &mut buf_b, w, h, r);
            box_rgba_v_clamp(&buf_b, &mut buf_a, &mut col_acc, w, h, r);
        }
    }

    for (dst, src) in rgba[..len].chunks_exact_mut(4).zip(buf_a.chunks_exact(4)) {
        let a = src[3].round().clamp(0.0, 255.0) as u8;
        dst[0] = (src[0].round().clamp(0.0, 255.0) as u8).min(a);
        dst[1] = (src[1].round().clamp(0.0, 255.0) as u8).min(a);
        dst[2] = (src[2].round().clamp(0.0, 255.0) as u8).min(a);
        dst[3] = a;
    }
}

fn blur_rgba_3tap_h_clamp(src: &[f32], dst: &mut [f32], w: usize, h: usize, k: f32) {
    let center = 1.0 - 2.0 * k;
    let stride = w * 4;
    for y in 0..h {
        let srow = &src[y * stride..(y + 1) * stride];
        let drow = &mut dst[y * stride..(y + 1) * stride];
        for x in 0..w {
            let lo = x.saturating_sub(1) * 4;
            let mo = x * 4;
            let ro = (x + 1).min(w - 1) * 4;
            drow[mo] = k * srow[lo] + center * srow[mo] + k * srow[ro];
            drow[mo + 1] = k * srow[lo + 1] + center * srow[mo + 1] + k * srow[ro + 1];
            drow[mo + 2] = k * srow[lo + 2] + center * srow[mo + 2] + k * srow[ro + 2];
            drow[mo + 3] = k * srow[lo + 3] + center * srow[mo + 3] + k * srow[ro + 3];
        }
    }
}

fn blur_rgba_3tap_v_clamp(src: &[f32], dst: &mut [f32], w: usize, h: usize, k: f32) {
    let center = 1.0 - 2.0 * k;
    let stride = w * 4;
    for y in 0..h {
        let up = &src[y.saturating_sub(1) * stride..(y.saturating_sub(1) + 1) * stride];
        let mid = &src[y * stride..(y + 1) * stride];
        let dn_y = (y + 1).min(h - 1);
        let dn = &src[dn_y * stride..(dn_y + 1) * stride];
        let drow = &mut dst[y * stride..(y + 1) * stride];
        for i in 0..stride {
            drow[i] = k * up[i] + center * mid[i] + k * dn[i];
        }
    }
}

fn box_rgba_h_clamp(src: &[f32], dst: &mut [f32], w: usize, h: usize, r: usize) {
    let inv_d = 1.0 / (2 * r + 1) as f64;
    let stride = w * 4;
    let first_mul = (r + 1) as f64;
    let last_mul = r.saturating_sub(w - 1) as f64;
    let init_end = r.min(w - 1);
    for y in 0..h {
        let srow = &src[y * stride..(y + 1) * stride];
        let drow = &mut dst[y * stride..(y + 1) * stride];
        let mut acc = [
            srow[0] as f64 * first_mul,
            srow[1] as f64 * first_mul,
            srow[2] as f64 * first_mul,
            srow[3] as f64 * first_mul,
        ];
        for kx in 1..=init_end {
            let o = kx * 4;
            acc[0] += srow[o] as f64;
            acc[1] += srow[o + 1] as f64;
            acc[2] += srow[o + 2] as f64;
            acc[3] += srow[o + 3] as f64;
        }
        if last_mul > 0.0 {
            let lo = (w - 1) * 4;
            acc[0] += srow[lo] as f64 * last_mul;
            acc[1] += srow[lo + 1] as f64 * last_mul;
            acc[2] += srow[lo + 2] as f64 * last_mul;
            acc[3] += srow[lo + 3] as f64 * last_mul;
        }
        drow[0] = (acc[0] * inv_d) as f32;
        drow[1] = (acc[1] * inv_d) as f32;
        drow[2] = (acc[2] * inv_d) as f32;
        drow[3] = (acc[3] * inv_d) as f32;
        for x in 1..w {
            let lo = x.saturating_sub(r + 1) * 4;
            let ro = (x + r).min(w - 1) * 4;
            acc[0] += srow[ro] as f64 - srow[lo] as f64;
            acc[1] += srow[ro + 1] as f64 - srow[lo + 1] as f64;
            acc[2] += srow[ro + 2] as f64 - srow[lo + 2] as f64;
            acc[3] += srow[ro + 3] as f64 - srow[lo + 3] as f64;
            let o = x * 4;
            drow[o] = (acc[0] * inv_d) as f32;
            drow[o + 1] = (acc[1] * inv_d) as f32;
            drow[o + 2] = (acc[2] * inv_d) as f32;
            drow[o + 3] = (acc[3] * inv_d) as f32;
        }
    }
}

fn box_rgba_v_clamp(
    src: &[f32],
    dst: &mut [f32],
    acc: &mut [f64],
    w: usize,
    h: usize,
    r: usize,
) {
    let inv_d = 1.0 / (2 * r + 1) as f64;
    let stride = w * 4;
    let first_mul = (r + 1) as f64;
    let last_mul = r.saturating_sub(h - 1) as f64;
    let init_end = r.min(h - 1);

    let r0 = &src[..stride];
    for (a, &v) in acc.iter_mut().zip(r0.iter()) {
        *a = v as f64 * first_mul;
    }
    for ky in 1..=init_end {
        let row = &src[ky * stride..(ky + 1) * stride];
        for (a, &v) in acc.iter_mut().zip(row.iter()) {
            *a += v as f64;
        }
    }
    if last_mul > 0.0 {
        let last_row = &src[(h - 1) * stride..h * stride];
        for (a, &v) in acc.iter_mut().zip(last_row.iter()) {
            *a += v as f64 * last_mul;
        }
    }
    for (d, &a) in dst[..stride].iter_mut().zip(acc.iter()) {
        *d = (a * inv_d) as f32;
    }
    for y in 1..h {
        let ly = y.saturating_sub(r + 1);
        let ey = (y + r).min(h - 1);
        let leave = &src[ly * stride..(ly + 1) * stride];
        let enter = &src[ey * stride..(ey + 1) * stride];
        let drow = &mut dst[y * stride..(y + 1) * stride];
        for i in 0..stride {
            acc[i] += enter[i] as f64 - leave[i] as f64;
            drow[i] = (acc[i] * inv_d) as f32;
        }
    }
}

/// Padding in points around a blurred shadow shape so the Gaussian tail fades
/// completely to zero before the shadow canvas edge.
pub fn shadow_pad_pt(blur_pt: f64) -> f64 {
    let b = if blur_pt.is_finite() { blur_pt.max(0.0) } else { 0.0 };
    (b * 1.6 + 2.0).ceil().max(2.0)
}

/// Shape geometry of a soft drop shadow.
#[derive(Clone, Debug, PartialEq)]
pub enum ShadowShape {
    /// Rounded rectangle with corner radii `[top_left, top_right, bottom_right, bottom_left]` in pt.
    Rect { radii: [f64; 4] },
    /// Axis-aligned ellipse filling the box.
    Ellipse,
    /// Arbitrary SVG path `d`, optionally scaled from `viewbox` (`[x, y, w, h]`).
    Path { d: String, viewbox: Option<[f64; 4]> },
}

/// Complete specification of a lazy soft drop shadow rasterized on demand.
#[derive(Clone, Debug, PartialEq)]
pub struct ShadowSpec {
    pub shape: ShadowShape,
    pub w_pt: f64,
    pub h_pt: f64,
    pub spread_pt: f64,
    pub blur_pt: f64,
    pub pad_pt: f64,
    /// Straight 8-bit sRGB `[r, g, b, a]`.
    pub color: [u8; 4],
    /// Optional local-space `(dx_pt, dy_pt)` shadow offset to knock out the element's
    /// unspread interior (CSS/Figma `box-shadow` behavior for translucent & frosted-glass cards).
    pub knockout: Option<(f64, f64)>,
}

/// Clamps corner radii `[tl, tr, br, bl]` proportionally per the CSS
/// Backgrounds & Borders Level 3 specification so adjacent radii never overlap.
fn clamp_radii_f32(w: f32, h: f32, radii: [f32; 4]) -> [f32; 4] {
    let clean = |r: f32| if r.is_finite() && r > 0.0 { r } else { 0.0 };
    let [tl, tr, br, bl] = radii.map(clean);
    let mut f = 1.0f32;
    if tl + tr > w {
        f = f.min(w / (tl + tr));
    }
    if bl + br > w {
        f = f.min(w / (bl + br));
    }
    if tl + bl > h {
        f = f.min(h / (tl + bl));
    }
    if tr + br > h {
        f = f.min(h / (tr + br));
    }
    [tl * f, tr * f, br * f, bl * f]
}

fn clamp_radii_f64(w: f64, h: f64, radii: [f64; 4]) -> [f64; 4] {
    let clean = |r: f64| if r.is_finite() && r > 0.0 { r } else { 0.0 };
    let [tl, tr, br, bl] = radii.map(clean);
    let mut f = 1.0f64;
    if tl + tr > w {
        f = f.min(w / (tl + tr));
    }
    if bl + br > w {
        f = f.min(w / (bl + br));
    }
    if tl + bl > h {
        f = f.min(h / (tl + bl));
    }
    if tr + br > h {
        f = f.min(h / (tr + br));
    }
    [tl * f, tr * f, br * f, bl * f]
}

/// Builds a `tiny_skia::Path` for a rounded rectangle at `(x, y)` of size
/// `(w, h)` with corner radii `[top_left, top_right, bottom_right, bottom_left]`.
pub fn rounded_rect_skia_path(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radii: [f32; 4],
) -> Option<tiny_skia::Path> {
    if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0
    {
        return None;
    }
    let [tl, tr, br, bl] = clamp_radii_f32(w, h, radii);
    let mut pb = tiny_skia::PathBuilder::new();
    pb.move_to(x + tl, y);
    if tl + tr < w {
        pb.line_to(x + w - tr, y);
    }
    if tr > 0.0 {
        let k = tr * KAPPA_F32;
        pb.cubic_to(x + w - tr + k, y, x + w, y + tr - k, x + w, y + tr);
    }
    if tr + br < h {
        pb.line_to(x + w, y + h - br);
    }
    if br > 0.0 {
        let k = br * KAPPA_F32;
        pb.cubic_to(x + w, y + h - br + k, x + w - br + k, y + h, x + w - br, y + h);
    }
    if bl + br < w {
        pb.line_to(x + bl, y + h);
    }
    if bl > 0.0 {
        let k = bl * KAPPA_F32;
        pb.cubic_to(x + bl - k, y + h, x, y + h - bl + k, x, y + h - bl);
    }
    if tl + bl < h {
        pb.line_to(x, y + tl);
    }
    if tl > 0.0 {
        let k = tl * KAPPA_F32;
        pb.cubic_to(x, y + tl - k, x + tl - k, y, x + tl, y);
    }
    pb.close();
    pb.finish()
}

/// Builds a `tiny_skia::Path` for an axis-aligned ellipse inside `(x, y, w, h)`
/// using 4 cubic Bezier arcs.
pub fn ellipse_skia_path(x: f32, y: f32, w: f32, h: f32) -> Option<tiny_skia::Path> {
    if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0
    {
        return None;
    }
    let rx = w * 0.5;
    let ry = h * 0.5;
    let cx = x + rx;
    let cy = y + ry;
    let kx = rx * KAPPA_F32;
    let ky = ry * KAPPA_F32;

    let mut pb = tiny_skia::PathBuilder::new();
    pb.move_to(cx, y);
    pb.cubic_to(cx + kx, y, x + w, cy - ky, x + w, cy);
    pb.cubic_to(x + w, cy + ky, cx + kx, y + h, cx, y + h);
    pb.cubic_to(cx - kx, y + h, x, cy + ky, x, cy);
    pb.cubic_to(x, cy - ky, cx - kx, y, cx, y);
    pb.close();
    pb.finish()
}

/// Converts a `kurbo::BezPath` directly into a `tiny_skia::Path`.
pub fn bezpath_to_skia_path(bez: &kurbo::BezPath) -> Option<tiny_skia::Path> {
    let mut pb = tiny_skia::PathBuilder::new();
    for el in bez.elements() {
        match *el {
            kurbo::PathEl::MoveTo(p) => pb.move_to(p.x as f32, p.y as f32),
            kurbo::PathEl::LineTo(p) => pb.line_to(p.x as f32, p.y as f32),
            kurbo::PathEl::QuadTo(c, p) => {
                pb.quad_to(c.x as f32, c.y as f32, p.x as f32, p.y as f32);
            }
            kurbo::PathEl::CurveTo(c1, c2, p) => {
                pb.cubic_to(
                    c1.x as f32,
                    c1.y as f32,
                    c2.x as f32,
                    c2.y as f32,
                    p.x as f32,
                    p.y as f32,
                );
            }
            kurbo::PathEl::ClosePath => pb.close(),
        }
    }
    pb.finish()
}

/// Builds a `typst::visualize::Curve` for a rounded rectangle from `(0, 0)` to
/// `(w_pt, h_pt)` with corner radii `[top_left, top_right, bottom_right, bottom_left]` in pt.
pub fn rounded_rect_typst_curve(w_pt: f64, h_pt: f64, radii: [f64; 4]) -> Curve {
    let mut curve = Curve::new();
    if !w_pt.is_finite() || !h_pt.is_finite() || w_pt <= 0.0 || h_pt <= 0.0 {
        return curve;
    }
    let pt = |x: f64, y: f64| Point::new(Abs::pt(x), Abs::pt(y));
    let [tl, tr, br, bl] = clamp_radii_f64(w_pt, h_pt, radii);
    curve.move_(pt(tl, 0.0));
    if tl + tr < w_pt {
        curve.line(pt(w_pt - tr, 0.0));
    }
    if tr > 0.0 {
        let k = tr * KAPPA_F64;
        curve.cubic(pt(w_pt - tr + k, 0.0), pt(w_pt, tr - k), pt(w_pt, tr));
    }
    if tr + br < h_pt {
        curve.line(pt(w_pt, h_pt - br));
    }
    if br > 0.0 {
        let k = br * KAPPA_F64;
        curve.cubic(pt(w_pt, h_pt - br + k), pt(w_pt - br + k, h_pt), pt(w_pt - br, h_pt));
    }
    if bl + br < w_pt {
        curve.line(pt(bl, h_pt));
    }
    if bl > 0.0 {
        let k = bl * KAPPA_F64;
        curve.cubic(pt(bl - k, h_pt), pt(0.0, h_pt - bl + k), pt(0.0, h_pt - bl));
    }
    if tl + bl < h_pt {
        curve.line(pt(0.0, tl));
    }
    if tl > 0.0 {
        let k = tl * KAPPA_F64;
        curve.cubic(pt(0.0, tl - k), pt(tl - k, 0.0), pt(tl, 0.0));
    }
    curve.close();
    curve
}

/// Builds a `typst::visualize::Curve` for an axis-aligned ellipse from `(0, 0)`
/// to `(w_pt, h_pt)` using 4 cubic Bezier arcs.
pub fn ellipse_typst_curve(w_pt: f64, h_pt: f64) -> Curve {
    let mut curve = Curve::new();
    if !w_pt.is_finite() || !h_pt.is_finite() || w_pt <= 0.0 || h_pt <= 0.0 {
        return curve;
    }
    let pt = |x: f64, y: f64| Point::new(Abs::pt(x), Abs::pt(y));
    let rx = w_pt * 0.5;
    let ry = h_pt * 0.5;
    let cx = rx;
    let cy = ry;
    let kx = rx * KAPPA_F64;
    let ky = ry * KAPPA_F64;

    curve.move_(pt(cx, 0.0));
    curve.cubic(pt(cx + kx, 0.0), pt(w_pt, cy - ky), pt(w_pt, cy));
    curve.cubic(pt(w_pt, cy + ky), pt(cx + kx, h_pt), pt(cx, h_pt));
    curve.cubic(pt(cx - kx, h_pt), pt(0.0, cy + ky), pt(0.0, cy));
    curve.cubic(pt(0.0, cy - ky), pt(cx - kx, 0.0), pt(cx, 0.0));
    curve.close();
    curve
}

/// Converts a `typst::visualize::Curve` (in points) into a `tiny_skia::Path`.
pub fn typst_curve_to_skia_path(curve: &Curve) -> Option<tiny_skia::Path> {
    let mut pb = tiny_skia::PathBuilder::new();
    for item in &curve.0 {
        match *item {
            CurveItem::Move(p) => pb.move_to(p.x.to_pt() as f32, p.y.to_pt() as f32),
            CurveItem::Line(p) => pb.line_to(p.x.to_pt() as f32, p.y.to_pt() as f32),
            CurveItem::Cubic(c1, c2, p) => pb.cubic_to(
                c1.x.to_pt() as f32,
                c1.y.to_pt() as f32,
                c2.x.to_pt() as f32,
                c2.y.to_pt() as f32,
                p.x.to_pt() as f32,
                p.y.to_pt() as f32,
            ),
            CurveItem::Close => pb.close(),
        }
    }
    pb.finish()
}

/// Renders a soft Gaussian drop shadow to a fast-encoded RGBA PNG at an adaptive
/// resolution (capped at 512 px along the longest axis for compact memory and
/// PDF size), returning `(pixel_width, pixel_height, png_bytes)`.
pub fn render_shadow_png(spec: &ShadowSpec) -> Option<(u32, u32, Vec<u8>)> {
    let img = render_shadow(spec)?;
    let (px_w, px_h) = img.dimensions();
    let png = crate::tone::encode_fast_png(&img.into())?;
    Some((px_w, px_h, png))
}

/// How many pixels wide and high `render_shadow` draws a shadow.
pub(crate) fn shadow_size(spec: &ShadowSpec) -> Option<(u32, u32)> {
    let (total_w, total_h, scale) = shadow_canvas(spec)?;
    Some(((total_w * scale).ceil().max(1.0) as u32, (total_h * scale).ceil().max(1.0) as u32))
}

/// The points a shadow takes with its spread and padding, and how many pixels each is drawn with.
fn shadow_canvas(spec: &ShadowSpec) -> Option<(f64, f64, f64)> {
    if !spec.w_pt.is_finite()
        || !spec.h_pt.is_finite()
        || !spec.spread_pt.is_finite()
        || !spec.blur_pt.is_finite()
        || !spec.pad_pt.is_finite()
    {
        return None;
    }
    let sw = (spec.w_pt + 2.0 * spec.spread_pt).max(0.5);
    let sh = (spec.h_pt + 2.0 * spec.spread_pt).max(0.5);
    let pad = spec.pad_pt.max(0.0);
    let total_w = sw + 2.0 * pad;
    let total_h = sh + 2.0 * pad;
    if total_w <= 0.0 || total_h <= 0.0 || !total_w.is_finite() || !total_h.is_finite() {
        return None;
    }

    let sigma_pt = (spec.blur_pt * 0.5).max(0.25);
    let raw_scale = (3.0 / sigma_pt).clamp(1.0, 3.0);
    let max_dim = total_w.max(total_h);
    let cap_scale = 512.0 / max_dim;
    Some((total_w, total_h, raw_scale.min(cap_scale).max(0.25)))
}

/// The pixels of `render_shadow_png`.
pub(crate) fn render_shadow(spec: &ShadowSpec) -> Option<image::RgbaImage> {
    let (total_w, total_h, scale) = shadow_canvas(spec)?;
    let (px_w, px_h) = shadow_size(spec)?;
    let sw = (spec.w_pt + 2.0 * spec.spread_pt).max(0.5);
    let sh = (spec.h_pt + 2.0 * spec.spread_pt).max(0.5);
    let pad = spec.pad_pt.max(0.0);
    let sigma_pt = (spec.blur_pt * 0.5).max(0.25);
    let sx = px_w as f64 / total_w;
    let sy = px_h as f64 / total_h;

    let path = match &spec.shape {
        ShadowShape::Rect { radii } => {
            // CSS box-shadow spread radius rule: positive radii adjust by spread;
            // sharp 0 corners remain sharp even with positive spread.
            let adj = radii.map(|r| {
                if r.is_finite() && r > 0.0 {
                    (r + spec.spread_pt).max(0.0) as f32
                } else {
                    0.0
                }
            });
            rounded_rect_skia_path(pad as f32, pad as f32, sw as f32, sh as f32, adj)?
        }
        ShadowShape::Ellipse => ellipse_skia_path(pad as f32, pad as f32, sw as f32, sh as f32)?,
        ShadowShape::Path { d, viewbox } => {
            let mut bez = kurbo::BezPath::from_svg(d).ok()?;
            if let Some([vx, vy, vw, vh]) = *viewbox
                && vw > 0.0
                && vh > 0.0
            {
                let psx = sw / vw;
                let psy = sh / vh;
                bez.apply_affine(kurbo::Affine::new([
                    psx,
                    0.0,
                    0.0,
                    psy,
                    pad - vx * psx,
                    pad - vy * psy,
                ]));
            } else if spec.spread_pt != 0.0 && spec.w_pt > 0.0 && spec.h_pt > 0.0 {
                let psx = sw / spec.w_pt;
                let psy = sh / spec.h_pt;
                bez.apply_affine(kurbo::Affine::new([psx, 0.0, 0.0, psy, pad, pad]));
            } else {
                bez.apply_affine(kurbo::Affine::translate((pad, pad)));
            }
            bezpath_to_skia_path(&bez)?
        }
    };

    let mut mask = tiny_skia::Mask::new(px_w, px_h)?;
    mask.fill_path(
        &path,
        tiny_skia::FillRule::Winding,
        true,
        tiny_skia::Transform::from_scale(sx as f32, sy as f32),
    );

    blur_alpha_zero_pad(mask.data_mut(), px_w as usize, px_h as usize, (sigma_pt * scale) as f32);

    // For translucent / frosted-glass elements, knock out the element's own unspread silhouette
    // (CSS/Figma box-shadow rule) so the shadow never bleeds through the glass interior.
    if let Some((local_dx, local_dy)) = spec.knockout {
        let kx = pad + spec.spread_pt - local_dx;
        let ky = pad + spec.spread_pt - local_dy;
        let cutout_path = match &spec.shape {
            ShadowShape::Rect { radii } => {
                let r32 = radii.map(|r| if r.is_finite() && r > 0.0 { r as f32 } else { 0.0 });
                rounded_rect_skia_path(kx as f32, ky as f32, spec.w_pt as f32, spec.h_pt as f32, r32)
            }
            ShadowShape::Ellipse => {
                ellipse_skia_path(kx as f32, ky as f32, spec.w_pt as f32, spec.h_pt as f32)
            }
            ShadowShape::Path { d, viewbox } => kurbo::BezPath::from_svg(d).ok().and_then(|mut bez| {
                if let Some([vx, vy, vw, vh]) = *viewbox
                    && vw > 0.0
                    && vh > 0.0
                {
                    let psx = spec.w_pt / vw;
                    let psy = spec.h_pt / vh;
                    bez.apply_affine(kurbo::Affine::new([
                        psx,
                        0.0,
                        0.0,
                        psy,
                        kx - vx * psx,
                        ky - vy * psy,
                    ]));
                } else {
                    bez.apply_affine(kurbo::Affine::translate((kx, ky)));
                }
                bezpath_to_skia_path(&bez)
            }),
        };
        if let Some(cp) = cutout_path
            && let Some(mut cut) = tiny_skia::Mask::new(px_w, px_h)
        {
            cut.fill_path(
                &cp,
                tiny_skia::FillRule::Winding,
                true,
                tiny_skia::Transform::from_scale(sx as f32, sy as f32),
            );
            for (m, &c) in mask.data_mut().iter_mut().zip(cut.data().iter()) {
                *m = ((*m as u32 * (255 - c as u32) + 127) / 255) as u8;
            }
        }
    }

    let [cr, cg, cb, ca] = spec.color;
    let ca32 = ca as u32;
    let mut raw = vec![0u8; (px_w as usize) * (px_h as usize) * 4];
    for (dst, &a) in raw.chunks_exact_mut(4).zip(mask.data().iter()) {
        dst[0] = cr;
        dst[1] = cg;
        dst[2] = cb;
        dst[3] = ((a as u32 * ca32 + 127) / 255) as u8;
    }
    image::RgbaImage::from_raw(px_w, px_h, raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alpha_blur_is_symmetric_and_monotonically_falls_off() {
        let (w, h) = (65usize, 65usize);
        let mut alpha = vec![0u8; w * h];
        // Centered 15x15 solid square.
        for y in 25..40 {
            for x in 25..40 {
                alpha[y * w + x] = 255;
            }
        }
        blur_alpha_zero_pad(&mut alpha, w, h, 4.0);

        let mid = 32;
        // Exact horizontal and vertical reflection symmetry.
        for d in 0..=mid {
            assert_eq!(alpha[mid * w + (mid - d)], alpha[mid * w + (mid + d)]);
            assert_eq!(alpha[(mid - d) * w + mid], alpha[(mid + d) * w + mid]);
        }
        // Monotonic non-increasing falloff from center to edge.
        for d in 0..mid {
            assert!(
                alpha[mid * w + (mid + d)] >= alpha[mid * w + (mid + d + 1)],
                "expected monotonic falloff at d={d}: {} vs {}",
                alpha[mid * w + (mid + d)],
                alpha[mid * w + (mid + d + 1)]
            );
        }
        // Center stays strong; far edge fades completely to 0.
        assert!(alpha[mid * w + mid] > 200);
        assert_eq!(alpha[mid * w], 0);
        assert_eq!(alpha[0], 0);
    }

    #[test]
    fn small_sigma_fallback_blurs_smoothly_and_symmetrically() {
        let (w, h) = (15usize, 15usize);
        let mut alpha = vec![0u8; w * h];
        alpha[7 * w + 7] = 255;
        blur_alpha_zero_pad(&mut alpha, w, h, 0.35);

        let center = alpha[7 * w + 7];
        let neighbor = alpha[7 * w + 8];
        assert!(center > neighbor && neighbor > 0, "center={center}, neighbor={neighbor}");
        assert_eq!(alpha[7 * w + 6], neighbor);
        assert_eq!(alpha[6 * w + 7], neighbor);
        assert_eq!(alpha[8 * w + 7], neighbor);
        assert_eq!(alpha[0], 0);
    }

    #[test]
    fn clamp_blur_preserves_solid_color_and_edges() {
        let (w, h) = (32usize, 24usize);
        let mut rgba = vec![0u8; w * h * 4];
        for px in rgba.chunks_exact_mut(4) {
            px.copy_from_slice(&[120, 80, 40, 200]);
        }
        blur_rgba_premul_clamp(&mut rgba, w, h, 6.0);
        for (i, px) in rgba.chunks_exact(4).enumerate() {
            assert_eq!(px, &[120, 80, 40, 200], "edge bleeding at pixel {i}");
        }

        // Also check tiny sigma clamp fallback preserves constant image.
        blur_rgba_premul_clamp(&mut rgba, w, h, 0.3);
        for (i, px) in rgba.chunks_exact(4).enumerate() {
            assert_eq!(px, &[120, 80, 40, 200], "small-sigma edge bleeding at pixel {i}");
        }
    }

    #[test]
    fn clamp_blur_handles_radius_larger_than_image() {
        let (w, h) = (4usize, 3usize);
        let mut rgba = vec![0u8; w * h * 4];
        for px in rgba.chunks_exact_mut(4) {
            px.copy_from_slice(&[50, 100, 150, 255]);
        }
        blur_rgba_premul_clamp(&mut rgba, w, h, 50.0);
        for px in rgba.chunks_exact(4) {
            assert_eq!(px, &[50, 100, 150, 255]);
        }
    }

    /// How a small copy is made and spread, pixel by pixel.
    fn plain_downsample(src: &[u8], w: usize, h: usize, ds: usize, sw: usize, sh: usize) -> Vec<u8> {
        let mut dst = vec![0u8; sw * sh * 4];
        let stride = w * 4;
        for sy in 0..sh {
            let y0 = sy * ds;
            let y1 = (y0 + ds).min(h);
            for sx in 0..sw {
                let x0 = sx * ds;
                let x1 = (x0 + ds).min(w);
                let mut sum = [0u32; 4];
                let count = ((y1 - y0) * (x1 - x0)) as u32;
                for y in y0..y1 {
                    let row = &src[y * stride..];
                    for x in x0..x1 {
                        let o = x * 4;
                        sum[0] += row[o] as u32;
                        sum[1] += row[o + 1] as u32;
                        sum[2] += row[o + 2] as u32;
                        sum[3] += row[o + 3] as u32;
                    }
                }
                let half = count / 2;
                let doff = (sy * sw + sx) * 4;
                let a = ((sum[3] + half) / count) as u8;
                dst[doff] = (((sum[0] + half) / count) as u8).min(a);
                dst[doff + 1] = (((sum[1] + half) / count) as u8).min(a);
                dst[doff + 2] = (((sum[2] + half) / count) as u8).min(a);
                dst[doff + 3] = a;
            }
        }
        dst
    }

    fn plain_upsample(src: &[u8], sw: usize, sh: usize, dst: &mut [u8], w: usize, h: usize, ds: usize) {
        let inv_ds = 1.0f32 / (ds as f32);
        let max_sx = (sw - 1) as f32;
        let max_sy = (sh - 1) as f32;
        let mut x_idx = Vec::with_capacity(w);
        for x in 0..w {
            let fx_all = ((x as f32 + 0.5) * inv_ds - 0.5).clamp(0.0, max_sx);
            let x0 = fx_all.floor() as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let fx = fx_all - x0 as f32;
            x_idx.push((x0 * 4, x1 * 4, fx));
        }
        let s_stride = sw * 4;
        let d_stride = w * 4;
        for y in 0..h {
            let fy_all = ((y as f32 + 0.5) * inv_ds - 0.5).clamp(0.0, max_sy);
            let y0 = fy_all.floor() as usize;
            let y1 = (y0 + 1).min(sh - 1);
            let fy = fy_all - y0 as f32;
            let inv_fy = 1.0 - fy;
            let r0 = &src[y0 * s_stride..(y0 + 1) * s_stride];
            let r1 = &src[y1 * s_stride..(y1 + 1) * s_stride];
            let drow = &mut dst[y * d_stride..(y + 1) * d_stride];
            for (x, &(o0, o1, fx)) in x_idx.iter().enumerate() {
                let inv_fx = 1.0 - fx;
                let w00 = inv_fx * inv_fy;
                let w10 = fx * inv_fy;
                let w01 = inv_fx * fy;
                let w11 = fx * fy;
                let a = (r0[o0 + 3] as f32 * w00 + r0[o1 + 3] as f32 * w10 + r1[o0 + 3] as f32 * w01 + r1[o1 + 3] as f32 * w11)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                let r = (r0[o0] as f32 * w00 + r0[o1] as f32 * w10 + r1[o0] as f32 * w01 + r1[o1] as f32 * w11)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                let g = (r0[o0 + 1] as f32 * w00 + r0[o1 + 1] as f32 * w10 + r1[o0 + 1] as f32 * w01 + r1[o1 + 1] as f32 * w11)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                let b = (r0[o0 + 2] as f32 * w00 + r0[o1 + 2] as f32 * w10 + r1[o0 + 2] as f32 * w01 + r1[o1 + 2] as f32 * w11)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                let doff = x * 4;
                drow[doff] = r.min(a);
                drow[doff + 1] = g.min(a);
                drow[doff + 2] = b.min(a);
                drow[doff + 3] = a;
            }
        }
    }

    #[test]
    fn small_copies_are_made_and_spread_pixel_by_pixel() {
        let mut seed = 5u32;
        let mut noise = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 24) as u8
        };
        for ds in [2, 4] {
            for (w, h) in [(64, 64), (65, 67), (130, 71), (131, 66), (3, 5), (1, 1), (2, 9)] {
                let mut picture = vec![0; w * h * 4];
                for px in picture.as_chunks_mut::<4>().0 {
                    let a = [0, 255, noise()][noise() as usize % 3];
                    *px = [noise().min(a), noise().min(a), noise().min(a), a];
                }
                let (sw, sh) = (w.div_ceil(ds), h.div_ceil(ds));
                let small = downsample_rgba_box(&picture, w, h, ds, sw, sh);
                assert!(small == plain_downsample(&picture, w, h, ds, sw, sh), "{w}x{h} made {ds} times smaller");
                let (mut ours, mut theirs) = (picture.clone(), picture.clone());
                upsample_rgba_bilinear(&small, sw, sh, &mut ours, w, h, ds);
                plain_upsample(&small, sw, sh, &mut theirs, w, h, ds);
                assert!(ours == theirs, "spread over {w}x{h} from {ds} times smaller");
            }
        }
    }

    #[test]
    fn pyramid_blur_matches_direct_gaussian_blur() {
        let (w, h) = (160usize, 140usize);
        let mut a = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let o = (y * w + x) * 4;
                if x < w / 2 && y < h / 2 {
                    a[o..o + 4].copy_from_slice(&[220, 80, 40, 255]);
                } else {
                    a[o..o + 4].copy_from_slice(&[30, 60, 180, 255]);
                }
            }
        }
        let mut b = a.clone();
        blur_rgba_premul_clamp(&mut a, w, h, 20.0);
        blur_rgba_premul_clamp_direct(&mut b, w, h, 20.0);
        let max_diff = a.iter().zip(b.iter()).map(|(&x, &y)| x.abs_diff(y)).max().unwrap_or(0);
        assert!(max_diff <= 4, "pyramid blur diverged from direct blur by {max_diff}");

        // Constant image preservation across 4x pyramid path.
        let mut solid = vec![0u8; w * h * 4];
        for px in solid.chunks_exact_mut(4) {
            px.copy_from_slice(&[90, 130, 170, 210]);
        }
        blur_rgba_premul_clamp(&mut solid, w, h, 20.0);
        for (i, px) in solid.chunks_exact(4).enumerate() {
            assert_eq!(px, &[90, 130, 170, 210], "pyramid edge bleeding at {i}");
        }
    }

    #[test]
    fn render_shadow_png_produces_smooth_centered_shadow() {
        let blur_pt = 12.0;
        let spec = ShadowSpec {
            shape: ShadowShape::Rect { radii: [8.0; 4] },
            w_pt: 80.0,
            h_pt: 50.0,
            spread_pt: 0.0,
            blur_pt,
            pad_pt: shadow_pad_pt(blur_pt),
            color: [10, 20, 30, 180],
            knockout: None,
        };
        let (w, h, png) = render_shadow_png(&spec).expect("shadow PNG");
        assert!(w > 0 && h > 0 && !png.is_empty());
        let decoded = image::load_from_memory(&png).expect("valid PNG").to_rgba8();
        assert_eq!((decoded.width(), decoded.height()), (w, h));

        let center = decoded.get_pixel(w / 2, h / 2).0;
        let corner = decoded.get_pixel(0, 0).0;
        let edge_mid = decoded.get_pixel(0, h / 2).0;
        assert_eq!(&center[..3], &[10, 20, 30]);
        assert!(center[3] >= 175 && center[3] <= 180, "center alpha {}", center[3]);
        assert_eq!(corner[3], 0);
        assert_eq!(edge_mid[3], 0);

        // Monotonic falloff from center horizontally to right edge.
        let cy = h / 2;
        for x in (w / 2)..(w - 1) {
            assert!(
                decoded.get_pixel(x, cy).0[3] >= decoded.get_pixel(x + 1, cy).0[3],
                "non-monotonic shadow alpha at x={x}"
            );
        }
    }

    #[test]
    fn render_shadow_png_ellipse_and_path() {
        let ellipse = ShadowSpec {
            shape: ShadowShape::Ellipse,
            w_pt: 60.0,
            h_pt: 40.0,
            spread_pt: 2.0,
            blur_pt: 6.0,
            pad_pt: shadow_pad_pt(6.0),
            color: [0, 0, 0, 255],
            knockout: None,
        };
        let (ew, eh, epng) = render_shadow_png(&ellipse).expect("ellipse shadow");
        let eimg = image::load_from_memory(&epng).unwrap().to_rgba8();
        assert!(eimg.get_pixel(ew / 2, eh / 2).0[3] > 240);
        assert_eq!(eimg.get_pixel(0, 0).0[3], 0);

        let path = ShadowSpec {
            shape: ShadowShape::Path {
                d: "M 50 0 L 100 100 L 0 100 Z".into(),
                viewbox: Some([0.0, 0.0, 100.0, 100.0]),
            },
            w_pt: 60.0,
            h_pt: 60.0,
            spread_pt: 0.0,
            blur_pt: 4.0,
            pad_pt: shadow_pad_pt(4.0),
            color: [255, 0, 0, 200],
            knockout: None,
        };
        let (pw, ph, ppng) = render_shadow_png(&path).expect("path shadow");
        let pimg = image::load_from_memory(&ppng).unwrap().to_rgba8();
        assert!(pimg.get_pixel(pw / 2, (ph * 2) / 3).0[3] > 150);
        assert_eq!(pimg.get_pixel(0, 0).0[3], 0);
    }

    #[test]
    fn render_shadow_png_knockout_clears_interior() {
        let blur_pt = 10.0;
        let spec = ShadowSpec {
            shape: ShadowShape::Rect { radii: [6.0; 4] },
            w_pt: 80.0,
            h_pt: 40.0,
            spread_pt: 0.0,
            blur_pt,
            pad_pt: shadow_pad_pt(blur_pt),
            color: [0, 0, 0, 200],
            knockout: Some((0.0, 8.0)),
        };
        let (w, h, png) = render_shadow_png(&spec).expect("knockout shadow PNG");
        let img = image::load_from_memory(&png).unwrap().to_rgba8();
        // Inside the element's unspread silhouette (shifted up by 8pt from shadow center):
        // total_h = 40 + 2*pad; element center y = pad - 8 + 20 = pad + 12.
        let total_h = spec.h_pt + 2.0 * spec.pad_pt;
        let el_cy = (((spec.pad_pt + 12.0) / total_h) * h as f64).round() as u32;
        assert_eq!(img.get_pixel(w / 2, el_cy).0[3], 0, "interior of knocked-out element must be transparent");
        // Below the element's bottom edge (at y = pad - 8 + 40 = pad + 32, plus 4pt into shadow):
        let below_y = (((spec.pad_pt + 36.0) / total_h) * h as f64).round() as u32;
        assert!(img.get_pixel(w / 2, below_y).0[3] > 40, "outer drop shadow below element must remain visible");
    }

    #[test]
    fn typst_curve_roundtrip_to_skia_path() {
        let rc = rounded_rect_typst_curve(100.0, 60.0, [10.0, 20.0, 30.0, 40.0]);
        let sp = typst_curve_to_skia_path(&rc).expect("rounded rect path");
        assert!((sp.bounds().width() - 100.0).abs() < 1e-3);
        assert!((sp.bounds().height() - 60.0).abs() < 1e-3);

        let ec = ellipse_typst_curve(80.0, 40.0);
        let esp = typst_curve_to_skia_path(&ec).expect("ellipse path");
        assert!((esp.bounds().width() - 80.0).abs() < 1e-3);
        assert!((esp.bounds().height() - 40.0).abs() < 1e-3);
    }
}
