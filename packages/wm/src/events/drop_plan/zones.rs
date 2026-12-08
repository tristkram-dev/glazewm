use anyhow::Context;
use wm_common::TilingDirection::{Horizontal, Vertical};
use wm_platform::{Point, Rect};

use super::{slot_rect, Destination, Slot};
use crate::{
  commands::container::{
    flatten_split_container, wrap_in_split_container,
  },
  models::{Container, SplitContainer, TilingContainer, Workspace},
  traits::{CommonGetters, TilingDirectionGetters, TilingSizeGetters},
  user_config::UserConfig,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Zone {
  Row { bottom: bool },
  Centre,
  Corner { right: bool, bottom: bool },
}

/// The physical edge actions have already taken priority. Count only the
/// tiles left behind when the dragged window became temporarily floating.
fn zone_at(point: &Point, area: &Rect, remaining: usize) -> Option<Zone> {
  let third = |p: i32, start: i32, length: i32| {
    ((i64::from(p) - i64::from(start)) * 3 / i64::from(length.max(1)))
      .clamp(0, 2)
  };
  let x = third(point.x, area.left, area.width());
  let y = third(point.y, area.top, area.height());
  match (x, y, remaining) {
    (_, _, 0) => None,
    (1, 0 | 2, _) => Some(Zone::Row { bottom: y == 2 }),
    (1, 1, 2..) => Some(Zone::Centre),
    (0 | 2, 0 | 2, 2) => Some(Zone::Corner {
      right: x == 2,
      bottom: y == 2,
    }),
    _ => None,
  }
}

/// Describe the final slot without changing the tree while hovering.
pub(super) fn plan(
  workspace: &Workspace,
  point: &Point,
  area: &Rect,
  config: &UserConfig,
) -> anyhow::Result<Option<Slot>> {
  let remaining = workspace
    .descendants()
    .filter(Container::is_tiling_window)
    .take(3)
    .count();
  let Some(zone) = zone_at(point, area, remaining) else {
    return Ok(None);
  };
  let gaps = workspace
    .tiling_children()
    .next()
    .context("Missing neighbouring tile.")?
    .inner_gaps()?;
  let bounds = workspace
    .workspace_rect_with_gap_config(&config.value.gaps.outer_gap)?;
  Ok(Some(zone.slot(workspace, &bounds, gaps)))
}

impl Zone {
  fn slot(
    self,
    workspace: &Workspace,
    bounds: &Rect,
    gaps: (i32, i32),
  ) -> Slot {
    let halves = vec![0.5, 0.5];
    let (axis, index, shares, bounds, gap) = match self {
      Self::Row { bottom } => (
        Vertical,
        usize::from(bottom),
        halves,
        bounds.clone(),
        gaps.1,
      ),
      Self::Centre => {
        (Horizontal, 1, vec![1.0 / 3.0; 3], bounds.clone(), gaps.0)
      }
      Self::Corner { right, bottom } => {
        let column = slot_rect(
          bounds,
          &Horizontal,
          gaps.0,
          &halves,
          usize::from(right),
        );
        (Vertical, usize::from(bottom), halves, column, gaps.1)
      }
    };
    Slot {
      workspace: workspace.clone(),
      destination: Destination::Zone(self),
      axis,
      index,
      shares,
      bounds,
      gap,
    }
  }

  /// Build the neighbours of the planned slot only after release. A
  /// three-window gesture must work even if the other two were stacked
  /// inside several splits. Floating and minimized windows stay untouched.
  pub(super) fn prepare(
    self,
    workspace: &Workspace,
    config: &UserConfig,
  ) -> anyhow::Result<Container> {
    let root: Container = workspace.clone().into();
    let pair = workspace
      .descendants()
      .filter(Container::is_tiling_window)
      .take(3)
      .count()
      == 2;
    if pair || self == Self::Centre {
      // Expose leaves in their existing tree order, preserving focus
      // order.
      loop {
        let split =
          workspace.tiling_children().find_map(|child| match child {
            TilingContainer::Split(split) => Some(split),
            TilingContainer::TilingWindow(_) => None,
          });
        let Some(split) = split else { break };
        flatten_split_container(split)?;
      }
    }
    let children = workspace.tiling_children().collect::<Vec<_>>();
    if pair {
      for child in &children {
        child.set_tiling_size(0.5);
      }
    }
    let group =
      |axis, tiles: &[TilingContainer]| -> anyhow::Result<Container> {
        let split = SplitContainer::new(axis, config.value.gaps.clone());
        wrap_in_split_container(&split, &root, tiles)?;
        Ok(split.into())
      };
    match self {
      Self::Row { .. } => {
        if children.len() > 1 {
          // Keep larger layouts intact in the opposite half.
          let direction = if pair {
            Horizontal
          } else {
            workspace.tiling_direction()
          };
          group(direction, &children)?;
        }
        workspace.set_tiling_direction(Vertical);
      }
      Self::Centre => {
        let (left, right) = children.split_at(children.len().div_ceil(2));
        for column in [left, right] {
          if column.len() > 1 {
            group(Vertical, column)?;
          }
        }
        workspace.set_tiling_direction(Horizontal);
      }
      Self::Corner { right, .. } => {
        workspace.set_tiling_direction(Horizontal);
        let neighbour = children
          .get(usize::from(right))
          .context("Missing corner neighbour.")?;
        return group(Vertical, std::slice::from_ref(neighbour));
      }
    }
    Ok(root)
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn centre_strip_selects_rows_or_column_on_offset_monitor() {
    let area = Rect::from_xy(-1900, 60, 1800, 900);
    let at = |x, y| zone_at(&Point { x, y }, &area, 2);
    assert_eq!(at(-1000, 180), Some(Zone::Row { bottom: false }));
    assert_eq!(at(-1000, 359), Some(Zone::Row { bottom: false }));
    assert_eq!(at(-1000, 360), Some(Zone::Centre));
    assert_eq!(at(-1000, 659), Some(Zone::Centre));
    assert_eq!(at(-1000, 660), Some(Zone::Row { bottom: true }));
    assert_eq!(at(-1000, 510), Some(Zone::Centre));
    assert_eq!(at(-1000, 850), Some(Zone::Row { bottom: true }));
    assert_eq!(
      at(-1600, 850),
      Some(Zone::Corner {
        right: false,
        bottom: true
      })
    );
    assert_eq!(
      at(-400, 180),
      Some(Zone::Corner {
        right: true,
        bottom: false
      })
    );
    assert_eq!(at(-1600, 510), None);
  }

  #[test]
  fn keep_local_drops_when_there_is_no_three_window_corner() {
    let area = Rect::from_xy(0, 0, 1200, 900);
    let corner = Point { x: 180, y: 780 };
    assert_eq!(zone_at(&corner, &area, 1), None);
    assert_eq!(zone_at(&corner, &area, 3), None);
    assert_eq!(zone_at(&Point { x: 600, y: 450 }, &area, 1), None);
    assert_eq!(zone_at(&Point { x: 600, y: 800 }, &area, 0), None);
  }
}
