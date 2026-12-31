//! Pictures at the size a page is drawn at: pixel for pixel what Typst's renderer makes
//! of them (with the `image` crate's `resize_exact`), in a fraction of the time.
//!
//! The renderer leaves a picture alone that has the size it wants already. So a page's
//! pictures are scaled before it sees them, with the same filters: the same sums, taken in
//! the same order, but over whole rows at once instead of one pixel after another.

use std::ops::Range;

use image::{DynamicImage, GrayAlphaImage, GrayImage, RgbImage, RgbaImage};
use tiny_skia::Transform;

/// The size the renderer scales a picture of `width` by `height` pixels to, drawn over
/// `size` points under `ts`; none if it would scale the result again.
pub(crate) fn fit(width: u32, height: u32, size: (f32, f32), ts: Transform) -> Option<(u32, u32)> {
    let theta = libm::atan2f(-ts.kx, ts.sx);
    let prefer_sin = libm::sinf(theta).abs() > std::f32::consts::FRAC_1_SQRT_2;
    let scale = f32::abs(if prefer_sin { ts.kx / libm::sinf(theta) } else { ts.sx / libm::cosf(theta) });
    let fitted = |width: u32, height: u32| {
        let aspect = width as f32 / height as f32;
        let w = (scale * size.0.max(aspect * size.1)).ceil() as u32;
        (w, (w as f32 / aspect).ceil() as u32)
    };
    let (w, h) = fitted(width, height);
    // Its own proportions, rounded to whole pixels, may ask for another row.
    (w > 0 && h > 0 && fitted(w, h) == (w, h)).then_some((w, h))
}

/// A picture scaled as the renderer scales it, at eight bits a channel; none for the kinds
/// of picture that are left to it.
pub(crate) fn scale(img: &DynamicImage, width: u32, height: u32) -> Option<DynamicImage> {
    let from = (img.width(), img.height());
    let to = (width, height);
    if from.0 == 0 || from.1 == 0 || width == 0 || height == 0 {
        return None;
    }
    Some(match img {
        DynamicImage::ImageLuma8(p) => GrayImage::from_raw(width, height, resample::<u8, 1, 8, 8>(p, from, to)?)?.into(),
        DynamicImage::ImageLumaA8(p) => GrayAlphaImage::from_raw(width, height, resample::<u8, 2, 4, 8>(p, from, to)?)?.into(),
        DynamicImage::ImageRgb8(p) => RgbImage::from_raw(width, height, resample::<u8, 3, 4, 12>(p, from, to)?)?.into(),
        DynamicImage::ImageRgba8(p) => RgbaImage::from_raw(width, height, resample::<u8, 4, 4, 16>(p, from, to)?)?.into(),
        DynamicImage::ImageLuma16(p) => GrayImage::from_raw(width, height, resample::<u16, 1, 8, 8>(p, from, to)?)?.into(),
        DynamicImage::ImageLumaA16(p) => GrayAlphaImage::from_raw(width, height, resample::<u16, 2, 4, 8>(p, from, to)?)?.into(),
        DynamicImage::ImageRgb16(p) => RgbImage::from_raw(width, height, resample::<u16, 3, 4, 12>(p, from, to)?)?.into(),
        DynamicImage::ImageRgba16(p) => RgbaImage::from_raw(width, height, resample::<u16, 4, 4, 16>(p, from, to)?)?.into(),
        _ => return None,
    })
}

/// A channel's value in a picture.
pub(crate) trait Sample: Copy + Default + Into<f32> + Send + Sync {
    const MAX: f32;
    /// A whole number up to `MAX`.
    fn whole(value: i32) -> Self;
    /// A whole number up to `MAX` as a byte.
    fn byte(value: i32) -> u8;
}

impl Sample for u8 {
    const MAX: f32 = 255.0;
    fn whole(value: i32) -> u8 {
        value as u8
    }
    fn byte(value: i32) -> u8 {
        value as u8
    }
}

impl Sample for u16 {
    const MAX: f32 = 65535.0;
    fn whole(value: i32) -> u16 {
        value as u16
    }
    fn byte(value: i32) -> u8 {
        ((value as u32 + 128) / 257) as u8
    }
}

