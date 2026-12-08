mod zones;

use anyhow::Context;
use wm_common::{TilingDirection, WmEvent};
use wm_platform::{Point, Rect};

use crate::{
  commands::container::{
    attach_container, detach_container, set_focused_descendant,
    wrap_in_split_container,
  },
  models::{
    Container, DirectionContainer, NonTilingWindow, SplitContainer,
    TilingContainer, Workspace,
  },
  traits::{
    CommonGetters, PositionGetters, TilingDirectionGetters,
    TilingSizeGetters, WindowGetters, MIN_TILING_SIZE,
  },
  user_config::UserConfig,
  wm_state::WmState,
};

/// A read-only description of the slot. Hovering never edits the live
/// tree.
pub(super) enum DropPlan {
  Maximize(Workspace, Rect),
  Tile(Slot),
}

pub(super) struct Slot {
  workspace: Workspace,
  destination: Destination,
  axis: TilingDirection,
  index: usize,
  shares: Vec<f32>,
  bounds: Rect,
  gap: i32,
}

enum Destination {
  Solo(Option<wm_platform::Direction>),
  Root,
  Split(TilingContainer),
  Side,
  Zone(zones::Zone),
}

/// A point inside a tile always wins. In a gap, measure to the
/// nearest boundary and keep the first sibling on ties.
fn nearest<T>(
  items: impl IntoIterator<Item = anyhow::Result<(T, Rect)>>,
  point: &Point,
) -> anyhow::Result<Option<(T, Rect)>> {
  let mut best = None;
  for item in items {
    let (child, rect) = item?;
    let dx = (i64::from(rect.left) - i64::from(point.x))
      .max(i64::from(point.x) - i64::from(rect.right))
      .max(0);
    let dy = (i64::from(rect.top) - i64::from(point.y))
      .max(i64::from(point.y) - i64::from(rect.bottom))
      .max(0);
    let distance = i128::from(dx).pow(2) + i128::from(dy).pow(2);
    if distance == 0 {
      return Ok(Some((child, rect)));
    }
    if best.as_ref().is_none_or(|(d, _)| distance < *d) {
      best = Some((distance, (child, rect)));
    }
  }
  Ok(best.map(|(_, item)| item))
}

fn nearest_tile(
  mut parent: DirectionContainer,
  point: &Point,
) -> anyhow::Result<(TilingContainer, Rect)> {
  loop {
    let candidates = parent.tiling_children().map(|child| {
      let rect = child.to_rect()?;
      Ok((child, rect))
    });
    match nearest(candidates, point)?.context("Missing drop neighbour.")? {
      (TilingContainer::Split(split), _) => parent = split.into(),
      leaf => return Ok(leaf),
    }
  }
}

impl DropPlan {
  pub(super) fn resolve(
    window: &NonTilingWindow,
    state: &WmState,
    config: &UserConfig,
    point: &Point,
  ) -> anyhow::Result<Self> {
    let plan = Self::at_pointer(window, state, config, point)?;
    if let Self::Tile(slot) = &plan {
      anyhow::ensure!(
        fits(&slot.bounds, &slot.axis, slot.gap, &slot.shares),
        "Not enough space for this drop."
      );
    }
    Ok(plan)
  }

