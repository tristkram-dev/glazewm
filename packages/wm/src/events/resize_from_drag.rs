use anyhow::Context;
use wm_common::TilingDirection;
use wm_platform::Rect;

use crate::{
  models::{DirectionContainer, TilingContainer, TilingWindow},
  traits::{
    CommonGetters, PositionGetters, TilingDirectionGetters,
    TilingSizeGetters,
  },
  wm_state::WmState,
};

// Do not shrink an already undersized tile further. These floors apply
// only to mouse resizing, so opening a new window always remains possible.
const MIN_WIDTH: i32 = 320;
const MIN_HEIGHT: i32 = 180;

/// Move the divider touched by the mouse on each changed axis.
pub(super) fn resize_from_drag(
  window: &TilingWindow,
  start: &Rect,
  end: &Rect,
  state: &mut WmState,
) -> anyhow::Result<()> {
  for (axis, near, far) in [
    (
      TilingDirection::Horizontal,
      end.left - start.left,
      end.right - start.right,
    ),
    (
      TilingDirection::Vertical,
      end.top - start.top,
      end.bottom - start.bottom,
    ),
  ] {
    if let Some((leading, delta)) = dragged_edge(near, far) {
      move_divider(window, &axis, leading, delta, state)?;
    }
  }
  Ok(())
}

/// Ignore translation, including the unchanged axis of a corner drag.
fn dragged_edge(near: i32, far: i32) -> Option<(bool, i32)> {
  if near == far {
    None
  } else if near.abs() > far.abs() {
    Some((true, near))
  } else {
    Some((false, far))
  }
}

/// Walk out of nested splits until there is a neighbour across this edge.
fn move_divider(
  window: &TilingWindow,
  axis: &TilingDirection,
  leading: bool,
  delta: i32,
  state: &mut WmState,
) -> anyhow::Result<()> {
  let mut node: TilingContainer = window.clone().into();
  while let Some(parent) =
    node.parent().and_then(|p| p.as_direction_container().ok())
  {
    if parent.tiling_direction() == *axis {
      let neighbour = if leading {
        node
          .prev_siblings()
          .find_map(|c| c.as_tiling_container().ok())
      } else {
        node
          .next_siblings()
          .find_map(|c| c.as_tiling_container().ok())
      };
      if let Some(other) = neighbour {
        let (first, second) = if leading {
          (other, node)
        } else {
          (node, other)
        };
        let available = usable_length(&parent, axis)?;
        let mut changes = Vec::new();
        let before = collect_edge(&first, axis, false, 1, &mut changes)?;
        let after = collect_edge(&second, axis, true, -1, &mut changes)?;
        let delta = delta.clamp(-before, after);
        if delta != 0 {
          first.set_tiling_size(adjust_share(
            first.tiling_size(),
            available,
            0,
            delta,
          ));
          second.set_tiling_size(adjust_share(
            second.tiling_size(),
            available,
            0,
            -delta,
          ));
          for change in changes {
            let growth = delta * change.sign;
            change.child.set_tiling_size(adjust_share(
              change.child.tiling_size(),
              change.available,
              growth,
              if change.touches { growth } else { 0 },
            ));
          }
          state
            .pending_sync
            .queue_containers_to_redraw(parent.tiling_children());
        }
        break;
      }
    }
    match parent {
      DirectionContainer::Split(split) => node = split.into(),
      DirectionContainer::Workspace(_) => break,
    }
  }
  Ok(())
}

/// Snapshot the original denominator before changing any ancestor.
struct ShareChange {
  child: TilingContainer,
  available: i32,
  sign: i32,
  touches: bool,
}

/// Preserve the pixel length of children away from the dragged edge.
#[allow(clippy::cast_precision_loss)]
fn adjust_share(
  share: f32,
  available: i32,
  growth: i32,
  child_growth: i32,
) -> f32 {
  (share * available as f32 + child_growth as f32)
    / (available + growth) as f32
}

/// Match the space used by the layout after subtracting inner gaps.
fn usable_length(
  parent: &DirectionContainer,
  axis: &TilingDirection,
) -> anyhow::Result<i32> {
  let mut children = parent.tiling_children();
  let gaps = children.next().context("Empty split.")?.inner_gaps()?;
  let rect = parent.to_rect()?;
  let (length, gap) = match axis {
    TilingDirection::Horizontal => (rect.width(), gaps.0),
    TilingDirection::Vertical => (rect.height(), gaps.1),
  };
  let available = length - gap * i32::try_from(children.count())?;
  anyhow::ensure!(available > 0, "No usable space in split.");
  Ok(available)
}

/// Record the shares to update and return how far this edge can shrink.
/// In a perpendicular stack all rows touch the edge. In a parallel split
/// only the outer child touches it, but every share needs a new
/// denominator.
fn collect_edge(
  node: &TilingContainer,
  axis: &TilingDirection,
  leading: bool,
  sign: i32,
  changes: &mut Vec<ShareChange>,
) -> anyhow::Result<i32> {
  let TilingContainer::Split(split) = node else {
    let rect = node.to_rect()?;
    return Ok(match axis {
      TilingDirection::Horizontal => (rect.width() - MIN_WIDTH).max(0),
      TilingDirection::Vertical => (rect.height() - MIN_HEIGHT).max(0),
    });
  };
  let mut room = None;
  if split.tiling_direction() == *axis {
    let available = usable_length(&split.clone().into(), axis)?;
    let mut children = split.tiling_children().peekable();
    let mut first = true;
    while let Some(child) = children.next() {
      let touches = if leading {
        first
      } else {
        children.peek().is_none()
      };
      if touches {
        room = Some(collect_edge(&child, axis, leading, sign, changes)?);
      }
      changes.push(ShareChange {
        child,
        available,
        sign,
        touches,
      });
      first = false;
    }
  } else {
    for child in split.tiling_children() {
      let limit = collect_edge(&child, axis, leading, sign, changes)?;
      room = Some(room.map_or(limit, |old: i32| old.min(limit)));
    }
  }
  Ok(room.unwrap_or(0))
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn distinguish_edges_and_translation() {
    assert_eq!(dragged_edge(-90, 0), Some((true, -90)));
    assert_eq!(dragged_edge(0, 90), Some((false, 90)));
    assert_eq!(dragged_edge(25, 25), None);
  }

  #[test]
  fn nested_firefox_grows_without_moving_codex() {
    let firefox = adjust_share(663.0 / 1694.0, 1694, 100, 100);
    let codex = adjust_share(1031.0 / 1694.0, 1694, 100, 0);
    assert!((firefox * 1794.0 - 763.0).abs() < 0.001);
    assert!((codex * 1794.0 - 1031.0).abs() < 0.001);
  }
}
