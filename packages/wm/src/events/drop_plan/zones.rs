use anyhow::Context;
use wm_common::TilingDirection::{self, Horizontal, Vertical};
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

#[derive(Debug, PartialEq)]
pub(super) enum Zone {
  Half { axis: TilingDirection, after: bool },
  Centre,
  Corner { right: bool, bottom: bool },
}

/// The physical edge actions have already taken priority. Count only the
/// tiles left behind when the dragged window became temporarily floating.
fn zone_at(
  point: &Point,
  area: &Rect,
  tile: &Rect,
  remaining: usize,
) -> Option<Zone> {
  if remaining == 0 {
    return None;
  }
  // Reserve small, symmetric targets for whole-screen arrangements.
  // The rest of every tile belongs to its own four-way split.
  let centre = area.center_point();
  let dx = point.x - centre.x;
  let dy = point.y - centre.y;
  let radius = (area.width().min(area.height()) / 25).clamp(16, 64);
  // Keep the quarter points reachable even in deeply nested tiles.
  let row_band = (2 * radius).min(tile.height() / 6);
  let column_band = (2 * radius).min(tile.width() / 6);
  let radius = radius.min(tile.width() / 10).min(tile.height() / 10);
  let near_top_or_bottom = dy.abs() >= area.height() / 2 - row_band;
  let near_side = dx.abs() >= area.width() / 2 - column_band;
  let middle_x = dx.abs() <= area.width() / 6;
  let middle_y = dy.abs() <= area.height() / 6;
  if near_top_or_bottom && middle_x {
    Some(Zone::Half {
      axis: Vertical,
      after: dy > 0,
    })
  } else if near_side && middle_y {
    Some(Zone::Half {
      axis: Horizontal,
      after: dx > 0,
    })
  } else if remaining >= 2 && dx.abs() <= radius && dy.abs() <= radius {
    Some(Zone::Centre)
  } else if remaining == 2 && near_top_or_bottom && !middle_x {
    Some(Zone::Corner {
      right: dx > 0,
      bottom: dy > 0,
    })
  } else {
    None
  }
}

pub(super) fn plan(
  workspace: &Workspace,
  point: &Point,
  area: &Rect,
  tile: &Rect,
  bounds: &Rect,
  gaps: (i32, i32),
) -> Option<Slot> {
  let remaining = workspace
    .descendants()
    .filter(Container::is_tiling_window)
    .take(3)
    .count();
  zone_at(point, area, tile, remaining)
    .map(|zone| zone.slot(workspace, bounds, gaps))
}

impl Zone {
  fn slot(
    self,
    workspace: &Workspace,
    bounds: &Rect,
    gaps: (i32, i32),
  ) -> Slot {
    let halves = vec![0.5, 0.5];
    let (axis, index, shares, bounds, gap) = match &self {
      Self::Half { axis, after } => (
        axis.clone(),
        usize::from(*after),
        halves,
        bounds.clone(),
        if *axis == Horizontal { gaps.0 } else { gaps.1 },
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
          usize::from(*right),
        );
        (Vertical, usize::from(*bottom), halves, column, gaps.1)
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
      Self::Half { axis, .. } => {
        if children.len() > 1 {
          // Keep larger layouts intact in the opposite half.
          let direction = if pair {
            axis.inverse()
          } else {
            workspace.tiling_direction()
          };
          group(direction, &children)?;
        }
        workspace.set_tiling_direction(axis);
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
  fn compact_targets_on_offset_monitor() {
    let area = Rect::from_xy(-1900, 60, 1800, 900);
    let at = |x, y| zone_at(&Point { x, y }, &area, &area, 2);
    assert_eq!(
      at(-1000, 100),
      Some(Zone::Half {
        axis: Vertical,
        after: false
      })
    );
    assert_eq!(
      at(-1000, 920),
      Some(Zone::Half {
        axis: Vertical,
        after: true
      })
    );
    assert_eq!(
      at(-1860, 510),
      Some(Zone::Half {
        axis: Horizontal,
        after: false
      })
    );
    assert_eq!(
      at(-140, 510),
      Some(Zone::Half {
        axis: Horizontal,
        after: true
      })
    );
    assert_eq!(at(-1000, 510), Some(Zone::Centre));
    assert_eq!(
      at(-1600, 920),
      Some(Zone::Corner {
        right: false,
        bottom: true
      })
    );
    assert_eq!(
      at(-400, 100),
      Some(Zone::Corner {
        right: true,
        bottom: false
      })
    );
    assert_eq!(
      at(-1000, 132),
      Some(Zone::Half {
        axis: Vertical,
        after: false
      })
    );
    assert_eq!(at(-1000, 133), None);
  }

  #[test]
  fn each_quarter_keeps_all_four_local_targets() {
    let area = Rect::from_xy(0, 0, 1600, 900);
    for x in [0, 800] {
      for y in [0, 450] {
        for (u, v) in [(200, 225), (600, 225), (400, 112), (400, 338)] {
          for remaining in [1, 2, 3, 4] {
            assert_eq!(
              zone_at(
                &Point { x: x + u, y: y + v },
                &area,
                &Rect::from_xy(x, y, 800, 450),
                remaining
              ),
              None
            );
          }
        }
      }
    }
  }

  #[test]
  fn shallow_top_tile_still_has_a_local_top_half() {
    let area = Rect::from_xy(0, 0, 1600, 900);
    let tile = Rect::from_xy(600, 0, 400, 160);
    assert_eq!(zone_at(&Point { x: 800, y: 40 }, &area, &tile, 4), None);
    assert_eq!(
      zone_at(&Point { x: 800, y: 20 }, &area, &tile, 4),
      Some(Zone::Half {
        axis: Vertical,
        after: false
      })
    );
  }
  #[test]
  fn keep_local_drops_when_there_is_no_three_window_corner() {
    let area = Rect::from_xy(0, 0, 1200, 900);
    let corner = Point { x: 180, y: 850 };
    assert_eq!(zone_at(&corner, &area, &area, 1), None);
    assert_eq!(zone_at(&corner, &area, &area, 3), None);
    assert_eq!(zone_at(&Point { x: 600, y: 450 }, &area, &area, 1), None);
    assert_eq!(zone_at(&Point { x: 600, y: 850 }, &area, &area, 0), None);
  }
}