  fn at_pointer(
    window: &NonTilingWindow,
    state: &WmState,
    config: &UserConfig,
    point: &Point,
  ) -> anyhow::Result<Self> {
    let monitor = state
      .monitor_at_point(point)
      .or_else(|| window.monitor())
      .context("No drop monitor.")?;
    let workspace = monitor
      .displayed_workspace()
      .context("No drop workspace.")?;
    let area = workspace.to_rect()?;
    let edge =
      screen_edge(point, &monitor.native_properties().bounds, &area);
    if edge == Some(DropPosition::Top) {
      return Ok(Self::Maximize(
        workspace,
        monitor.native_properties().working_area,
      ));
    }
    let root: DirectionContainer = workspace.clone().into();
    let children = root.tiling_children().collect::<Vec<_>>();
    let Some(first) = children.first() else {
      return Ok(Self::Tile(Slot::solo(workspace, area, point)));
    };
    let bounds = workspace
      .workspace_rect_with_gap_config(&config.value.gaps.outer_gap)?;
    let gaps = first.inner_gaps()?;
    if let Some(side) = edge {
      // The outermost side still inserts alongside the whole layout.
      let weights = if root.tiling_direction() == TilingDirection::Vertical
      {
        vec![1.0]
      } else {
        children
          .iter()
          .map(TilingSizeGetters::tiling_size)
          .collect()
      };
      let index = if side == DropPosition::Left {
        0
      } else {
        weights.len()
      };
      let previous = window.insertion_target().filter(|old| {
        root.tiling_direction() == TilingDirection::Horizontal
          && old.target_parent.id() == root.id()
          && old.prev_sibling_count == weights.len()
      });
      return Ok(Self::Tile(Slot {
        workspace,
        destination: Destination::Side,
        axis: TilingDirection::Horizontal,
        index,
        shares: insert_shares(
          weights,
          index,
          previous.map(|old| old.prev_tiling_size),
        ),
        bounds,
        gap: gaps.0,
      }));
    }
    let (child, rect) = nearest_tile(root, point)?;
    if let Some(slot) =
      zones::plan(&workspace, point, &area, &rect, &bounds, gaps)
    {
      return Ok(Self::Tile(slot));
    }
    let target = if workspace.solo_side(child.id()).is_some() {
      &area
    } else {
      &rect
    };
    let (axis, index, gap) = match drop_position(point, target) {
      DropPosition::Left => (TilingDirection::Horizontal, 0, gaps.0),
      DropPosition::Right => (TilingDirection::Horizontal, 1, gaps.0),
      DropPosition::Top => (TilingDirection::Vertical, 0, gaps.1),
      DropPosition::Bottom => (TilingDirection::Vertical, 1, gaps.1),
    };
    // Even a parallel split belongs to this leaf. Inserting into its
    // parent would take space from unrelated siblings.
    let (destination, bounds) =
      if children.len() == 1 && children[0].id() == child.id() {
        (Destination::Root, bounds)
      } else {
        (Destination::Split(child), rect)
      };
    Ok(Self::Tile(Slot {
      workspace,
      destination,
      axis,
      index,
      shares: vec![0.5; 2],
      bounds,
      gap,
    }))
  }

  #[cfg(target_os = "windows")]
  pub(super) fn rect(&self) -> Rect {
    match self {
      Self::Maximize(_, rect) => rect.clone(),
      Self::Tile(slot) => slot_rect(
        &slot.bounds,
        &slot.axis,
        slot.gap,
        &slot.shares,
        slot.index,
      ),
    }
  }
}

/// Preserve a returning tile's share. Otherwise use the normal equal
/// insertion share and distribute the cost above the existing size floor.
#[allow(clippy::cast_precision_loss)]
fn insert_shares(
  mut weights: Vec<f32>,
  index: usize,
  previous: Option<f32>,
) -> Vec<f32> {
  if weights.is_empty() {
    return vec![1.0];
  }
  let count = weights.len() as f32;
  let floor = MIN_TILING_SIZE.min(0.5 / (count + 1.0));
  let share = previous
    .unwrap_or(1.0 / (count + 1.0))
    .clamp(floor, 1.0 - count * floor);
  let available: f32 = weights.iter().map(|v| (v - floor).max(0.0)).sum();
  for weight in &mut weights {
    let ratio = if available > 0.0 {
      (*weight - floor).max(0.0) / available
    } else {
      1.0 / count
    };
    *weight = floor + ratio * (1.0 - share - count * floor);
  }
  weights.insert(index, share);
  weights
}

