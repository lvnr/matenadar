//! Zero-fork compositing layer: blend modes, true isolated transparency groups,
//! and Gaussian backdrop blur across raster (PNG/JPEG/RGBA), SVG, and PDF.
//!
//! Pages without compositing effects take an immediate fast path directly to
//! stock `typst-render`, `typst-svg`, and `typst-pdf` with zero extra work.

use std::collections::HashMap;

use matenadar_model::BlendMode;
use tiny_skia as sk;
use typst::foundations::{Bytes, Content, Smart};
use typst::layout::{Abs, Frame, FrameItem, FrameKind, GroupItem, Point, Sides, Size, Transform};
use typst::model::Document;
use typst::syntax::Span;
use typst::utils::Scalar;
use typst::visualize::{Color, Curve, FillRule, Geometry, Image, Paint, Shape, SvgImage};
use typst_layout::{Page, PagedDocument};
use typst_render::RenderOptions;

use crate::blur::{blur_rgba_premul_clamp, typst_curve_to_skia_path};
use crate::effects::{Effect, has_compositing, key_of};
use crate::inspect::fast_shape_bbox;
use crate::lazy_images::{BARE, for_pdf};

/// Draws a page that has no compositing effects.
type Draw<'a> = dyn Fn(&Page, &RenderOptions) -> sk::Pixmap + 'a;

/// Shared read-only parameters carried through raster compositing recursion.
#[derive(Clone, Copy)]
struct RenderCtx<'a> {
    effects: &'a HashMap<u64, Effect>,
    pixel_per_pt: f32,
    draw: &'a Draw<'a>,
}

/// Nearest ancestor hard-frame container (used by Typst for `relative: "parent"` gradients).
#[derive(Clone, Copy)]
struct Container {
    size: Size,
    ts: Transform,
}

/// Axis-aligned bounding box in points.
#[derive(Clone, Copy, Debug)]
struct BoundsPt {
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
}

impl BoundsPt {
    const EMPTY: Self = Self {
        x0: f64::INFINITY,
        y0: f64::INFINITY,
        x1: f64::NEG_INFINITY,
        y1: f64::NEG_INFINITY,
    };

    #[inline]
    fn is_valid(self) -> bool {
        self.x0.is_finite()
            && self.y0.is_finite()
            && self.x1.is_finite()
            && self.y1.is_finite()
            && self.x0 <= self.x1
            && self.y0 <= self.y1
    }

    #[inline]
    fn include_point(&mut self, p: Point) {
        let x = p.x.to_pt();
        let y = p.y.to_pt();
        if x < self.x0 {
            self.x0 = x;
        }
        if x > self.x1 {
            self.x1 = x;
        }
        if y < self.y0 {
            self.y0 = y;
        }
        if y > self.y1 {
            self.y1 = y;
        }
    }

    #[inline]
    fn include_rect(&mut self, min: Point, max: Point, ts: Transform) {
        self.include_point(min.transform(ts));
        self.include_point(Point::new(max.x, min.y).transform(ts));
        self.include_point(Point::new(min.x, max.y).transform(ts));
        self.include_point(max.transform(ts));
    }

    #[inline]
    fn union(&mut self, other: BoundsPt) {
        if !other.is_valid() {
            return;
        }
        if other.x0 < self.x0 {
            self.x0 = other.x0;
        }
        if other.y0 < self.y0 {
            self.y0 = other.y0;
        }
        if other.x1 > self.x1 {
            self.x1 = other.x1;
        }
        if other.y1 > self.y1 {
            self.y1 = other.y1;
        }
    }

    #[inline]
    fn intersect(self, other: BoundsPt) -> Option<BoundsPt> {
        let r = BoundsPt {
            x0: self.x0.max(other.x0),
            y0: self.y0.max(other.y0),
            x1: self.x1.min(other.x1),
            y1: self.y1.min(other.y1),
        };
        (r.x0 <= r.x1 && r.y0 <= r.y1).then_some(r)
    }

    #[inline]
    fn expand(self, pad: f64) -> BoundsPt {
        BoundsPt {
            x0: self.x0 - pad,
            y0: self.y0 - pad,
            x1: self.x1 + pad,
            y1: self.y1 + pad,
        }
    }
}

// ============================================================================
// A. Raster compositing (PNG / JPEG / RGBA)
// ============================================================================

/// Renders a laid-out page to a premultiplied RGBA `tiny_skia::Pixmap`,
/// applying blend modes, isolated group opacity, and Gaussian backdrop blur.
///
/// Pages with no compositing effects delegate directly to `typst_render::render`.
pub fn render_page(page: &Page, opts: &RenderOptions, effects: &HashMap<u64, Effect>) -> sk::Pixmap {
    render_page_with(page, opts, effects, &typst_render::render)
}

/// `render_page`, where `draw` draws all that has no effects: the page itself, or
/// each run of items between its effects, which makes a small page of its own.
pub(crate) fn render_page_with(
    page: &Page,
    opts: &RenderOptions,
    effects: &HashMap<u64, Effect>,
    draw: &Draw<'_>,
) -> sk::Pixmap {
    if !has_compositing(&page.frame, effects) {
        return draw(page, opts);
    }

    let bleed = if opts.render_bleed { page.bleed } else { Sides::default() };
    let size = page.frame.size() + bleed.sum_by_axis();
    let pixel_per_pt = opts.pixel_per_pt.get() as f32;

    let mut canvas = init_page_canvas(page, opts, size, pixel_per_pt);
    let root_ts = Transform::translate(bleed.left, bleed.top);
    let root_container = Container { size, ts: Transform::identity() };
    let ctx = RenderCtx { effects, pixel_per_pt, draw };

    composite_frame(&mut canvas, &page.frame, root_ts, root_container, None, ctx);
    canvas
}

fn init_page_canvas(
    page: &Page,
    opts: &RenderOptions,
    size: Size,
    pixel_per_pt: f32,
) -> sk::Pixmap {
    let pxw = (pixel_per_pt * size.x.to_pt() as f32).round().max(1.0) as u32;
    let pxh = (pixel_per_pt * size.y.to_pt() as f32).round().max(1.0) as u32;
    match page.fill_or_white() {
        Some(Paint::Solid(color)) => {
            let mut canvas = sk::Pixmap::new(pxw, pxh).expect("valid page pixmap dimensions");
            canvas.fill(to_sk_color(&color));
            canvas
        }
        Some(other) => {
            let bg_page = Page {
                frame: Frame::soft(page.frame.size()),
                bleed: page.bleed,
                fill: Smart::Custom(Some(other)),
                numbering: None,
                supplement: Content::empty(),
                number: page.number,
            };
            typst_render::render(&bg_page, opts)
        }
        None => sk::Pixmap::new(pxw, pxh).expect("valid page pixmap dimensions"),
    }
}

