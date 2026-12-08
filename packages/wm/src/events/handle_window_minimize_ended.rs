use tracing::info;
use wm_common::{try_warn, WindowState};
use wm_platform::NativeWindow;

use crate::{
  commands::window::update_window_state, traits::WindowGetters,
  user_config::UserConfig, wm_state::WmState,
};

pub fn handle_window_minimize_ended(
  native_window: &NativeWindow,
  state: &mut WmState,
  config: &UserConfig,
) -> anyhow::Result<()> {
  let found_window = state.window_from_native(native_window);

  // Update the window's state to not be minimized.
  if let Some(window) = found_window {
    let is_minimized = try_warn!(window.native().is_minimized());

    window.update_native_properties(|properties| {
      properties.is_minimized = is_minimized;
    });

    if !is_minimized && window.state() == WindowState::Minimized {
      info!("Window minimize ended: {window}");

      let target_state = window
        .prev_state()
        .unwrap_or(WindowState::default_from_config(&config.value));

      #[cfg(target_os = "windows")]
      let target_state =
        if state.nearest_monitor(native_window).is_some_and(|monitor| {
          native_window.frame().is_ok_and(|frame| {
            crate::models::app_fullscreen(
              native_window,
              &frame,
              &monitor.native_properties().bounds,
            )
          })
        }) {
          WindowState::Fullscreen(wm_common::FullscreenStateConfig {
            maximized: native_window.is_maximized()?,
            ..config
              .value
              .window_behavior
              .state_defaults
              .fullscreen
              .clone()
          })
        } else {
          target_state
        };

      update_window_state(window.clone(), target_state, state, config)?;
    }
  }

  Ok(())
}