/// Validate every sibling before either previewing or mutating the tree.
fn fits(
  bounds: &Rect,
  axis: &TilingDirection,
  gap: i32,
  shares: &[f32],
) -> bool {
  let length = if *axis == TilingDirection::Horizontal {
    bounds.width()
  } else {
    bounds.height()
  };
  let Some(count) = shares
    .len()
    .checked_sub(1)
    .and_then(|n| i32::try_from(n).ok())
  else {
    return false;
  };
  let Some(space) =
    gap.checked_mul(count).and_then(|g| length.checked_sub(g))
  else {
    return false;
  };
  bounds.width() > 0
    && bounds.height() > 0
    && space > 0
    && shares.iter().all(|&s| {
      s.is_finite()
        && s > 0.0
        && crate::traits::tile_pixels(axis, space, s) > 0
    })
}

/// Use the same per-child pixel rounding as `PositionGetters`.
fn slot_rect(
  bounds: &Rect,
  axis: &TilingDirection,
  gap: i32,
  shares: &[f32],
  index: usize,
) -> Rect {
  let horizontal = *axis == TilingDirection::Horizontal;
  let length = if horizontal {
    bounds.width()
  } else {
    bounds.height()
  };
  let available =
    length - gap * i32::try_from(shares.len() - 1).unwrap_or(i32::MAX);
  let pixels = |share| crate::traits::tile_pixels(axis, available, share);
  let offset = shares[..index]
    .iter()
    .map(|s| pixels(*s) + gap)
    .sum::<i32>();
  let size = pixels(shares[index]);
  if horizontal {
    Rect::from_xy(bounds.left + offset, bounds.top, size, bounds.height())
  } else {
    Rect::from_xy(bounds.left, bounds.top + offset, bounds.width(), size)
  }
}

impl Slot {
  fn solo(workspace: Workspace, area: Rect, point: &Point) -> Self {
    let side = solo_target(point, &area);
    let bounds = match &side {
      Some(s) => crate::models::half_rect(&area, s),
      None => area,
    };
    Self {
      axis: workspace.tiling_direction(),
      workspace,
      destination: Destination::Solo(side),
      index: 0,
      shares: vec![1.0],
      bounds,
      gap: 0,
    }
  }

  /// A two-child split is flattened while dragging. Its detached parent
  /// still records the axis, but only the surviving neighbour is live.
  pub(super) fn cancelled_pair(window: &NonTilingWindow) -> Option<Self> {
    let old = window.insertion_target()?;
    let id = old.drag_neighbour?;
    let split = old.target_parent.as_split()?;
    if !split.is_detached() {
      return None;
    }
    let workspace = window.workspace()?;
    let child = workspace
      .descendants()
      .find(|c| c.id() == id)?
      .as_tiling_container()
      .ok()?;
    let bounds = child.to_rect().ok()?;
    let axis = split.tiling_direction();
    let gaps = child.inner_gaps().ok()?;
    let gap = if axis == TilingDirection::Horizontal {
      gaps.0
    } else {
      gaps.1
    };
    let index = old.target_index.min(1);
    let mut shares = vec![1.0 - old.prev_tiling_size];
    shares.insert(index, old.prev_tiling_size);
    if !fits(&bounds, &axis, gap, &shares) {
      return None;
    }
    Some(Self {
      workspace,
      destination: Destination::Split(child),
      axis,
      index,
      shares,
      bounds,
      gap,
    })
  }