fn composite_frame(
    canvas: &mut sk::Pixmap,
    frame: &Frame,
    ts: Transform,
    container: Container,
    active_mask: Option<&sk::Mask>,
    ctx: RenderCtx<'_>,
) {
    let mut batch: Vec<(Point, FrameItem)> = Vec::new();

    for (pos, item) in frame.items() {
        if let FrameItem::Group(g) = item {
            let own_fx = key_of(g.label)
                .and_then(|k| ctx.effects.get(&k))
                .filter(|e| e.needs_compositing());
            let child_has_comp = has_compositing(&g.frame, ctx.effects);

            if own_fx.is_none() && !child_has_comp {
                batch.push((*pos, item.clone()));
                continue;
            }

            flush_batch(canvas, &mut batch, frame.size(), ts, container, active_mask, ctx);

            let group_ts = ts
                .pre_concat(Transform::translate(pos.x, pos.y))
                .pre_concat(g.transform);
            let group_container = if g.frame.kind().is_hard() {
                Container { size: g.frame.size(), ts: group_ts }
            } else {
                container
            };

            match own_fx {
                None => {
                    let mask_storage = intersect_clip_mask(
                        canvas.width(),
                        canvas.height(),
                        g.clip.as_ref(),
                        group_ts,
                        ctx.pixel_per_pt,
                        active_mask,
                    );
                    let next_mask = mask_storage.as_ref().or(active_mask);
                    composite_frame(canvas, &g.frame, group_ts, group_container, next_mask, ctx);
                }
                Some(eff) => {
                    // Step 1: Backdrop blur behind this group's shape.
                    if let Some(blur_pt) = eff.backdrop_blur_pt.filter(|&r| r > 0.0) {
                        let backdrop_curve = resolve_backdrop_curve(eff, g);
                        apply_backdrop_blur_to_canvas(
                            canvas,
                            &backdrop_curve,
                            group_ts,
                            blur_pt,
                            ctx.pixel_per_pt,
                            active_mask,
                        );
                    }

                    // Step 2: Group content (isolated offscreen buffer or direct pass).
                    composite_group_content(
                        canvas,
                        g,
                        eff,
                        group_ts,
                        group_container,
                        active_mask,
                        ctx,
                    );
                }
            }
        } else {
            batch.push((*pos, item.clone()));
        }
    }

    flush_batch(canvas, &mut batch, frame.size(), ts, container, active_mask, ctx);
}

fn composite_group_content(
    canvas: &mut sk::Pixmap,
    g: &GroupItem,
    eff: &Effect,
    group_ts: Transform,
    group_container: Container,
    active_mask: Option<&sk::Mask>,
    ctx: RenderCtx<'_>,
) {
    let opacity = eff.opacity.clamp(0.0, 1.0);
    let needs_offscreen =
        eff.blend.is_some_and(|b| !b.is_normal()) || eff.isolate || opacity < 1.0;

    if !needs_offscreen {
        let mask_storage = intersect_clip_mask(
            canvas.width(),
            canvas.height(),
            g.clip.as_ref(),
            group_ts,
            ctx.pixel_per_pt,
            active_mask,
        );
        let next_mask = mask_storage.as_ref().or(active_mask);
        composite_frame(canvas, &g.frame, group_ts, group_container, next_mask, ctx);
        return;
    }

    if opacity <= 0.0 {
        return;
    }

    let cw = canvas.width();
    let ch = canvas.height();
    let Some((bx0, by0, bx1, by1)) = group_pixel_bounds(g, group_ts, ctx.pixel_per_pt, cw, ch)
    else {
        return;
    };

    let bw = (bx1 - bx0) as u32;
    let bh = (by1 - by0) as u32;
    let ppp = ctx.pixel_per_pt as f64;
    let off_shift = Transform::translate(Abs::pt(-(bx0 as f64) / ppp), Abs::pt(-(by0 as f64) / ppp));
    let off_ts = off_shift.pre_concat(group_ts);
    let off_container = Container {
        size: group_container.size,
        ts: off_shift.pre_concat(group_container.ts),
    };

    let blend = to_sk_blend(eff.blend);

    // Fast path for leaf composited groups (no nested blend/isolate/backdrop_blur
    // descendants): render once directly with `typst_render` and blend straight onto
    // `canvas`, avoiding a second full-size offscreen Pixmap allocation and copy.
    if !has_compositing(&g.frame, ctx.effects) {
        let mini_size = Size::new(Abs::pt(bw as f64 / ppp), Abs::pt(bh as f64 / ppp));
        let mut mini_frame = Frame::soft(mini_size);
        let mut leaf_group = GroupItem::new(g.frame.clone());
        leaf_group.clip = g.clip.clone();

        let can_preserve_container = off_container.size.x > Abs::zero()
            && off_container.size.y > Abs::zero()
            && off_container.ts.invert().is_some()
            && sk_transform_px(off_container.ts, ctx.pixel_per_pt).invert().is_some();

        if can_preserve_container {
            if off_container.ts == off_ts {
                leaf_group.frame.set_size(off_container.size);
                leaf_group.frame.set_kind(FrameKind::Hard);
                leaf_group.transform = off_ts;
                mini_frame.push(Point::zero(), FrameItem::Group(leaf_group));
            } else if let Some(inv) = off_container.ts.invert() {
                leaf_group.transform = inv.pre_concat(off_ts);
                let mut hard_frame = Frame::hard(off_container.size);
                hard_frame.push(Point::zero(), FrameItem::Group(leaf_group));
                let mut hard_g = GroupItem::new(hard_frame);
                hard_g.transform = off_container.ts;
                mini_frame.push(Point::zero(), FrameItem::Group(hard_g));
            }
        } else {
            leaf_group.transform = off_ts;
            mini_frame.push(Point::zero(), FrameItem::Group(leaf_group));
        }

        let mini_page = Page {
            frame: mini_frame,
            bleed: Sides::default(),
            fill: Smart::Custom(None),
            numbering: None,
            supplement: Content::empty(),
            number: 1,
        };
        let mini_opts = RenderOptions {
            pixel_per_pt: Scalar::new(ppp),
            render_bleed: false,
        };
        let rendered = (ctx.draw)(&mini_page, &mini_opts);
        lay_over(canvas, (bx0, by0), &rendered, opacity, blend, active_mask);
        return;
    }

    let Some(mut offscreen) = sk::Pixmap::new(bw, bh) else {
        return;
    };

    let local_clip_mask =
        intersect_clip_mask(bw, bh, g.clip.as_ref(), off_ts, ctx.pixel_per_pt, None);

    composite_frame(
        &mut offscreen,
        &g.frame,
        off_ts,
        off_container,
        local_clip_mask.as_ref(),
        ctx,
    );

    lay_over(canvas, (bx0, by0), &offscreen, opacity, blend, active_mask);
}