/// `pixels` of `N` channels each, scaled; `ROWS` rows at a time, whose channels fill `LANES` lanes.
fn resample<S: Sample, const N: usize, const ROWS: usize, const LANES: usize>(
    pixels: &[S],
    from: (u32, u32),
    to: (u32, u32),
) -> Option<Vec<u8>> {
    const { assert!(N * ROWS == LANES) };
    let (width, out_width) = (from.0 as usize, to.0 as usize);
    let (stride, out_stride) = (N * width, N * out_width);
    let mut out = vec![0; out_stride.checked_mul(to.1 as usize)?];
    // The renderer goes by the width alone.
    let up = to.0 > from.0;
    let (down, across) = (Weights::new(from.1, to.1, up), Weights::new(from.0, to.0, up));

    // The rows of the scaled picture from `first` on.
    let work = |first: usize, out: &mut [u8]| {
        // A row scaled downwards only; some of them side by side; those scaled across as well.
        let mut row = vec![0.0; stride];
        let mut lanes = vec![[0.0f32; LANES]; width];
        let mut scaled = vec![0.0; out_stride * ROWS];
        for (i, out) in out.chunks_mut(out_stride * ROWS).enumerate() {
            for y in 0..out.len() / out_stride {
                down.add(first + i * ROWS + y, pixels, &mut row);
                for (lanes, px) in lanes.iter_mut().zip(row.as_chunks::<N>().0) {
                    lanes[N * y..][..N].copy_from_slice(px);
                }
            }
            let mut rows = scaled.chunks_exact_mut(out_stride);
            let mut rows: [&mut [[f32; N]]; ROWS] =
                std::array::from_fn(|_| rows.next().expect("as many rows").as_chunks_mut().0);
            for x in 0..out_width {
                let sums = across.sum(x, &lanes);
                for (row, px) in rows.iter_mut().zip(sums.as_chunks().0) {
                    row[x] = *px;
                }
            }
            for (out, value) in out.iter_mut().zip(&scaled) {
                *out = S::byte(round(value.clamp(0.0, S::MAX)));
            }
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    {
        use rayon::prelude::*;
        let part = 8 * ROWS;
        out.par_chunks_mut(part * out_stride).enumerate().for_each(|(i, out)| work(i * part, out));
    }
    #[cfg(target_arch = "wasm32")]
    work(0, &mut out);
    Some(out)
}

/// To the nearest whole number, halves up; for values from 0 to 65535.
fn round(value: f32) -> i32 {
    let whole = value as i32;
    whole + (value - whole as f32 >= 0.5) as i32
}

/// How much each pixel of a line counts towards each one of the scaled line.
struct Weights {
    /// The first pixel that counts, and where its weights are.
    spans: Vec<(usize, Range<usize>)>,
    weights: Vec<f32>,
}

impl Weights {
    /// For a line of `len` pixels scaled to `new`: Catmull-Rom's if the picture grows, else Lanczos'.
    fn new(len: u32, new: u32, up: bool) -> Self {
        let (kernel, support): (fn(f32) -> f32, f32) = if up { (catmull_rom, 2.0) } else { (lanczos, 3.0) };
        let ratio = len as f32 / new as f32;
        let spread = if ratio < 1.0 { 1.0 } else { ratio };
        let support = support * spread;
        let mut out = Weights { spans: Vec::with_capacity(new as usize), weights: Vec::new() };
        for i in 0..new {
            let center = (i as f32 + 0.5) * ratio;
            let left = ((center - support).floor() as i64).clamp(0, len as i64 - 1);
            let right = ((center + support).ceil() as i64).clamp(left + 1, len as i64);
            let center = center - 0.5;
            let start = out.weights.len();
            let mut sum = 0.0;
            for at in left as u32..right as u32 {
                let weight = kernel((at as f32 - center) / spread);
                out.weights.push(weight);
                sum += weight;
            }
            for weight in &mut out.weights[start..] {
                *weight /= sum;
            }
            out.spans.push((left as usize, start..out.weights.len()));
        }
        out
    }

    /// The row `y` of the scaled picture, each value the weighted sum of those above one another.
    fn add<S: Sample>(&self, y: usize, pixels: &[S], out: &mut [f32]) {
        let (first, at) = &self.spans[y];
        let stride = out.len();
        add(out, &self.weights[at.clone()], |i| &pixels[(first + i) * stride..][..stride]);
    }

    /// The pixel `x` of some scaled rows, each lane the weighted sum of those beside one another.
    fn sum<const LANES: usize>(&self, x: usize, lanes: &[[f32; LANES]]) -> [f32; LANES] {
        let (first, at) = &self.spans[x];
        let weights = &self.weights[at.clone()];
        sum(&lanes[*first..][..weights.len()], weights)
    }
}

/// The weighted sums, lane by lane, of what is beside one another. (A function of its own:
/// the compiler makes far slower code of it inside another loop.)
#[inline(never)]
pub(crate) fn sum<const LANES: usize>(lanes: &[[f32; LANES]], weights: &[f32]) -> [f32; LANES] {
    let mut sums = [0.0; LANES];
    for (values, weight) in lanes.iter().zip(weights) {
        for (sum, value) in sums.iter_mut().zip(values) {
            *sum += value * weight;
        }
    }
    sums
}

/// The weighted sums of rows of values: of `row(0)`, `row(1)` and so on, for each weight one.
pub(crate) fn add<'a, V: Copy + Into<f32> + 'a>(sums: &mut [f32], weights: &[f32], row: impl Fn(usize) -> &'a [V]) {
    sums.fill(0.0);
    // Several rows in each pass over the sums, though still added one after another.
    let (fours, rest) = weights.as_chunks::<4>();
    for (i, weights) in fours.iter().enumerate() {
        add_rows(sums, [row(4 * i), row(4 * i + 1), row(4 * i + 2), row(4 * i + 3)], *weights);
    }
    for (i, weight) in rest.iter().enumerate() {
        add_rows(sums, [row(4 * fours.len() + i)], [*weight]);
    }
}

/// Adds rows of values to `sums`, each times its weight.
#[inline(never)]
fn add_rows<V: Copy + Into<f32>, const K: usize>(sums: &mut [f32], rows: [&[V]; K], weights: [f32; K]) {
    let rows = rows.map(|row| &row[..sums.len()]);
    for (i, sum) in sums.iter_mut().enumerate() {
        let mut total = *sum;
        for k in 0..K {
            let value: f32 = rows[k][i].into();
            total += value * weights[k];
        }
        *sum = total;
    }
}

fn lanczos(x: f32) -> f32 {
    let sinc = |t: f32| {
        let a = t * std::f32::consts::PI;
        if t == 0.0 { 1.0 } else { a.sin() / a }
    };
    if x.abs() < 3.0 { sinc(x) * sinc(x / 3.0) } else { 0.0 }
}

fn catmull_rom(x: f32) -> f32 {
    let (b, c) = (0.0f32, 0.5f32);
    let a = x.abs();
    let k = if a < 1.0 {
        (12.0 - 9.0 * b - 6.0 * c) * a.powi(3) + (-18.0 + 12.0 * b + 6.0 * c) * a.powi(2) + (6.0 - 2.0 * b)
    } else if a < 2.0 {
        (-b - 6.0 * c) * a.powi(3) + (6.0 * b + 30.0 * c) * a.powi(2) + (-12.0 * b - 48.0 * c) * a + (8.0 * b + 24.0 * c)
    } else {
        0.0
    };
    k / 6.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::imageops::FilterType;
    use image::{GenericImageView as _, ImageBuffer};

    /// Made-up numbers that are the same every time.
    fn noise() -> impl FnMut() -> u32 {
        let mut state = 0x2545_f491_4f6c_dd1du64;
        move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 24) as u32
        }
    }

    fn pictures(w: u32, h: u32, next: &mut impl FnMut() -> u32) -> Vec<DynamicImage> {
        // Noise, with stretches of black, white and one value as pictures have them.
        let mut values = |channels: u32| -> Vec<u16> {
            let mut flat = 0;
            (0..w * h * channels)
                .map(|_| {
                    let n = next();
                    if n.is_multiple_of(97) {
                        flat = [0, 0xffff, 0x8000, 0x1234][n as usize / 97 % 4];
                    }
                    if n % 7 < 4 { flat } else { n as u16 }
                })
                .collect()
        };
        let bytes = |v: Vec<u16>| v.into_iter().map(|v| (v >> 8) as u8).collect::<Vec<u8>>();
        vec![
            GrayImage::from_raw(w, h, bytes(values(1))).unwrap().into(),
            GrayAlphaImage::from_raw(w, h, bytes(values(2))).unwrap().into(),
            RgbImage::from_raw(w, h, bytes(values(3))).unwrap().into(),
            RgbaImage::from_raw(w, h, bytes(values(4))).unwrap().into(),
            DynamicImage::ImageLuma16(ImageBuffer::from_raw(w, h, values(1)).unwrap()),
            DynamicImage::ImageLumaA16(ImageBuffer::from_raw(w, h, values(2)).unwrap()),
            DynamicImage::ImageRgb16(ImageBuffer::from_raw(w, h, values(3)).unwrap()),
            DynamicImage::ImageRgba16(ImageBuffer::from_raw(w, h, values(4)).unwrap()),
        ]
    }

    #[test]
    fn a_picture_comes_out_as_the_renderer_scales_it() {
        let mut next = noise();
        let sizes = [
            ((1, 1), (1, 7)),
            ((1, 9), (5, 2)),
            ((7, 5), (3, 2)),
            ((16, 16), (17, 15)),
            ((33, 40), (32, 41)),
            ((64, 48), (200, 150)),
            ((97, 61), (13, 9)),
            ((130, 211), (129, 100)),
            ((300, 7), (40, 1)),
            ((9, 300), (9, 41)),
            ((240, 180), (31, 23)),
        ];
        for ((w, h), (to_w, to_h)) in sizes {
            for img in pictures(w, h, &mut next) {
                let filter = if to_w > w { FilterType::CatmullRom } else { FilterType::Lanczos3 };
                let theirs = img.resize_exact(to_w, to_h, filter);
                let ours = scale(&img, to_w, to_h).expect("a kind it takes");
                assert_eq!((ours.width(), ours.height()), (to_w, to_h));
                assert!(ours.pixels().eq(theirs.pixels()), "{:?} {w}x{h} to {to_w}x{to_h}", img.color());
            }
        }
    }

    #[test]
    fn halves_round_up_as_the_picture_crate_rounds_them() {
        for i in 0..=65535u32 {
            for value in [i as f32, i as f32 + 0.5, (i as f32 + 0.5).next_down(), (i as f32).next_down().max(0.0), i as f32 + 0.25] {
                assert_eq!(round(value), value.round() as i32, "{value}");
            }
        }
    }
}
