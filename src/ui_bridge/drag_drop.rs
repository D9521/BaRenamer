//! Native OS window hooks via Slint's `winit_030` accessor:
//! - Drag-and-Drop (`WindowEvent::DroppedFile`)
//! - Live Window Geometry persistence (`Resized`, `Moved`, `CloseRequested`, restore on startup)

use barenamer::core::config::AppConfig;
use slint::winit_030::winit::dpi::{LogicalSize, PhysicalPosition};
use slint::winit_030::winit::event::WindowEvent;
use slint::winit_030::{EventResult, WinitWindowAccessor};
use slint::{ComponentHandle, LogicalSize as SlintLogicalSize, Window};
use std::path::PathBuf;

/// Captured window geometry snapshot.
#[derive(Debug, Clone, Copy)]
pub struct WindowGeometry {
    pub width: f32,
    pub height: f32,
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub maximized: bool,
}

/// Restores saved window width, height, position (clamped to valid monitors), and maximized state.
pub fn apply_saved_window_geometry<C: ComponentHandle>(app: &C, config: &AppConfig) {
    if !config.remember_window_geometry {
        return;
    }
    let (w, h, _left) = config.sanitized_dimensions();
    let window: &Window = app.window();
    window.set_size(SlintLogicalSize::new(w, h));

    let saved_x = config.window_x;
    let saved_y = config.window_y;
    let saved_max = config.window_maximized;

    let _ = window.with_winit_window(|winit_win| {
        if let Some(_applied) =
            winit_win.request_inner_size(LogicalSize::new(f64::from(w), f64::from(h)))
        {}
        if let (Some(px), Some(py)) = (saved_x, saved_y) {
            // Clamp to a sane visible range so disconnecting a secondary monitor never hides the window.
            let visible = winit_win.available_monitors().any(|m| {
                let pos = m.position();
                let sz = m.size();
                let mon_w = i32::try_from(sz.width).unwrap_or(i32::MAX);
                let mon_h = i32::try_from(sz.height).unwrap_or(i32::MAX);
                px >= pos.x.saturating_sub(100)
                    && px <= pos.x.saturating_add(mon_w).saturating_sub(120)
                    && py >= pos.y.saturating_sub(20)
                    && py <= pos.y.saturating_add(mon_h).saturating_sub(120)
            });
            if visible {
                winit_win.set_outer_position(PhysicalPosition::new(px, py));
            }
        }
        if saved_max {
            winit_win.set_maximized(true);
        }
    });
}

/// Installs native Windows file/folder drop + geometry tracking + minimize/hide cache trim
/// + close guard hooks on `window`.
pub fn attach_window_hooks<C, FDrop, FGeom, FMin, FClose>(
    app: &C,
    on_dropped: FDrop,
    on_geometry: FGeom,
    on_minimized: FMin,
    on_close: FClose,
) where
    C: ComponentHandle,
    FDrop: Fn(PathBuf) + 'static,
    FGeom: Fn(WindowGeometry) + 'static,
    FMin: Fn() + 'static,
    FClose: Fn() -> bool + 'static,
{
    let window: &Window = app.window();
    window.on_winit_window_event(move |slint_win, event| match event {
        WindowEvent::DroppedFile(path) => {
            on_dropped(path.clone());
            EventResult::PreventDefault
        }
        WindowEvent::Occluded(true) => {
            on_minimized();
            EventResult::Propagate
        }
        WindowEvent::Resized(size) => {
            if size.width == 0 || size.height == 0 || slint_win.is_minimized() {
                on_minimized();
                return EventResult::Propagate;
            }
            emit_window_geometry(slint_win, &on_geometry);
            EventResult::Propagate
        }
        WindowEvent::Moved(_) => {
            if !slint_win.is_minimized() {
                emit_window_geometry(slint_win, &on_geometry);
            }
            EventResult::Propagate
        }
        WindowEvent::CloseRequested => {
            if on_close() {
                EventResult::Propagate
            } else {
                EventResult::PreventDefault
            }
        }
        _ => EventResult::Propagate,
    });
}

fn emit_window_geometry<FGeom: Fn(WindowGeometry)>(slint_win: &Window, on_geometry: &FGeom) {
    let maximized = slint_win.is_maximized();
    let scale = slint_win.scale_factor().max(0.5);
    let inner = slint_win.size();
    #[expect(
        clippy::cast_precision_loss,
        reason = "window pixel dimensions are well within exact f32 mantissa range"
    )]
    let (logical_w, logical_h) = (inner.width as f32 / scale, inner.height as f32 / scale);
    let pos = slint_win.position();
    on_geometry(WindowGeometry {
        width: logical_w,
        height: logical_h,
        x: Some(pos.x),
        y: Some(pos.y),
        maximized,
    });
}