fn flush_batch(
    canvas: &mut sk::Pixmap,
    batch: &mut Vec<(Point, FrameItem)>,
    frame_size: Size,
    ts: Transform,
    container: Container,
    active_mask: Option<&sk::Mask>,
    ctx: RenderCtx<'_>,
) {
    if batch.is_empty() {
        return;
    }
    let items = std::mem::take(batch);

    let mut bounds = BoundsPt::EMPTY;
    for (pos, item) in &items {
        collect_item_bounds(*pos, item, ts, &mut bounds);
    }
    if !bounds.is_valid() {
        return;
    }

    let cw = canvas.width();
    let ch = canvas.height();
    let Some((bx0, by0, bx1, by1)) = bounds_to_canvas_px(bounds, ctx.pixel_per_pt, cw, ch, 2)
    else {
        return;
    };

    let bw = (bx1 - bx0) as u32;
    let bh = (by1 - by0) as u32;
    let ppp = ctx.pixel_per_pt as f64;
    let shift = Transform::translate(Abs::pt(-(bx0 as f64) / ppp), Abs::pt(-(by0 as f64) / ppp));

    let mini_size = Size::new(Abs::pt(bw as f64 / ppp), Abs::pt(bh as f64 / ppp));
    let mut mini_frame = Frame::soft(mini_size);

    let mut inner_frame = Frame::soft(frame_size);
    inner_frame.push_multiple(items);

    let can_preserve_container = container.size.x > Abs::zero()
        && container.size.y > Abs::zero()
        && container.ts.invert().is_some()
        && sk_transform_px(container.ts, ctx.pixel_per_pt).invert().is_some();

    if can_preserve_container {
        if container.ts == ts {
            inner_frame.set_size(container.size);
            inner_frame.set_kind(FrameKind::Hard);
            let mut g = GroupItem::new(inner_frame);
            g.transform = shift.pre_concat(ts);
            mini_frame.push(Point::zero(), FrameItem::Group(g));
        } else if let Some(inv) = container.ts.invert() {
            let mut soft_g = GroupItem::new(inner_frame);
            soft_g.transform = inv.pre_concat(ts);
            let mut hard_frame = Frame::hard(container.size);
            hard_frame.push(Point::zero(), FrameItem::Group(soft_g));
            let mut hard_g = GroupItem::new(hard_frame);
            hard_g.transform = shift.pre_concat(container.ts);
            mini_frame.push(Point::zero(), FrameItem::Group(hard_g));
        }
    } else {
        let mut g = GroupItem::new(inner_frame);
        g.transform = shift.pre_concat(ts);
        mini_frame.push(Point::zero(), FrameItem::Group(g));
    }

    let mini_page = Page {
        frame: mini_frame,
        bleed: Sides::default(),
        fill: Smart::Custom(None),
        numbering: None,
        supplement: Content::empty(),
        number: 1,
    };
    let mini_opts = RenderOptions {
        pixel_per_pt: Scalar::new(ppp),
        render_bleed: false,
    };
    let rendered = (ctx.draw)(&mini_page, &mini_opts);
    lay_over(canvas, (bx0, by0), &rendered, 1.0, sk::BlendMode::SourceOver, active_mask);
}

/// Lays `layer` over `canvas`, within it, with its corner at `(x, y)`: what
/// `Pixmap::draw_pixmap` does, to the last bit. Most of a layer is empty or
/// opaque, which takes no mixing.
fn lay_over(
    canvas: &mut sk::Pixmap,
    (x, y): (i32, i32),
    layer: &sk::Pixmap,
    opacity: f32,
    blend_mode: sk::BlendMode,
    mask: Option<&sk::Mask>,
) {
    if blend_mode != sk::BlendMode::SourceOver {
        let paint = sk::PixmapPaint { opacity, blend_mode, quality: sk::FilterQuality::Nearest };
        canvas.draw_pixmap(x, y, layer.as_ref(), &paint, sk::Transform::identity(), mask);
        return;
    }
    let (across, width) = (canvas.width() as usize, layer.width() as usize);
    for (row, over) in layer.data().chunks_exact(width * 4).enumerate() {
        let start = (y as usize + row) * across + x as usize;
        let under = &mut canvas.data_mut()[start * 4..][..width * 4];
        let mask = mask.map(|mask| &mask.data()[start..][..width]);
        for (i, (under, over)) in under.chunks_mut(BLOCK * 4).zip(over.chunks(BLOCK * 4)).enumerate() {
            let mask = mask.map(|mask| filled(&mask[i * BLOCK..]));
            if let (Ok(under), Ok(over)) = (<&mut [u8; BLOCK * 4]>::try_from(&mut *under), over.try_into()) {
                lay_block(under, over, opacity, mask);
            } else {
                let mut mixed = filled(under);
                lay_block(&mut mixed, &filled(over), opacity, mask);
                under.copy_from_slice(&mixed[..under.len()]);
            }
        }
    }
}

/// How many pixels `lay_over` looks at together.
const BLOCK: usize = 16;

/// The first `N` values, zeros after the last.
fn filled<const N: usize>(values: &[u8]) -> [u8; N] {
    let mut out = [0; N];
    let len = values.len().min(N);
    out[..len].copy_from_slice(&values[..len]);
    out
}

#[inline(always)]
fn lay_block(under: &mut [u8; BLOCK * 4], over: &[u8; BLOCK * 4], opacity: f32, mask: Option<[u8; BLOCK]>) {
    let pixels = over.as_chunks::<4>().0.iter().map(|px| u32::from_le_bytes(*px));
    let (any, all) = pixels.fold((0, u32::MAX), |(any, all), px| (any | px, all & px));
    if any == 0 || mask.is_some_and(|mask| mask == [0; BLOCK]) {
        return;
    }
    if all >> 24 == 255 && opacity == 1.0 && mask.is_none_or(|mask| mask == [255; BLOCK]) {
        *under = *over;
        return;
    }
    mix_block(under, over, opacity, &mask.unwrap_or([255; BLOCK]));
}

/// The steps of `tiny_skia`'s pipeline, in its order, for the same roundings.
#[inline(never)]
fn mix_block(under: &mut [u8; BLOCK * 4], over: &[u8; BLOCK * 4], opacity: f32, mask: &[u8; BLOCK]) {
    const UNIT: f32 = 1.0 / 255.0;
    for i in 0..BLOCK {
        let cover = mask[i] as f32 / 255.0;
        let part = |channel: usize| over[4 * i + channel] as f32 * UNIT * opacity * cover;
        let rest = 1.0 - part(3);
        for channel in 0..4 {
            let below = &mut under[4 * i + channel];
            let mixed = (*below as f32 * UNIT * rest + part(channel)).clamp(0.0, 1.0);
            // Added to 1.5 * 2^23, a number is rounded to a whole one, half to even.
            *below = (mixed * 255.0 + 12_582_912.0).to_bits() as u8;
        }
    }
}

/// Blurs the canvas region behind `backdrop_curve` (in local group coords) and writes
/// the blurred backdrop back onto `canvas` through the anti-aliased shape mask.
fn apply_backdrop_blur_to_canvas(
    canvas: &mut sk::Pixmap,
    backdrop_curve: &Curve,
    group_ts: Transform,
    blur_pt: f64,
    pixel_per_pt: f32,
    active_mask: Option<&sk::Mask>,
) {
    let _ = blur_backdrop_region(
        canvas,
        backdrop_curve,
        group_ts,
        blur_pt,
        pixel_per_pt,
        active_mask,
        false,
    );
}

struct BlurredBackdropCrop {
    pixmap: sk::Pixmap,
    x0: i32,
    y0: i32,
}

