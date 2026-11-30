//! The window's saved position and size, so it reopens where it was left.

use gpui::{point, px, size, App, Bounds, DisplayId, Pixels, Size, WindowBounds};
use kiln_core::settings::WindowFrame;

/// Size of a window that has no usable saved frame.
const DEFAULT_SIZE: (f32, f32) = (1280., 800.);

/// The smallest window that still fits the sidebar beside a usable thread.
pub fn min_size() -> Size<Pixels> {
    size(px(720.), px(480.))
}

pub fn from_window(bounds: WindowBounds) -> WindowFrame {
    let (WindowBounds::Windowed(bounds)
    | WindowBounds::Maximized(bounds)
    | WindowBounds::Fullscreen(bounds)) = bounds;
    WindowFrame {
        x: f32::from(bounds.origin.x).round() as i32,
        y: f32::from(bounds.origin.y).round() as i32,
        width: f32::from(bounds.size.width).round().max(1.) as u32,
        height: f32::from(bounds.size.height).round().max(1.) as u32,
    }
}

/// The saved frame when its center is still on a display, otherwise a
/// default window centered on the primary display. Also returns the display
/// to open on: Windows places a window only on the display it is opened
/// for, so a frame saved on another monitor needs that monitor named.
pub fn restore(saved: Option<WindowFrame>, cx: &App) -> (Bounds<Pixels>, Option<DisplayId>) {
    if let Some(frame) = saved {
        let bounds = Bounds::new(
            point(px(frame.x as f32), px(frame.y as f32)),
            size(
                px(frame.width as f32).max(min_size().width),
                px(frame.height as f32).max(min_size().height),
            ),
        );
        let center = bounds.center();
        if let Some(display) = cx
            .displays()
            .into_iter()
            .find(|display| display.bounds().contains(&center))
        {
            // On macOS the bounds are global, and naming a display would
            // make them relative to that display instead.
            return (bounds, cfg!(windows).then(|| display.id()));
        }
    }
    (
        Bounds::centered(None, size(px(DEFAULT_SIZE.0), px(DEFAULT_SIZE.1)), cx),
        None,
    )
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_maximized_window_saves_its_restore_frame() {
        let bounds = Bounds::new(point(px(-1440.4), px(80.)), size(px(1100.), px(720.6)));
        let frame = from_window(WindowBounds::Maximized(bounds));
        assert_eq!(
            frame,
            WindowFrame {
                x: -1440,
                y: 80,
                width: 1100,
                height: 721
            }
        );
    }
}