  /// Materialize the planned parent only on release.
  pub(super) fn apply(
    self,
    window: &NonTilingWindow,
    state: &mut WmState,
    config: &UserConfig,
  ) -> anyhow::Result<()> {
    let root: Container = self.workspace.clone().into();
    let focused = window.has_focus(None);
    let source = window.workspace().context("Missing drag workspace.")?;
    let tile = window.to_tiling(config.value.gaps.clone());
    if source.id() != self.workspace.id() {
      let monitor = source.monitor().context("No source monitor.")?;
      tile.set_has_pending_dpi_adjustment(
        monitor.has_dpi_difference(&self.workspace.clone().into())?,
      );
      tile.set_floating_placement(
        tile
          .floating_placement()
          .translate_to_center(&self.workspace.to_rect()?),
      );
    }
    tile.set_active_drag(None);
    // Explicit mouse placement takes precedence over automatically
    // filling the vacant half when a new application opens.
    self.workspace.set_solo(None);
    let parent: Container = match self.destination {
      Destination::Solo(side) => {
        self.workspace.set_solo(side.map(|s| (window.id(), s)));
        root
      }
      Destination::Root => {
        self.workspace.set_tiling_direction(self.axis);
        root
      }
      Destination::Split(child) => {
        let parent = child.parent().context("Detached drop target.")?;
        let split =
          SplitContainer::new(self.axis, config.value.gaps.clone());
        wrap_in_split_container(&split, &parent, &[child])?;
        split.into()
      }
      Destination::Zone(zone) => {
        zone.prepare(&self.workspace, &config.value.gaps)?
      }
      Destination::Side => {
        if self.workspace.tiling_direction() == TilingDirection::Vertical {
          let children =
            self.workspace.tiling_children().collect::<Vec<_>>();
          if children.len() > 1 {
            let stack = SplitContainer::new(
              TilingDirection::Vertical,
              config.value.gaps.clone(),
            );
            wrap_in_split_container(&stack, &root, &children)?;
          }
          self
            .workspace
            .set_tiling_direction(TilingDirection::Horizontal);
        }
        root
      }
    };
    anyhow::ensure!(
      parent.tiling_children().count() + 1 == self.shares.len()
        && self.index < self.shares.len(),
      "Drop neighbour count changed."
    );
    let index = parent
      .children()
      .iter()
      .filter(|c| c.id() != window.id())
      .enumerate()
      .filter(|(_, c)| c.as_tiling_container().is_ok())
      .nth(self.index)
      .map_or(parent.child_count(), |(i, _)| i);
    // Attach directly so automatic flattening cannot remove a freshly
    // created split between choosing the slot and inserting its tile.
    let placed: Container = tile.into();
    detach_container(window.clone().into())?;
    attach_container(&placed, &parent, Some(index))?;
    for (child, share) in parent.tiling_children().zip(self.shares) {
      child.set_tiling_size(share);
    }
    if focused {
      set_focused_descendant(&placed, None);
    }
    state
      .pending_sync
      .queue_container_to_redraw(self.workspace.clone())
      .queue_workspace_to_reorder(source)
      .queue_workspace_to_reorder(self.workspace);
    if focused {
      state.emit_event(WmEvent::FocusedContainerMoved {
        focused_container: placed.to_dto()?,
      });
    }
    Ok(())
  }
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
  // Compare distances as fractions of each dimension. Pixel distances
  // make the short sides of a wide or tall tile dominate the gesture.
  let dx = 2 * i64::from(mouse_pos.x)
    - i64::from(rect.left)
    - i64::from(rect.right);
  let dy = 2 * i64::from(mouse_pos.y)
    - i64::from(rect.top)
    - i64::from(rect.bottom);
  if dx.abs() * i64::from(rect.height())
    > dy.abs() * i64::from(rect.width())
  {
    // Window is in the left or right triangle.
    if dx > 0 {
      DropPosition::Right
    } else {
      DropPosition::Left
    }
  } else {
    // Window is in the top or bottom triangle.
    if dy > 0 {
      DropPosition::Bottom
    } else {
      DropPosition::Top
    }
  }
}

