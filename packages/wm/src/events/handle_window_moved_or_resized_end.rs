use anyhow::Context;
use wm_common::{
  try_warn, FullscreenStateConfig, TilingDirection, WindowState,
};
use wm_platform::{Point, Rect};

use crate::{
  commands::{
    container::{move_container_within_tree, wrap_in_split_container},
    window::update_window_state,
  },
  events::update_floating_window_position,
  models::{
    DirectionContainer, InsertionTarget, NonTilingWindow, SplitContainer,
    TilingContainer, WindowContainer, Workspace,
  },
  traits::{
    CommonGetters, PositionGetters, TilingDirectionGetters, WindowGetters,
  },
  user_config::UserConfig,
  wm_state::WmState,
};

/// Handles the event for when a window is finished being moved or resized
/// by the user (e.g. via the window's drag handles).
///
/// This resizes the window if it's a tiling window and attach a dragged
/// floating window.
///
/// TODO: Move this to a better location - maybe a new `active_drag_ext`
/// mod.
pub fn handle_window_moved_or_resized_end(
  window: &WindowContainer,
  state: &mut WmState,
  config: &UserConfig,
) -> anyhow::Result<()> {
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

      // A tile temporarily floats while moving. Its frame can cover the
      // workspace even when the pointer is nowhere near the top edge.
      let moving_tile = !active_drag.is_from_floating
        && active_drag.operation
          == Some(wm_common::ActiveDragOperation::Move);
      let edge = if moving_tile {
        let (workspace, edge) = drop_target(state, &nearest_monitor)?;
        if matches!(edge, Some(DropPosition::Left | DropPosition::Right)) {
          window.set_active_drag(None);
          return drop_at_side(
            window,
            &workspace,
            edge == Some(DropPosition::Left),
            state,
            config,
          );
        }
        edge
      } else {
        None
      };
      let maximize = edge == Some(DropPosition::Top);
      if maximize || (!moving_tile && (is_maximized || should_fullscreen))
      {
        return finish_fullscreen(
          window,
          maximize,
          is_maximized,
          state,
          config,
        );
      }

      if active_drag.is_from_floating {
        update_floating_window_position(
          window,
          window.native_properties().frame,
          &nearest_monitor,
          state,
        )?;
        window.set_active_drag(None);
      } else {
        // Window is a temporary floating window that should be
        // reverted back to tiling.
        let window = drop_as_tiling_window(window, state, config)?;
        window.set_active_drag(None);
      }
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

/// Handles transition from temporary floating window to tiling window on
/// drag end.
#[allow(clippy::too_many_lines)]
fn drop_as_tiling_window(
  moved_window: &NonTilingWindow,
  state: &mut WmState,
  config: &UserConfig,
) -> anyhow::Result<WindowContainer> {
  tracing::info!(
    "Tiling window drag ended: {}",
    moved_window.as_window_container()?
  );

  let mouse_pos = state.dispatcher.cursor_position()?;
  let mouse_workspace = state
    .monitor_at_point(&mouse_pos)
    .and_then(|monitor| monitor.displayed_workspace())
    .or_else(|| moved_window.workspace())
    .context("Couldn't find workspace for window drop.")?;

  // Get the workspace, split containers, and other windows under the
  // dragged window.
  let containers_at_pos = state
    .containers_at_point(&mouse_workspace.clone().into(), &mouse_pos)
    .into_iter()
    .filter(|container| container.id() != moved_window.id());

  // Get the deepest direction container under the dragged window.
  let target_parent: DirectionContainer = containers_at_pos
    .filter_map(|container| container.as_direction_container().ok())
    .fold(mouse_workspace.into(), |acc, container| {
      if container.ancestors().count() > acc.ancestors().count() {
        container
      } else {
        acc
      }
    });

  // If the target parent has no children (i.e. an empty workspace), then
  // add the window directly.
  if target_parent.tiling_children().count() == 0 {
    move_container_within_tree(
      &moved_window.clone().into(),
      &target_parent.clone().into(),
      0,
      state,
    )?;

    moved_window.set_insertion_target(None);

    return update_window_state(
      moved_window.as_window_container()?,
      WindowState::Tiling,
      state,
      config,
    );
  }

  let nearest_container = target_parent
    .children()
    .into_iter()
    .filter_map(|container| container.as_tiling_container().ok())
    .try_fold(None, |acc: Option<TilingContainer>, container| match acc {
      Some(acc) => {
        let is_nearer = acc.to_rect()?.distance_to_point(&mouse_pos)
          < container.to_rect()?.distance_to_point(&mouse_pos);

        anyhow::Ok(Some(if is_nearer { acc } else { container }))
      }
      None => Ok(Some(container)),
    })?
    .context("No nearest container.")?;

  let tiling_direction = target_parent.tiling_direction();
  let drop_position =
    drop_position(&mouse_pos, &nearest_container.to_rect()?);

  let moved_window = update_window_state(
    moved_window.clone().into(),
    WindowState::Tiling,
    state,
    config,
  )?;

  let should_split = nearest_container.is_tiling_window()
    && match tiling_direction {
      TilingDirection::Horizontal => {
        drop_position == DropPosition::Top
          || drop_position == DropPosition::Bottom
      }
      TilingDirection::Vertical => {
        drop_position == DropPosition::Left
          || drop_position == DropPosition::Right
      }
    };

  if should_split {
    let split_container = SplitContainer::new(
      tiling_direction.inverse(),
      config.value.gaps.clone(),
    );

    wrap_in_split_container(
      &split_container,
      &target_parent.clone().into(),
      &[nearest_container],
    )?;

    let target_index = match drop_position {
      DropPosition::Top | DropPosition::Left => 0,
      _ => 1,
    };

    move_container_within_tree(
      &moved_window.clone().into(),
      &split_container.into(),
      target_index,
      state,
    )?;
  } else {
    let target_index = match drop_position {
      DropPosition::Top | DropPosition::Left => nearest_container.index(),
      _ => nearest_container.index() + 1,
    };

    move_container_within_tree(
      &moved_window.clone().into(),
      &target_parent.clone().into(),
      target_index,
      state,
    )?;
  }

  state.pending_sync.queue_container_to_redraw(target_parent);

  Ok(moved_window)
}

/// Represents where the window was dropped over another.
#[derive(Debug, Clone, PartialEq)]
enum DropPosition {
  Top,
  Bottom,
  Left,
  Right,
}

/// Gets the drop position for a window based on the mouse position.
///
/// This approach divides the window rect into an "X", creating four
/// triangular quadrants, to determine which side the cursor is closest to.
fn drop_position(mouse_pos: &Point, rect: &Rect) -> DropPosition {
  let delta_x = mouse_pos.x - rect.center_point().x;
  let delta_y = mouse_pos.y - rect.center_point().y;

  if delta_x.abs() > delta_y.abs() {
    // Window is in the left or right triangle.
    if delta_x > 0 {
      DropPosition::Right
    } else {
      DropPosition::Left
    }
  } else {
    // Window is in the top or bottom triangle.
    if delta_y > 0 {
      DropPosition::Bottom
    } else {
      DropPosition::Top
    }
  }
}

/// Resolve the destination from the pointer, including on a second
/// monitor.
fn drop_target(
  state: &WmState,
  fallback: &crate::models::Monitor,
) -> anyhow::Result<(Workspace, Option<DropPosition>)> {
  let cursor = state.dispatcher.cursor_position()?;
  let monitor = state
    .monitor_at_point(&cursor)
    .unwrap_or_else(|| fallback.clone());
  let workspace = monitor
    .displayed_workspace()
    .context("No drop workspace.")?;
  let edge = screen_edge(
    &cursor,
    &monitor.native_properties().bounds,
    &workspace.to_rect()?,
  );
  Ok((workspace, edge))
}

/// Include the taskbar strip and a small margin inside the usable area.
fn screen_edge(
  cursor: &Point,
  monitor: &Rect,
  work: &Rect,
) -> Option<DropPosition> {
  const MARGIN: i32 = 12;
  if cursor.y <= monitor.top + MARGIN {
    Some(DropPosition::Top)
  } else if cursor.x <= work.left + MARGIN {
    Some(DropPosition::Left)
  } else if cursor.x >= work.right - MARGIN {
    Some(DropPosition::Right)
  } else {
    None
  }
}

/// Insert at the workspace edge even when the pointer is over a nested
/// row.
fn drop_at_side(
  window: &NonTilingWindow,
  workspace: &Workspace,
  left: bool,
  state: &mut WmState,
  config: &UserConfig,
) -> anyhow::Result<()> {
  let parent = workspace.clone().into();
  if workspace.tiling_direction() == TilingDirection::Vertical {
    let children: Vec<_> = workspace.tiling_children().collect();
    if children.len() > 1 {
      let stack = SplitContainer::new(
        TilingDirection::Vertical,
        config.value.gaps.clone(),
      );
      wrap_in_split_container(&stack, &parent, &children)?;
    }
    workspace.set_tiling_direction(TilingDirection::Horizontal);
  }
  if window.parent().as_ref() != Some(&parent) {
    move_container_within_tree(
      &window.clone().into(),
      &parent,
      workspace.child_count(),
      state,
    )?;
  }
  // Use the normal insertion path, with one equal share at the outer edge.
  window.set_insertion_target(Some(InsertionTarget {
    target_parent: parent,
    target_index: if left { 0 } else { workspace.child_count() },
    prev_tiling_size: 1.0,
    prev_sibling_count: 0,
  }));
  update_window_state(
    window.as_window_container()?,
    WindowState::Tiling,
    state,
    config,
  )?;
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn edges_follow_pointer_on_offset_monitor_with_left_taskbar() {
    let monitor = Rect::from_xy(-2560, 100, 2560, 1440);
    let work = Rect::from_xy(-2508, 104, 2504, 1432);
    let edge = |x, y| screen_edge(&Point { x, y }, &monitor, &work);
    assert_eq!(edge(-2559, 800), Some(DropPosition::Left));
    assert_eq!(edge(-1, 800), Some(DropPosition::Right));
    assert_eq!(edge(-1400, 100), Some(DropPosition::Top));
    assert_eq!(edge(-1400, 800), None);
    assert_eq!(edge(-1400, 1539), None);
  }
}