/// Blurs `canvas` behind `backdrop_curve`, applies the masked blurred pixels onto `canvas`,
/// and optionally returns the tight `[x0..x1, y0..y1]` blurred crop for PDF embedding.
fn blur_backdrop_region(
    canvas: &mut sk::Pixmap,
    backdrop_curve: &Curve,
    group_ts: Transform,
    blur_pt: f64,
    pixel_per_pt: f32,
    active_mask: Option<&sk::Mask>,
    return_trimmed: bool,
) -> Option<BlurredBackdropCrop> {
    let cw = canvas.width();
    let ch = canvas.height();
    let ts_px = sk_transform_px(group_ts, pixel_per_pt);
    let path = typst_curve_to_skia_path(backdrop_curve).and_then(|p| p.transform(ts_px))?;

    let pb = path.bounds();
    let x0 = (pb.left().floor() as i32).clamp(0, cw as i32);
    let y0 = (pb.top().floor() as i32).clamp(0, ch as i32);
    let x1 = (pb.right().ceil() as i32).clamp(0, cw as i32);
    let y1 = (pb.bottom().ceil() as i32).clamp(0, ch as i32);
    if x0 >= x1 || y0 >= y1 {
        return None;
    }

    let blur_px = (blur_pt as f32) * pixel_per_pt;
    let sigma_px = blur_px * 0.5;
    let margin = (blur_px * 1.6).ceil() as i32 + 2;

    let cx0 = (x0 - margin).clamp(0, cw as i32);
    let cy0 = (y0 - margin).clamp(0, ch as i32);
    let cx1 = (x1 + margin).clamp(0, cw as i32);
    let cy1 = (y1 + margin).clamp(0, ch as i32);
    let crop_rect = sk::IntRect::from_ltrb(cx0, cy0, cx1, cy1)?;
    let mut crop = canvas.clone_rect(crop_rect)?;

    let crop_w = crop.width() as usize;
    let crop_h = crop.height() as usize;
    blur_rgba_premul_clamp(crop.data_mut(), crop_w, crop_h, sigma_px);

    // Rasterize the backdrop clip mask tightly over [x0..x1, y0..y1].
    let mask_w = (x1 - x0) as u32;
    let mask_h = (y1 - y0) as u32;
    let shifted_path =
        path.transform(sk::Transform::from_translate(-(x0 as f32), -(y0 as f32)))?;
    let mut shape_mask = sk::Mask::new(mask_w, mask_h)?;
    shape_mask.fill_path(
        &shifted_path,
        sk::FillRule::Winding,
        true,
        sk::Transform::identity(),
    );

    // Masked premultiplied replacement onto `canvas`: exact on opaque pages and
    // avoids double-compositing alpha on transparent canvases.
    let src_data = crop.data();
    let dst_data = canvas.data_mut();
    let shape_data = shape_mask.data();
    let active_data = active_mask.map(sk::Mask::data);
    let cw_usize = cw as usize;
    let mw_usize = mask_w as usize;
    let dx_in_crop = (x0 - cx0) as usize;
    let dy_in_crop = (y0 - cy0) as usize;

    for row in 0..(mask_h as usize) {
        let dst_y = y0 as usize + row;
        let crop_y = dy_in_crop + row;
        let shape_row = row * mw_usize;
        let crop_row = crop_y * crop_w + dx_in_crop;
        let dst_row = dst_y * cw_usize + x0 as usize;

        for col in 0..mw_usize {
            let mut m = shape_data[shape_row + col];
            if m == 0 {
                continue;
            }
            if let Some(am) = active_data {
                let a = am[dst_row + col];
                if a == 0 {
                    continue;
                }
                if a < 255 {
                    m = ((m as u32 * a as u32 + 127) / 255) as u8;
                    if m == 0 {
                        continue;
                    }
                }
            }

            let si = (crop_row + col) * 4;
            let di = (dst_row + col) * 4;
            if m == 255 {
                dst_data[di..di + 4].copy_from_slice(&src_data[si..si + 4]);
            } else {
                let m32 = m as u32;
                let inv = 255 - m32;
                for c in 0..4 {
                    dst_data[di + c] =
                        ((src_data[si + c] as u32 * m32 + dst_data[di + c] as u32 * inv + 127)
                            / 255) as u8;
                }
            }
        }
    }

    if !return_trimmed {
        return None;
    }

    let trim_rect = sk::IntRect::from_ltrb(x0 - cx0, y0 - cy0, x1 - cx0, y1 - cy0)?;
    let trimmed = crop.clone_rect(trim_rect)?;
    Some(BlurredBackdropCrop { pixmap: trimmed, x0, y0 })
}

// ============================================================================
// B. SVG export with native CSS/SVG compositing attributes
// ============================================================================