/// The outer quarter selects a half. The centre restores the full tile.
/// At corners use the same normalized diagonals as ordinary tile drops.
fn solo_target(
  point: &Point,
  area: &Rect,
) -> Option<wm_platform::Direction> {
  use wm_platform::Direction;
  let centre = area.center_point();
  if (point.x - centre.x).abs() < area.width() / 4
    && (point.y - centre.y).abs() < area.height() / 4
  {
    return None;
  }
  Some(match drop_position(point, area) {
    DropPosition::Left => Direction::Left,
    DropPosition::Right => Direction::Right,
    DropPosition::Top => Direction::Up,
    DropPosition::Bottom => Direction::Down,
  })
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

#[cfg(test)]
mod tests {
  use super::*;
  #[test]
  fn lone_tile_can_leave_each_half_empty_and_return_to_centre() {
    use wm_platform::Direction::*;
    let area = Rect::from_xy(-1000, 20, 1000, 800);
    for (x, y, side, expected) in [
      (-950, 420, Left, Rect::from_xy(-1000, 20, 500, 800)),
      (-50, 420, Right, Rect::from_xy(-500, 20, 500, 800)),
      (-500, 70, Up, Rect::from_xy(-1000, 20, 1000, 400)),
      (-500, 770, Down, Rect::from_xy(-1000, 420, 1000, 400)),
    ] {
      assert_eq!(solo_target(&Point { x, y }, &area), Some(side.clone()));
      assert_eq!(crate::models::half_rect(&area, &side), expected);
    }
    assert_eq!(solo_target(&Point { x: -500, y: 420 }, &area), None);
  }
  #[test]
  fn unequal_tiles_and_gaps_choose_the_actual_neighbour() {
    let pick = |a, b, x, y| {
      nearest([Ok((0, a)), Ok((1, b))], &Point { x, y })
        .unwrap()
        .unwrap()
        .0
    };
    let wide = Rect::from_xy(52, 4, 1900, 1432);
    let narrow = Rect::from_xy(1956, 4, 600, 1432);
    assert_eq!(pick(narrow.clone(), wide.clone(), 1500, 720), 1);
    assert_eq!(pick(wide.clone(), narrow.clone(), 1953, 720), 0);
    assert_eq!(pick(wide.clone(), narrow.clone(), 1954, 720), 0);
    assert_eq!(pick(wide, narrow, 1955, 720), 1);
    assert_eq!(
      pick(
        Rect::from_xy(-900, 0, 800, 200),
        Rect::from_xy(-900, 204, 800, 1000),
        -400,
        360
      ),
      1
    );
    assert_eq!(
      pick(
        Rect::from_xy(-2000, 0, 400, 900),
        Rect::from_xy(-1596, 0, 1400, 900),
        -1450,
        400
      ),
      1
    );
  }
  #[test]
  fn reject_impossible_siblings_before_showing_a_drop() {
    let area = Rect::from_xy(0, 0, 6, 6);
    for axis in [TilingDirection::Horizontal, TilingDirection::Vertical] {
      assert!(fits(&area, &axis, 4, &[0.5, 0.5]));
      assert!(!fits(&area, &axis, 6, &[0.5, 0.5]));
      assert!(!fits(&area, &axis, 4, &[0.99, 0.01]));
      assert!(!fits(&area, &axis, 4, &[0.5, f32::NAN]));
    }
  }
  #[test]
  fn same_four_targets_in_wide_and_tall_tiles() {
    for (w, h) in [(1600, 200), (200, 1600), (800, 800)] {
      let rect = Rect::from_xy(-1800, 80, w, h);
      for (x, y, side) in [
        (2, 4, DropPosition::Left),
        (8, 6, DropPosition::Right),
        (4, 2, DropPosition::Top),
        (6, 8, DropPosition::Bottom),
      ] {
        assert_eq!(
          drop_position(
            &Point {
              x: rect.left + w * x / 10,
              y: rect.top + h * y / 10
            },
            &rect
          ),
          side
        );
      }
    }
  }
  #[test]
  fn preview_preserves_unequal_columns_and_gaps() {
    let shares = insert_shares(vec![0.5, 0.5], 1, Some(0.4));
    assert_eq!(
      slot_rect(
        &Rect::from_xy(-1000, 10, 1008, 600),
        &TilingDirection::Horizontal,
        4,
        &shares,
        1
      ),
      Rect::from_xy(-696, 10, 400, 600)
    );
  }
  #[test]
  fn lower_half_starts_after_gap() {
    let shares = insert_shares(vec![1.0], 1, None);
    assert_eq!(
      slot_rect(
        &Rect::from_xy(52, 4, 820, 1432),
        &TilingDirection::Vertical,
        4,
        &shares,
        1
      ),
      Rect::from_xy(52, 722, 820, 714)
    );
  }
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
