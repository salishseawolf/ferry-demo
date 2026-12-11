//! The little fireworks behind the cheapest way's fare (crate::fireworks
//! says what shows when): each canvas finder.rs put there, drawn each
//! frame while it's on screen. One canvas, not an element a spark: the
//! map draws every frame, and the browser restyles every animated element
//! each time it does.

use std::cell::Cell;

use wasm_bindgen::JsCast;
use web_sys::{CanvasRenderingContext2d, HtmlCanvasElement};

use crate::fireworks;

/// Decorations like these are drawn this many times a second, whatever
/// the map's frame rate: smooth enough at their speeds, for half the work.
const FPS: f64 = 30.0;

thread_local! {
    /// The last frame of `FPS` drawn, as a count from the clock's start.
    static DRAWN: Cell<i64> = const { Cell::new(-1) };
}

/// A spark's width and its head's (CSS px), and how far its glow spreads.
const SPARK_PX: f64 = 2.0;
const HEAD_PX: f64 = 1.3;
const GLOW_PX: f64 = 3.0;

/// Draws every fireworks canvas on screen at `time_ms` (a frame's
/// timestamp), if it's a new frame of `FPS`. A hidden one (reduced
/// motion, a closed planner) has no size, and is left be.
pub(super) fn draw(time_ms: f64) {
    // Every other of the map's frames, at 60 a second: a frame of FPS is
    // drawn once, at its start.
    let frame = (time_ms / 1000.0 * FPS).floor() as i64;
    if DRAWN.replace(frame) == frame {
        return;
    }
    let time_ms = frame as f64 * 1000.0 / FPS;
    let Some(window) = web_sys::window() else {
        return;
    };
    let Some(found) =
        (window.document()).and_then(|d| d.query_selector_all("canvas.fireworks").ok())
    else {
        return;
    };
    if found.length() == 0 {
        return;
    }
    let view_h = window
        .inner_height()
        .ok()
        .and_then(|h| h.as_f64())
        .unwrap_or(0.0);
    let dpr = window.device_pixel_ratio();
    let (flashes, sparks) = fireworks::at(time_ms / 1000.0);
    for i in 0..found.length() {
        let Some(canvas) = found
            .get(i)
            .and_then(|n| n.dyn_into::<HtmlCanvasElement>().ok())
        else {
            continue;
        };
        let rect = canvas.get_bounding_client_rect();
        if rect.width() == 0.0 || rect.bottom() < 0.0 || rect.top() > view_h {
            continue;
        }
        let (w, h) = (rect.width(), rect.height());
        let (pw, ph) = ((w * dpr).round() as u32, (h * dpr).round() as u32);
        if canvas.width() != pw || canvas.height() != ph {
            canvas.set_width(pw);
            canvas.set_height(ph);
        }
        let Some(ctx) = (canvas.get_context("2d").ok().flatten())
            .and_then(|c| c.dyn_into::<CanvasRenderingContext2d>().ok())
        else {
            continue;
        };
        // From the price's middle, in CSS px.
        let _ = ctx.set_transform(1.0, 0.0, 0.0, 1.0, 0.0, 0.0);
        ctx.clear_rect(0.0, 0.0, f64::from(pw), f64::from(ph));
        let _ = ctx.set_transform(dpr, 0.0, 0.0, dpr, w / 2.0 * dpr, h / 2.0 * dpr);
        paint(&ctx, &flashes, &sparks);
    }
}

fn paint(
    ctx: &CanvasRenderingContext2d,
    flashes: &[fireworks::Flash],
    sparks: &[fireworks::Spark],
) {
    ctx.set_shadow_blur(GLOW_PX);
    // Each flash: white at its heart, its color round it, fading out.
    for f in flashes {
        let (x, y) = f.at;
        let Ok(glow) = ctx.create_radial_gradient(x, y, 0.0, x, y, f.radius) else {
            continue;
        };
        let _ = glow.add_color_stop(0.0, "#ffffff");
        let _ = glow.add_color_stop(0.4, f.color);
        let _ = glow.add_color_stop(1.0, "rgba(255, 255, 255, 0)");
        ctx.set_global_alpha(f.alpha);
        ctx.set_shadow_color(f.color);
        ctx.set_fill_style_canvas_gradient(&glow);
        ctx.begin_path();
        let _ = ctx.arc(x, y, f.radius, 0.0, std::f64::consts::TAU);
        ctx.fill();
    }
    // Each spark: a trail fading in from its end to its head.
    ctx.set_line_width(SPARK_PX);
    ctx.set_line_cap("round");
    for s in sparks {
        let ((hx, hy), (tx, ty)) = (s.head, s.tail);
        ctx.set_global_alpha(s.alpha);
        ctx.set_shadow_color(s.color);
        if (hx, hy) != (tx, ty) {
            let trail = ctx.create_linear_gradient(tx, ty, hx, hy);
            let _ = trail.add_color_stop(0.0, "rgba(255, 255, 255, 0)");
            let _ = trail.add_color_stop(1.0, s.color);
            ctx.set_stroke_style_canvas_gradient(&trail);
            ctx.begin_path();
            ctx.move_to(tx, ty);
            ctx.line_to(hx, hy);
            ctx.stroke();
        }
        ctx.set_fill_style_str(s.color);
        ctx.begin_path();
        let _ = ctx.arc(hx, hy, HEAD_PX, 0.0, std::f64::consts::TAU);
        ctx.fill();
    }
    ctx.set_global_alpha(1.0);
    ctx.set_shadow_blur(0.0);
}