/// Exports a laid-out page to SVG, injecting compositing attributes
/// (`opacity`, `mix-blend-mode`, `isolation`, `backdrop-filter`) on any
/// labelled groups requiring compositing.
pub fn svg_page(
    page: &Page,
    opts: &typst_svg::SvgOptions,
    effects: &HashMap<u64, Effect>,
) -> String {
    if !has_compositing(&page.frame, effects) {
        return crate::svg::svg(page, opts);
    }

    let mut svg = crate::svg::svg(page, opts);
    let mut keys = Vec::new();
    collect_compositing_keys(&page.frame, effects, &mut keys);
    keys.sort_unstable();
    keys.dedup();

    for key in keys {
        let Some(eff) = effects.get(&key).filter(|e| e.needs_compositing()) else {
            continue;
        };
        let attrs = svg_effect_attrs(eff, true);
        if attrs.is_empty() {
            continue;
        }
        let needle = format!(r#"data-typst-label="mt-fx-{key:016x}""#);
        if svg.contains(&needle) {
            let replacement = format!("{needle}{attrs}");
            svg = svg.replace(&needle, &replacement);
        }
    }

    svg
}

fn collect_compositing_keys(frame: &Frame, effects: &HashMap<u64, Effect>, out: &mut Vec<u64>) {
    for (_, item) in frame.items() {
        if let FrameItem::Group(g) = item {
            if let Some(k) = key_of(g.label)
                && effects.get(&k).is_some_and(Effect::needs_compositing)
            {
                out.push(k);
            }
            collect_compositing_keys(&g.frame, effects, out);
        }
    }
}

fn svg_effect_attrs(eff: &Effect, include_backdrop_filter: bool) -> String {
    let mut attrs = String::new();
    let opacity = eff.opacity.clamp(0.0, 1.0);
    if opacity < 1.0 {
        attrs.push_str(r#" opacity=""#);
        attrs.push_str(&fmt_num(opacity as f64));
        attrs.push('"');
    }

    let mut style = String::new();
    if let Some(blend) = eff.blend.filter(|b| !b.is_normal()) {
        style.push_str("mix-blend-mode:");
        style.push_str(blend.as_str());
        style.push(';');
    }
    if eff.isolate {
        style.push_str("isolation:isolate;");
    }
    if include_backdrop_filter
        && let Some(r) = eff.backdrop_blur_pt.filter(|&r| r > 0.0)
    {
        style.push_str("backdrop-filter:blur(");
        style.push_str(&fmt_num(r));
        style.push_str("px);");
    }

    if !style.is_empty() {
        attrs.push_str(r#" style=""#);
        attrs.push_str(&style);
        attrs.push('"');
    }

    attrs
}

// ============================================================================
// C. PDF preparation (native PDF blend modes / transparency groups + backdrop blur)
// ============================================================================

/// Prepares a laid-out `PagedDocument` for PDF export:
/// 1. Bakes clipped Gaussian backdrop blurs behind frosted-glass elements while keeping
///    each element's own fills, borders, and selectable live text 100% vector on top.
/// 2. Wraps blended / isolated / faded-composited groups in `SvgImage` so `typst-pdf`
///    (`krilla-svg`) emits true PDF 1.4 `/BM` blend modes and `/I true` transparency groups.
///
/// Documents with no compositing effects are returned untouched with zero overhead.
pub fn prepare_document_for_pdf(
    doc: PagedDocument,
    effects: &HashMap<u64, Effect>,
    max_ppi: Option<f32>,
) -> PagedDocument {
    if !doc.pages().iter().any(|p| has_compositing(&p.frame, effects)) {
        return doc;
    }

    let base_dpi = max_ppi.unwrap_or(150.0).clamp(72.0, 200.0);

    let mut pages = doc.pages().to_vec();
    for page in &mut pages {
        if !has_compositing(&page.frame, effects) {
            continue;
        }

        // Pass 1: Backdrop blur in paint order (before blend SVG conversion so
        // the backdrop rasterizer sees every layer behind each frosted card).
        // Cap the temporary raster canvas longest edge at 1600 px so large-format
        // posters don't allocate huge buffers just to blur them; live vector text,
        // borders, and the rounded clip path on top stay full vector in the PDF.
        if frame_has_backdrop_blur(&page.frame, effects) {
            let bleed = page.bleed;
            let size = page.frame.size() + bleed.sum_by_axis();
            let max_pt = size.x.to_pt().max(size.y.to_pt()).max(1.0);
            let capped_dpi = (1600.0 * 72.0 / max_pt) as f32;
            let dpi = base_dpi.min(capped_dpi).max(72.0);
            let pixel_per_pt = dpi / 72.0;
            let render_opts = RenderOptions {
                pixel_per_pt: Scalar::new(pixel_per_pt as f64),
                render_bleed: true,
            };
            let mut backdrop_canvas = init_page_canvas(page, &render_opts, size, pixel_per_pt);
            let root_ts = Transform::translate(bleed.left, bleed.top);
            let root_container = Container { size, ts: Transform::identity() };
            let ctx = RenderCtx { effects, pixel_per_pt, draw: &typst_render::render };
            splice_backdrop_blurs(
                &mut page.frame,
                &mut backdrop_canvas,
                root_ts,
                root_container,
                None,
                ctx,
            );
        }

        // Pass 2: Convert blend / isolated / composited-opacity groups bottom-up to SvgImage.
        convert_composited_groups_to_svg(&mut page.frame, effects);
    }

    PagedDocument::new(pages.into_iter().collect(), doc.info().clone())
}

fn frame_has_backdrop_blur(frame: &Frame, effects: &HashMap<u64, Effect>) -> bool {
    for (_, item) in frame.items() {
        if let FrameItem::Group(g) = item {
            if key_of(g.label)
                .and_then(|k| effects.get(&k))
                .is_some_and(|e| e.backdrop_blur_pt.is_some_and(|r| r > 0.0))
            {
                return true;
            }
            if frame_has_backdrop_blur(&g.frame, effects) {
                return true;
            }
        }
    }
    false
}

/// Walks `frame` in paint order, keeping `canvas` synchronized with everything painted
/// so far, and splices a vector-clipped blurred backdrop `GroupItem` immediately before
/// each element with `backdrop_blur_pt > 0`.
fn splice_backdrop_blurs(
    frame: &mut Frame,
    canvas: &mut sk::Pixmap,
    ts: Transform,
    container: Container,
    active_mask: Option<&sk::Mask>,
    ctx: RenderCtx<'_>,
) -> bool {
    let mut batch: Vec<(Point, FrameItem)> = Vec::new();
    let mut out_items: Vec<(Point, FrameItem)> = Vec::with_capacity(frame.items().len());
    let mut changed = false;

    for (pos, item) in frame.items() {
        if let FrameItem::Group(g) = item {
            let own_fx = key_of(g.label)
                .and_then(|k| ctx.effects.get(&k))
                .filter(|e| e.needs_compositing());
            let child_has_blur = frame_has_backdrop_blur(&g.frame, ctx.effects);
            let child_has_comp = has_compositing(&g.frame, ctx.effects);

            if own_fx.is_none() && !child_has_blur && !child_has_comp {
                batch.push((*pos, item.clone()));
                out_items.push((*pos, item.clone()));
                continue;
            }

            flush_batch(canvas, &mut batch, frame.size(), ts, container, active_mask, ctx);

            let group_ts = ts
                .pre_concat(Transform::translate(pos.x, pos.y))
                .pre_concat(g.transform);
            let group_container = if g.frame.kind().is_hard() {
                Container { size: g.frame.size(), ts: group_ts }
            } else {
                container
            };

            match own_fx {
                None => {
                    let mask_storage = intersect_clip_mask(
                        canvas.width(),
                        canvas.height(),
                        g.clip.as_ref(),
                        group_ts,
                        ctx.pixel_per_pt,
                        active_mask,
                    );
                    let next_mask = mask_storage.as_ref().or(active_mask);

                    if child_has_blur {
                        let mut g_clone = g.clone();
                        if splice_backdrop_blurs(
                            &mut g_clone.frame,
                            canvas,
                            group_ts,
                            group_container,
                            next_mask,
                            ctx,
                        ) {
                            changed = true;
                        }
                        out_items.push((*pos, FrameItem::Group(g_clone)));
                    } else {
                        // Keep `canvas` accurate for any later backdrop-blur sibling.
                        composite_frame(
                            canvas,
                            &g.frame,
                            group_ts,
                            group_container,
                            next_mask,
                            ctx,
                        );
                        out_items.push((*pos, item.clone()));
                    }
                }
                Some(eff) => {
                    // Step 1: Capture, blur, apply to `canvas`, and splice behind `g`.
                    if let Some(blur_pt) = eff.backdrop_blur_pt.filter(|&r| r > 0.0) {
                        let backdrop_curve = resolve_backdrop_curve(eff, g);
                        if let Some(crop) = blur_backdrop_region(
                            canvas,
                            &backdrop_curve,
                            group_ts,
                            blur_pt,
                            ctx.pixel_per_pt,
                            active_mask,
                            true,
                        ) && let Some(backdrop_group) = build_pdf_backdrop_group(
                            g,
                            &backdrop_curve,
                            group_ts,
                            crop,
                            ctx.pixel_per_pt,
                        ) {
                            out_items.push((*pos, FrameItem::Group(backdrop_group)));
                            changed = true;
                        }
                    }

                    // Step 2: Advance `canvas` with `g`'s own content (and recurse if nested blurs exist).
                    if child_has_blur {
                        let mut g_clone = g.clone();
                        let sub_changed = splice_composited_group_children(
                            &mut g_clone,
                            canvas,
                            eff,
                            group_ts,
                            group_container,
                            active_mask,
                            ctx,
                        );
                        changed |= sub_changed;
                        out_items.push((*pos, FrameItem::Group(g_clone)));
                    } else {
                        composite_group_content(
                            canvas,
                            g,
                            eff,
                            group_ts,
                            group_container,
                            active_mask,
                            ctx,
                        );
                        out_items.push((*pos, item.clone()));
                    }
                }
            }
        } else {
            batch.push((*pos, item.clone()));
            out_items.push((*pos, item.clone()));
        }
    }

    flush_batch(canvas, &mut batch, frame.size(), ts, container, active_mask, ctx);

    if changed {
        let mut next = Frame::new(frame.size(), frame.kind());
        if frame.has_baseline() {
            next.set_baseline(frame.baseline());
        }
        next.push_multiple(out_items);
        *frame = next;
    }

    changed
}

/// Handles a composited group that itself contains nested `backdrop_blur` children
/// during PDF Pass 1, keeping the offscreen/direct canvas synchronized.
fn splice_composited_group_children(
    g: &mut GroupItem,
    canvas: &mut sk::Pixmap,
    eff: &Effect,
    group_ts: Transform,
    group_container: Container,
    active_mask: Option<&sk::Mask>,
    ctx: RenderCtx<'_>,
) -> bool {
    let opacity = eff.opacity.clamp(0.0, 1.0);
    let needs_offscreen =
        eff.blend.is_some_and(|b| !b.is_normal()) || eff.isolate || opacity < 1.0;

    if !needs_offscreen {
        let mask_storage = intersect_clip_mask(
            canvas.width(),
            canvas.height(),
            g.clip.as_ref(),
            group_ts,
            ctx.pixel_per_pt,
            active_mask,
        );
        let next_mask = mask_storage.as_ref().or(active_mask);
        return splice_backdrop_blurs(
            &mut g.frame,
            canvas,
            group_ts,
            group_container,
            next_mask,
            ctx,
        );
    }

    let cw = canvas.width();
    let ch = canvas.height();
    let Some((bx0, by0, bx1, by1)) = group_pixel_bounds(g, group_ts, ctx.pixel_per_pt, cw, ch)
    else {
        return false;
    };

    let bw = (bx1 - bx0) as u32;
    let bh = (by1 - by0) as u32;
    let Some(mut offscreen) = sk::Pixmap::new(bw, bh) else {
        return false;
    };

    let ppp = ctx.pixel_per_pt as f64;
    let off_shift = Transform::translate(Abs::pt(-(bx0 as f64) / ppp), Abs::pt(-(by0 as f64) / ppp));
    let off_ts = off_shift.pre_concat(group_ts);
    let off_container = Container {
        size: group_container.size,
        ts: off_shift.pre_concat(group_container.ts),
    };
    let local_clip_mask =
        intersect_clip_mask(bw, bh, g.clip.as_ref(), off_ts, ctx.pixel_per_pt, None);

    let sub_changed = splice_backdrop_blurs(
        &mut g.frame,
        &mut offscreen,
        off_ts,
        off_container,
        local_clip_mask.as_ref(),
        ctx,
    );

    if opacity > 0.0 {
        lay_over(canvas, (bx0, by0), &offscreen, opacity, to_sk_blend(eff.blend), active_mask);
    }

    sub_changed
}

/// Makes a picture of `crop` and wraps it in a `GroupItem` positioned and vector-clipped
/// in `g`'s local coordinate space so it aligns pixel-accurately behind `g` (even under
/// rotation, skew, scale, or bleed offsets).
fn build_pdf_backdrop_group(
    g: &GroupItem,
    backdrop_curve: &Curve,
    group_ts: Transform,
    crop: BlurredBackdropCrop,
    pixel_per_pt: f32,
) -> Option<GroupItem> {
    let inv_group_ts = group_ts.invert()?;
    let tw = crop.pixmap.width();
    let th = crop.pixmap.height();

    let all_opaque = crop.pixmap.pixels().iter().all(|p| p.alpha() == 255);
    let dyn_img = if all_opaque {
        let mut rgb = Vec::with_capacity((tw as usize) * (th as usize) * 3);
        for p in crop.pixmap.pixels() {
            rgb.push(p.red());
            rgb.push(p.green());
            rgb.push(p.blue());
        }
        image::DynamicImage::ImageRgb8(image::RgbImage::from_raw(tw, th, rgb)?)
    } else {
        let straight = crop.pixmap.take_demultiplied();
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_raw(tw, th, straight)?)
    };

    let img = Image::new(for_pdf(dyn_img, Smart::Auto, BARE)?, None, Smart::Auto);

    let ppp = pixel_per_pt as f64;
    let origin_canvas = Point::new(Abs::pt(crop.x0 as f64 / ppp), Abs::pt(crop.y0 as f64 / ppp));
    let img_size = Size::new(Abs::pt(tw as f64 / ppp), Abs::pt(th as f64 / ppp));

    let mut img_frame = Frame::soft(img_size);
    img_frame.push(Point::zero(), FrameItem::Image(img, img_size, Span::detached()));

    let mut img_group = GroupItem::new(img_frame);
    img_group.transform =
        inv_group_ts.pre_concat(Transform::translate(origin_canvas.x, origin_canvas.y));

    let mut backdrop_frame = Frame::soft(g.frame.size());
    backdrop_frame.push(Point::zero(), FrameItem::Group(img_group));

    let mut backdrop_group = GroupItem::new(backdrop_frame);
    backdrop_group.transform = g.transform;
    backdrop_group.clip = Some(backdrop_curve.clone());
    Some(backdrop_group)
}

/// Bottom-up conversion of blended / isolated / composited-opacity groups into `SvgImage`
/// so `typst-pdf` (`krilla-svg`) emits true PDF blend modes and isolated transparency groups.
fn convert_composited_groups_to_svg(frame: &mut Frame, effects: &HashMap<u64, Effect>) {
    if !has_compositing(frame, effects) {
        return;
    }

    frame.retain(|item| {
        if let FrameItem::Group(g) = item {
            // Process children first so nested compositing groups compose inside outer ones.
            convert_composited_groups_to_svg(&mut g.frame, effects);

            let Some(eff) = key_of(g.label).and_then(|k| effects.get(&k)) else {
                return true;
            };

            let opacity = eff.opacity.clamp(0.0, 1.0);
            let needs_svg_group = eff.blend.is_some_and(|b| !b.is_normal())
                || eff.isolate
                || (eff.needs_compositing() && opacity < 1.0);

            if !needs_svg_group {
                return true;
            }

            if opacity <= 0.0 {
                let mut empty = Frame::new(g.frame.size(), g.frame.kind());
                if g.frame.has_baseline() {
                    empty.set_baseline(g.frame.baseline());
                }
                g.frame = empty;
                return true;
            }

            if let Some(replacement) = group_frame_to_svg_frame(g, eff) {
                g.frame = replacement;
            }
        }
        true
    });
}

fn group_frame_to_svg_frame(g: &GroupItem, eff: &Effect) -> Option<Frame> {
    let mut item_bounds = BoundsPt::EMPTY;
    collect_frame_bounds(&g.frame, Transform::identity(), &mut item_bounds);
    if !item_bounds.is_valid() {
        return None;
    }

    let mut bounds = BoundsPt::EMPTY;
    let sz = g.frame.size();
    if sz.x > Abs::zero() || sz.y > Abs::zero() {
        bounds.include_rect(Point::zero(), sz.to_point(), Transform::identity());
    }
    if let Some(clip) = &g.clip {
        if let Some(cb) = curve_bounds_pt(clip, Transform::identity()) {
            bounds.union(cb);
        } else {
            bounds.union(item_bounds);
        }
    } else {
        bounds.union(item_bounds);
    }

    if !bounds.is_valid() {
        return None;
    }

    // Small safety pad so strokes/glyphs on the edge are never clipped by `krilla-svg`'s
    // SVG viewport clip; clamp size to >= 1pt to match `typst-svg`'s minimum viewBox size.
    let padded = bounds.expand(1.0);
    let min_x = padded.x0;
    let min_y = padded.y0;
    let bw = (padded.x1 - min_x).max(1.0);
    let bh = (padded.y1 - min_y).max(1.0);

    let mut mini_frame = Frame::soft(Size::new(Abs::pt(bw), Abs::pt(bh)));
    let inner = GroupItem::new(g.frame.clone());
    mini_frame.push(
        Point::new(Abs::pt(-min_x), Abs::pt(-min_y)),
        FrameItem::Group(inner),
    );

    let mini_page = Page {
        frame: mini_frame,
        bleed: Sides::default(),
        fill: Smart::Custom(None),
        numbering: None,
        supplement: Content::empty(),
        number: 1,
    };
    let raw_svg = crate::svg::svg(&mini_page, &typst_svg::SvgOptions::default());

    let attrs = svg_effect_attrs(eff, false);
    let wrapped_svg = if attrs.is_empty() {
        raw_svg
    } else {
        wrap_svg_body(&raw_svg, &attrs)
    };

    let svg_img = SvgImage::new(Bytes::new(wrapped_svg.into_bytes())).ok()?;

    let mut replacement = Frame::new(g.frame.size(), g.frame.kind());
    if g.frame.has_baseline() {
        replacement.set_baseline(g.frame.baseline());
    }
    replacement.push(
        Point::new(Abs::pt(min_x), Abs::pt(min_y)),
        FrameItem::Image(
            Image::new(svg_img, None, Smart::Auto),
            Size::new(Abs::pt(bw), Abs::pt(bh)),
            Span::detached(),
        ),
    );
    Some(replacement)
}

/// Wraps the visual body of a `typst-svg` document in `<g{attrs}>...</g>`, leaving all
/// trailing `<defs>...</defs>` blocks at the `<svg>` root.
fn wrap_svg_body(svg: &str, attrs: &str) -> String {
    let Some(open_end) = svg.find('>').map(|i| i + 1) else {
        return svg.to_string();
    };
    let Some(close_start) = svg.rfind("</svg>") else {
        return svg.to_string();
    };
    if open_end >= close_start {
        return svg.to_string();
    }

    let body_end = find_top_level_defs(svg, open_end, close_start).unwrap_or(close_start);
    let mut out = String::with_capacity(svg.len() + attrs.len() + 12);
    out.push_str(&svg[..open_end]);
    out.push_str("<g");
    out.push_str(attrs);
    out.push('>');
    out.push_str(&svg[open_end..body_end]);
    out.push_str("</g>");
    out.push_str(&svg[body_end..]);
    out
}

/// Locates the first `<defs` tag in `svg[start..end]` outside quoted XML attribute values.
fn find_top_level_defs(svg: &str, start: usize, end: usize) -> Option<usize> {
    let bytes = svg.as_bytes();
    let mut i = start;
    let mut in_quote: Option<u8> = None;

    while i < end {
        let b = bytes[i];
        if let Some(q) = in_quote {
            if b == q {
                in_quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' => {
                in_quote = Some(b);
                i += 1;
            }
            b'<' if svg[i..end].starts_with("<defs") => {
                let next = bytes.get(i + 5).copied();
                if matches!(next, Some(b'>' | b' ' | b'\t' | b'\n' | b'\r' | b'/')) {
                    return Some(i);
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

// ============================================================================
// Geometry, mask, color & blend-mode helpers
// ============================================================================

fn resolve_backdrop_curve(eff: &Effect, g: &GroupItem) -> Curve {
    if let Some(c) = eff.backdrop_clip.as_ref() {
        return c.clone();
    }
    if let Some(c) = g.clip.as_ref() {
        return c.clone();
    }
    let sz = g.frame.size();
    if sz.x > Abs::zero() && sz.y > Abs::zero() {
        return Curve::rect(sz);
    }
    let mut b = BoundsPt::EMPTY;
    collect_frame_bounds(&g.frame, Transform::identity(), &mut b);
    if b.is_valid() {
        let mut c = Curve::rect(Size::new(Abs::pt(b.x1 - b.x0), Abs::pt(b.y1 - b.y0)));
        c.translate(Point::new(Abs::pt(b.x0), Abs::pt(b.y0)));
        return c;
    }
    Curve::rect(sz)
}

fn group_pixel_bounds(
    g: &GroupItem,
    group_ts: Transform,
    pixel_per_pt: f32,
    cw: u32,
    ch: u32,
) -> Option<(i32, i32, i32, i32)> {
    let mut bounds = BoundsPt::EMPTY;
    collect_frame_bounds(&g.frame, group_ts, &mut bounds);
    if !bounds.is_valid() {
        return None;
    }
    if let Some(clip) = &g.clip
        && let Some(cb) = curve_bounds_pt(clip, group_ts)
    {
        bounds = bounds.intersect(cb)?;
    }
    bounds_to_canvas_px(bounds, pixel_per_pt, cw, ch, 2)
}

fn bounds_to_canvas_px(
    bounds: BoundsPt,
    pixel_per_pt: f32,
    cw: u32,
    ch: u32,
    pad_px: i32,
) -> Option<(i32, i32, i32, i32)> {
    if !bounds.is_valid() {
        return Some((0, 0, cw as i32, ch as i32));
    }
    let ppp = pixel_per_pt as f64;
    let bx0 = ((bounds.x0 * ppp).floor() as i32 - pad_px).clamp(0, cw as i32);
    let by0 = ((bounds.y0 * ppp).floor() as i32 - pad_px).clamp(0, ch as i32);
    let bx1 = ((bounds.x1 * ppp).ceil() as i32 + pad_px).clamp(0, cw as i32);
    let by1 = ((bounds.y1 * ppp).ceil() as i32 + pad_px).clamp(0, ch as i32);
    (bx0 < bx1 && by0 < by1).then_some((bx0, by0, bx1, by1))
}

fn collect_frame_bounds(frame: &Frame, ts: Transform, out: &mut BoundsPt) {
    for (pos, item) in frame.items() {
        collect_item_bounds(*pos, item, ts, out);
    }
}

fn collect_item_bounds(pos: Point, item: &FrameItem, ts: Transform, out: &mut BoundsPt) {
    match item {
        FrameItem::Group(g) => {
            let child_ts = ts
                .pre_concat(Transform::translate(pos.x, pos.y))
                .pre_concat(g.transform);
            let mut inner = BoundsPt::EMPTY;
            collect_frame_bounds(&g.frame, child_ts, &mut inner);
            if !inner.is_valid() {
                return;
            }
            if let Some(clip) = &g.clip
                && let Some(cb) = curve_bounds_pt(clip, child_ts)
            {
                if let Some(clipped) = inner.intersect(cb) {
                    out.union(clipped);
                }
            } else {
                out.union(inner);
            }
        }
        FrameItem::Text(text) => {
            let size = text.size;
            let metrics = text.font.metrics();
            let asc = metrics.ascender.at(size).max(size);
            let desc = metrics.descender.at(size).min(-size * 0.4);
            let stroke_pad = text
                .stroke
                .as_ref()
                .map(|s| s.thickness * 2.0)
                .unwrap_or(Abs::zero());
            let pad = size * 0.5 + stroke_pad;

            let mut x = Abs::zero();
            let mut min_x = Abs::zero();
            let mut max_x = Abs::zero();
            let mut min_y = Abs::zero();
            let mut max_y = Abs::zero();
            for g in &text.glyphs {
                let gx = x + g.x_offset.at(size);
                let gy = -g.y_offset.at(size);
                let adv = g.x_advance.at(size);
                min_x = min_x.min(gx).min(gx + adv);
                max_x = max_x.max(gx).max(gx + adv);
                min_y = min_y.min(gy);
                max_y = max_y.max(gy);
                x += adv;
            }

            let min = Point::new(pos.x + min_x - pad, pos.y + min_y - asc - pad);
            let max = Point::new(pos.x + max_x + pad, pos.y + max_y - desc + pad);
            out.include_rect(min, max, ts);
        }
        FrameItem::Shape(shape, _) => {
            let b = fast_shape_bbox(shape);
            let miter_pad = shape
                .stroke
                .as_ref()
                .map(|s| s.thickness * (s.miter_limit.get().min(10.0) * 0.5))
                .unwrap_or(Abs::zero());
            let min = Point::new(pos.x + b.min.x - miter_pad, pos.y + b.min.y - miter_pad);
            let max = Point::new(pos.x + b.max.x + miter_pad, pos.y + b.max.y + miter_pad);
            out.include_rect(min, max, ts);
        }
        FrameItem::Image(_, size, _) => {
            out.include_rect(pos, Point::new(pos.x + size.x, pos.y + size.y), ts);
        }
        FrameItem::Link(_, _) | FrameItem::Tag(_) => {}
    }
}

fn curve_bounds_pt(curve: &Curve, ts: Transform) -> Option<BoundsPt> {
    if curve.is_empty() {
        return None;
    }
    let shape = Shape {
        geometry: Geometry::Curve(curve.clone()),
        fill: None,
        fill_rule: FillRule::NonZero,
        stroke: None,
    };
    let b = fast_shape_bbox(&shape);
    let mut out = BoundsPt::EMPTY;
    out.include_rect(b.min, b.max, ts);
    out.is_valid().then_some(out)
}

fn intersect_clip_mask(
    width: u32,
    height: u32,
    clip: Option<&Curve>,
    ts: Transform,
    pixel_per_pt: f32,
    parent_mask: Option<&sk::Mask>,
) -> Option<sk::Mask> {
    let clip_curve = clip?;
    let ts_px = sk_transform_px(ts, pixel_per_pt);
    let path = typst_curve_to_skia_path(clip_curve).and_then(|p| p.transform(ts_px))?;

    if let Some(parent) = parent_mask {
        let mut mask = parent.clone();
        mask.intersect_path(&path, sk::FillRule::Winding, true, sk::Transform::identity());
        Some(mask)
    } else {
        let mut mask = sk::Mask::new(width, height)?;
        mask.fill_path(&path, sk::FillRule::Winding, true, sk::Transform::identity());
        Some(mask)
    }
}

#[inline]
fn to_sk_transform(t: &Transform) -> sk::Transform {
    sk::Transform::from_row(
        t.sx.get() as f32,
        t.ky.get() as f32,
        t.kx.get() as f32,
        t.sy.get() as f32,
        t.tx.to_pt() as f32,
        t.ty.to_pt() as f32,
    )
}

#[inline]
fn sk_transform_px(t: Transform, pixel_per_pt: f32) -> sk::Transform {
    sk::Transform::from_scale(pixel_per_pt, pixel_per_pt).pre_concat(to_sk_transform(&t))
}

#[inline]
fn to_sk_color(color: &Color) -> sk::Color {
    let rgb = color.to_rgb();
    sk::Color::from_rgba(rgb.red, rgb.green, rgb.blue, rgb.alpha).unwrap_or(sk::Color::TRANSPARENT)
}

#[inline]
fn to_sk_blend(blend: Option<BlendMode>) -> sk::BlendMode {
    match blend.unwrap_or(BlendMode::Normal) {
        BlendMode::Normal => sk::BlendMode::SourceOver,
        BlendMode::Multiply => sk::BlendMode::Multiply,
        BlendMode::Screen => sk::BlendMode::Screen,
        BlendMode::Overlay => sk::BlendMode::Overlay,
        BlendMode::Darken => sk::BlendMode::Darken,
        BlendMode::Lighten => sk::BlendMode::Lighten,
        BlendMode::ColorDodge => sk::BlendMode::ColorDodge,
        BlendMode::ColorBurn => sk::BlendMode::ColorBurn,
        BlendMode::HardLight => sk::BlendMode::HardLight,
        BlendMode::SoftLight => sk::BlendMode::SoftLight,
        BlendMode::Difference => sk::BlendMode::Difference,
        BlendMode::Exclusion => sk::BlendMode::Exclusion,
        BlendMode::Hue => sk::BlendMode::Hue,
        BlendMode::Saturation => sk::BlendMode::Saturation,
        BlendMode::Color => sk::BlendMode::Color,
        BlendMode::Luminosity => sk::BlendMode::Luminosity,
    }
}

fn fmt_num(v: f64) -> String {
    let s = format!("{v:.4}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-0" {
        "0".to_string()
    } else {
        s.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A number that looks random, from 0 to 255.
    fn noise(seed: &mut u32) -> u8 {
        *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (*seed >> 24) as u8
    }

    fn pixmap(w: u32, h: u32, mut pixel: impl FnMut(usize) -> [u8; 4]) -> sk::Pixmap {
        let mut out = sk::Pixmap::new(w, h).unwrap();
        for (i, px) in out.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *px = pixel(i);
        }
        out
    }

    #[track_caller]
    fn lays_as_tiny_skia_does(canvas: &sk::Pixmap, at: (i32, i32), layer: &sk::Pixmap, opacity: f32, mask: Option<&sk::Mask>) {
        let (mut ours, mut theirs) = (canvas.clone(), canvas.clone());
        lay_over(&mut ours, at, layer, opacity, sk::BlendMode::SourceOver, mask);
        let paint = sk::PixmapPaint { opacity, ..Default::default() };
        theirs.draw_pixmap(at.0, at.1, layer.as_ref(), &paint, sk::Transform::identity(), mask);
        assert!(ours == theirs, "a layer of {}x{} at {at:?}, opacity {opacity}, masked: {}", layer.width(), layer.height(), mask.is_some());
        assert!(ours != *canvas, "nothing was drawn");
    }

    #[test]
    fn every_colour_mixes_as_tiny_skia_has_it() {
        // Each value under each other value, at every fifth alpha.
        let canvas = pixmap(256, 256 * 52, |i| [i as u8, !(i as u8), (i as u8).rotate_left(3), 255]);
        let layer = pixmap(256, 256 * 52, |i| {
            let over = (i >> 8) as u8;
            [over, !over, over.rotate_left(3), (i >> 16) as u8 * 5]
        });
        lays_as_tiny_skia_does(&canvas, (0, 0), &layer, 1.0, None);
        lays_as_tiny_skia_does(&canvas, (0, 0), &layer, 0.35, None);
    }

    #[test]
    fn a_layer_is_laid_where_and_as_thick_as_it_should_be() {
        let mut seed = 1;
        let canvas = pixmap(90, 40, |_| std::array::from_fn(|_| noise(&mut seed)));
        let mut seed = 2;
        // Runs of empty and of opaque pixels among the mixed.
        let layer = pixmap(71, 30, |i| match i / 37 % 3 {
            0 => [0; 4],
            1 => [noise(&mut seed), noise(&mut seed), noise(&mut seed), 255],
            _ => {
                let alpha = noise(&mut seed);
                [noise(&mut seed), noise(&mut seed), noise(&mut seed)].map(|c| (c as u32 * alpha as u32 / 255) as u8).into_iter().chain([alpha]).collect::<Vec<_>>().try_into().unwrap()
            }
        });
        let mut mask = sk::Mask::new(90, 40).unwrap();
        for (i, m) in mask.data_mut().iter_mut().enumerate() {
            *m = match i / 29 % 3 {
                0 => 0,
                1 => 255,
                _ => noise(&mut seed),
            };
        }
        for at in [(0, 0), (19, 10), (3, 7)] {
            for opacity in [1.0, 0.999, 0.5, 0.1] {
                lays_as_tiny_skia_does(&canvas, at, &layer, opacity, None);
                lays_as_tiny_skia_does(&canvas, at, &layer, opacity, Some(&mask));
            }
        }
        // Wider than `tiny_skia` draws at once.
        let canvas = pixmap(8300, 3, |i| [i as u8, (i >> 8) as u8, 7, 255]);
        let layer = pixmap(8290, 2, |i| [(i % 90) as u8, 3, 80, 90]);
        lays_as_tiny_skia_does(&canvas, (9, 1), &layer, 1.0, None);
    }
}
