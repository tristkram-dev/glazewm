use wm_platform::{NativeWindow, Rect};
#[cfg(target_os = "windows")]
use wm_platform::{NativeWindowWindowsExt, RectDelta};

#[cfg(target_os = "windows")]
pub fn app_fullscreen(
  native: &NativeWindow,
  frame: &Rect,
  monitor: &Rect,
) -> bool {
  fullscreen_bounds(
    frame,
    monitor,
    !native.has_window_style(wm_platform::WS_CAPTION),
    || native.frame_with_shadows().ok(),
  )
}

#[cfg(target_os = "windows")]
fn fullscreen_bounds(
  frame: &Rect,
  monitor: &Rect,
  borderless: bool,
  outer: impl FnOnce() -> Option<Rect>,
) -> bool {
  if !borderless {
    return false;
  }
  // Allow one pixel of DWM rounding and the invisible overhang of a
  // maximized popup. Exclude windows spanning several displays.
  let close = |a: i32, b: i32| a.abs_diff(b) <= 32;
  let covers = frame.contains_rect(&monitor.inset(1))
    && close(frame.left, monitor.left)
    && close(frame.right, monitor.right)
    && close(frame.top, monitor.top)
    && close(frame.bottom, monitor.bottom);
  // DWM can still report the previous frame during a video mode change.
  // Only accept an exact Win32 match as independent evidence.
  covers || outer().as_ref() == Some(monitor)
}

#[derive(Debug, Clone)]
pub struct NativeWindowProperties {
  pub title: String,
  #[cfg(target_os = "windows")]
  pub class_name: String,
  pub process_name: String,
  pub frame: Rect,
  pub is_minimized: bool,
  pub is_maximized: bool,
  pub is_resizable: bool,
  #[cfg(target_os = "windows")]
  pub shadow_borders: RectDelta,
}

impl TryFrom<&NativeWindow> for NativeWindowProperties {
  type Error = anyhow::Error;

  fn try_from(native_window: &NativeWindow) -> Result<Self, Self::Error> {
    Ok(Self {
      title: native_window.title()?,
      #[cfg(target_os = "windows")]
      class_name: native_window.class_name()?,
      process_name: native_window.process_name()?,
      frame: native_window.frame()?,
      is_minimized: native_window.is_minimized()?,
      is_maximized: native_window.is_maximized()?,
      is_resizable: native_window.is_resizable()?,
      #[cfg(target_os = "windows")]
      shadow_borders: native_window.shadow_borders()?,
    })
  }
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
  use super::*;

  fn covers_monitor(
    frame: &Rect,
    monitor: &Rect,
    borderless: bool,
  ) -> bool {
    fullscreen_bounds(frame, monitor, borderless, || None)
  }

  #[test]
  fn stale_compositor_frame_requires_exact_native_bounds() {
    let screen = Rect::from_xy(0, 0, 2560, 1440);
    let stale = Rect::from_xy(2, 0, 2494, 1422);
    assert!(fullscreen_bounds(&stale, &screen, true, || Some(
      screen.clone()
    )));
    assert!(!fullscreen_bounds(&stale, &screen, true, || Some(
      screen.inset(2)
    )));
    assert!(!fullscreen_bounds(&stale, &screen, false, || Some(
      screen.clone()
    )));
    assert!(fullscreen_bounds(&screen, &screen, true, || panic!(
      "unnecessary second query"
    )));
  }
  #[test]
  fn distinguish_monitor_from_work_area_and_normal_maximize() {
    let screen = Rect::from_xy(0, 0, 2560, 1440);
    assert!(covers_monitor(&screen, &screen, true));
    assert!(covers_monitor(
      &Rect::from_xy(-7, 0, 2574, 1447),
      &screen,
      true
    ));
    assert!(!covers_monitor(&screen, &screen, false));
    assert!(!covers_monitor(
      &Rect::from_xy(48, 0, 2512, 1440),
      &screen,
      true
    ));
    assert!(!covers_monitor(
      &Rect::from_xy(1306, 4, 1250, 1422),
      &screen,
      true
    ));
    assert!(!covers_monitor(
      &Rect::from_xy(-2560, 0, 5120, 1440),
      &screen,
      true
    ));
    let other = Rect::from_xy(-1920, 80, 1920, 1080);
    assert!(covers_monitor(&other.inset(1), &other, true));
    assert!(!covers_monitor(&other.inset(2), &other, true));
  }
}
