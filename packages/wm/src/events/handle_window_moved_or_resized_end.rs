use anyhow::Context;
use wm_common::{try_warn, FullscreenStateConfig, WindowState};

use super::drop_plan::DropPlan;
use crate::{
  commands::window::update_window_state,
  events::update_floating_window_position,
  models::{NonTilingWindow, WindowContainer},
  traits::{CommonGetters, WindowGetters},
  user_config::UserConfig,
  wm_state::WmState,
};

/// Commit the same placement shown during the drag, or resize a divider.
pub fn handle_window_moved_or_resized_end(
  window: &WindowContainer,
  state: &mut WmState,
  config: &UserConfig,
) -> anyhow::Result<()> {
  clear_drop_preview(state);
  let Some(active_drag) = window.active_drag() else {
    return Ok(());
  };

  match &window {
    WindowContainer::NonTilingWindow(window) => {
      let is_maximized = try_warn!(window.native().is_maximized());

      window.update_native_properties(|properties| {
        properties.is_maximized = is_maximized;
      });

      let nearest_monitor = state
        .nearest_monitor(&window.native())
        .context("Failed to get workspace of nearest monitor.")?;

      let should_fullscreen = window.should_fullscreen(
        &nearest_monitor
          .displayed_workspace()
          .context("No workspace.")?,
      )?;

      if !active_drag.is_from_floating {
        return match DropPlan::resolve(window, state, config)? {
          DropPlan::Maximize(_) => {
            finish_fullscreen(window, true, is_maximized, state, config)
          }
          DropPlan::Tile(slot) => slot.apply(window, state, config),
        };
      }
      if is_maximized || should_fullscreen {
        return finish_fullscreen(
          window,
          false,
          is_maximized,
          state,
          config,
        );
      }
      update_floating_window_position(
        window,
        window.native_properties().frame,
        &nearest_monitor,
        state,
      )?;
      window.set_active_drag(None);
    }
    WindowContainer::TilingWindow(window) => {
      tracing::info!(
        "Tiling window move/resize ended: {}",
        window.as_window_container()?
      );

      let frame = window.native_properties().frame;

      window.set_active_drag(None);
      super::resize_from_drag::resize_from_drag(
        window,
        &active_drag.initial_position,
        &frame,
        state,
      )?;
      // Force a redraw of the window to snap it back to its original
      // position. This is necessary when:
      // - The window is the only tiling window in the workspace.
      // - The window is not past the movement threshold for transitioning
      //   to floating while being dragged.
      // - Resizing in a direction that doesn't change the window's tiling
      //   size.
      state.pending_sync.queue_container_to_redraw(window.clone());
    }
  }

  Ok(())
}

/// Keep a native maximization or request one for a top-edge drop.
fn finish_fullscreen(
  window: &NonTilingWindow,
  maximize: bool,
  is_maximized: bool,
  state: &mut WmState,
  config: &UserConfig,
) -> anyhow::Result<()> {
  let fullscreen_state =
    if let WindowState::Fullscreen(fullscreen_state) = window.state() {
      fullscreen_state
    } else {
      config
        .value
        .window_behavior
        .state_defaults
        .fullscreen
        .clone()
    };

  let window = update_window_state(
    window.clone().into(),
    WindowState::Fullscreen(FullscreenStateConfig {
      maximized: maximize || is_maximized,
      ..fullscreen_state
    }),
    state,
    config,
  )?;

  window.set_active_drag(None);

  if is_maximized {
    // Dequeue the window from redraw if it's maximized, since the
    // window is already in the correct state.
    state
      .pending_sync
      .dequeue_container_from_redraw(window.clone());
  } else {
    // Force a redraw to snap the window to the monitor edges.
    // TODO: Skip redraw if it's already matches fullscreen frame.
    state.pending_sync.queue_container_to_redraw(window.clone());
  }

  Ok(())
}

/// Stop the drag-only timer and remove the overlay even on an aborted
/// drop.
pub fn clear_drop_preview(state: &mut WmState) {
  state.preview_window = None;
  #[cfg(target_os = "windows")]
  if state.preview_rect.take().is_some() {
    let _ = state.dispatcher.show_drop_preview(None);
  }
}

/// Sample the pointer even when Windows constrains the dragged frame at
/// a monitor edge. Repaint only when the resulting slot actually changes.
pub fn refresh_drop_preview(state: &mut WmState, config: &UserConfig) {
  #[cfg(not(target_os = "windows"))]
  let _ = (state, config);
  #[cfg(target_os = "windows")]
  {
    use wm_platform::MouseButton;

    let Some(WindowContainer::NonTilingWindow(window)) =
      &state.preview_window
    else {
      return clear_drop_preview(state);
    };
    if state.is_paused
      || window.is_detached()
      || window.active_drag().is_none()
      || !state.dispatcher.is_mouse_down(&MouseButton::Left)
    {
      return clear_drop_preview(state);
    }
    let rect = DropPlan::resolve(window, state, config)
      .ok()
      .map(|plan| plan.rect());
    if rect != state.preview_rect {
      state.preview_rect.clone_from(&rect);
      if let Err(err) = state.dispatcher.show_drop_preview(rect) {
        tracing::warn!("Could not display drop preview: {err}");
        clear_drop_preview(state);
      }
    }
  }
}
