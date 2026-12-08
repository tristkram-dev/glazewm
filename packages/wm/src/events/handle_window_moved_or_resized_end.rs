use anyhow::Context;
use wm_common::{FullscreenStateConfig, WindowState};

use super::drop_plan::{DropPlan, Slot};
use crate::{
  commands::{
    container::set_focused_descendant,
    window::{move_window_to_workspace, update_window_state},
  },
  events::update_floating_window_position,
  models::{NonTilingWindow, WindowContainer, Workspace, WorkspaceTarget},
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
  if let Err(err) = finish_drag(window, state, config) {
    tracing::warn!("Could not finish drag, restoring window: {err:#}");
    cancel_drag(window, state, config)?;
  }
  Ok(())
}

/// A paused manager can miss the native end event. Restore temporary
/// tiles while the original insertion target is still available.
pub fn cancel_active_drags(
  state: &mut WmState,
  config: &UserConfig,
) -> anyhow::Result<()> {
  clear_drop_preview(state);
  for window in state.windows() {
    cancel_drag(&window, state, config)?;
  }
  Ok(())
}

fn cancel_drag(
  window: &WindowContainer,
  state: &mut WmState,
  config: &UserConfig,
) -> anyhow::Result<()> {
  let Some(drag) = window.active_drag() else {
    return Ok(());
  };
  if window.is_detached() {
    return Ok(());
  }
  let restored = if !drag.is_from_floating
    && matches!(window.state(), WindowState::Floating(_))
  {
    if let Some(floating) = window.as_non_tiling_window() {
      if let Some(slot) = Slot::cancelled_pair(floating) {
        return slot.apply(floating, state, config);
      }
    }
    update_window_state(window.clone(), WindowState::Tiling, state, config)
  } else {
    Ok(window.clone())
  };
  window.set_active_drag(None);
  let restored = restored?;
  restored.set_active_drag(None);
  state.pending_sync.queue_container_to_redraw(restored);
  Ok(())
}

fn finish_drag(
  window: &WindowContainer,
  state: &mut WmState,
  config: &UserConfig,
) -> anyhow::Result<()> {
  let Some(active_drag) = window.active_drag() else {
    return Ok(());
  };

  match &window {
    WindowContainer::NonTilingWindow(window) => {
      let is_maximized = window.native().is_maximized()?;

      window.update_native_properties(|properties| {
        properties.is_maximized = is_maximized;
      });

      if !active_drag.is_from_floating {
        let point = state.dispatcher.cursor_position()?;
        return match DropPlan::resolve(window, state, config, &point)? {
          DropPlan::Maximize(workspace, _) => {
            maximize_on(window, &workspace, is_maximized, state, config)
          }
          DropPlan::Tile(slot) => slot.apply(window, state, config),
        };
      }
      let nearest_monitor = state
        .nearest_monitor(&window.native())
        .context("Failed to get workspace of nearest monitor.")?;

      let should_fullscreen = window.should_fullscreen(
        &nearest_monitor
          .displayed_workspace()
          .context("No workspace.")?,
      )?;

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
      state.pending_sync.queue_container_to_redraw(window.clone());
      super::resize_from_drag::resize_from_drag(
        window,
        &active_drag.initial_position,
        &frame,
        state,
      )?;
    }
  }

  Ok(())
}

fn maximize_on(
  window: &NonTilingWindow,
  target: &Workspace,
  already_maximized: bool,
  state: &mut WmState,
  config: &UserConfig,
) -> anyhow::Result<()> {
  let source = window.workspace().context("Missing drag workspace.")?;
  let changed = source.id() != target.id();
  if changed {
    let focused = window.has_focus(None);
    move_window_to_workspace(
      window.clone().into(),
      WorkspaceTarget::Name(target.config().name),
      state,
      config,
    )?;
    if focused {
      set_focused_descendant(&window.clone().into(), None);
      state.pending_sync.queue_focus_change();
    }
  }
  // Even an already maximized window needs positioning on a new monitor.
  finish_fullscreen(
    window,
    true,
    already_maximized && !changed,
    state,
    config,
  )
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
  state.preview_point = None;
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
    // Always check button release above. Only skip geometry when both
    // the pointer and the layout are unchanged. Release resolves afresh.
    let point = state.dispatcher.cursor_position().ok();
    let key = point.as_ref().map(|p| (p.x, p.y));
    if key.is_some() && key == state.preview_point {
      return;
    }
    let rect = point
      .and_then(|p| DropPlan::resolve(window, state, config, &p).ok())
      .map(|plan| plan.rect());
    state.preview_point = if rect.is_some() { key } else { None };
    if rect != state.preview_rect {
      state.preview_rect.clone_from(&rect);
      if let Err(err) = state.dispatcher.show_drop_preview(rect) {
        tracing::warn!("Could not display drop preview: {err}");
        clear_drop_preview(state);
      }
    }
  }
}
