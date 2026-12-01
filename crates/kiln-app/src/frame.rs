//! The window's saved position and size, so it reopens where it was left.

use gpui::{point, px, size, App, Bounds, DisplayId, Pixels, Size, WindowBounds};
use kiln_core::settings::WindowFrame;

/// Size of a window that has no usable saved frame.
const DEFAULT_SIZE: (f32, f32) = (1280., 800.);

/// The smallest window that still fits the sidebar beside a usable thread.
const MIN_SIZE: (f32, f32) = (720., 480.);

/// The smallest window Kiln opens.
pub fn min_size() -> Size<Pixels> {
    size(px(MIN_SIZE.0), px(MIN_SIZE.1))
}

/// Whether a frame can belong to a real window. Kiln asks the platform for no
/// window smaller than [`min_size`], so a smaller frame is not one: Windows
/// answers for a window that is already being torn down with the remains of
/// its border.
fn usable(frame: &WindowFrame) -> bool {
    frame.width >= MIN_SIZE.0 as u32 && frame.height >= MIN_SIZE.1 as u32
}

/// The frame to remember, or `None` when the platform reported something too
/// small to be a window. Saving that would reopen Kiln as a speck in the
/// corner of the screen.
pub fn from_window(bounds: WindowBounds) -> Option<WindowFrame> {
    let (WindowBounds::Windowed(bounds)
    | WindowBounds::Maximized(bounds)
    | WindowBounds::Fullscreen(bounds)) = bounds;
    let frame = WindowFrame {
        x: f32::from(bounds.origin.x).round() as i32,
        y: f32::from(bounds.origin.y).round() as i32,
        width: f32::from(bounds.size.width).round().max(0.) as u32,
        height: f32::from(bounds.size.height).round().max(0.) as u32,
    };
    usable(&frame).then_some(frame)
}

/// The saved frame when its center is still on a display, otherwise a
/// default window centered on the primary display. Also returns the display
/// to open on: Windows places a window only on the display it is opened
/// for, so a frame saved on another monitor needs that monitor named.
pub fn restore(saved: Option<WindowFrame>, cx: &App) -> (Bounds<Pixels>, Option<DisplayId>) {
    if let Some(frame) = saved.filter(usable) {
        let bounds = Bounds::new(
            point(px(frame.x as f32), px(frame.y as f32)),
            size(px(frame.width as f32), px(frame.height as f32)),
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
        assert_eq!(
            from_window(WindowBounds::Maximized(bounds)),
            Some(WindowFrame { x: -1440, y: 80, width: 1100, height: 721 })
        );
    }

    #[test]
    fn the_remains_of_a_closing_window_are_not_remembered() {
        let border = Bounds::new(point(px(8.), px(19.)), size(px(1.), px(1.)));
        assert_eq!(from_window(WindowBounds::Windowed(border)), None);
    }

    #[test]
    fn a_frame_too_small_to_be_a_window_is_not_restored() {
        let torn_down = WindowFrame { x: 8, y: 19, width: 1, height: 1 };
        assert!(!usable(&torn_down));
        assert!(usable(&WindowFrame { x: -1820, y: 496, width: 1186, height: 684 }));
    }
}
