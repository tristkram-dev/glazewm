use ambassador::delegatable_trait;
use wm_platform::Rect;

/// The preview and the live layout must round each sibling identically.
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
pub(crate) fn tile_pixels(
  axis: &wm_common::TilingDirection,
  available: i32,
  share: f32,
) -> i32 {
  let pixels = available as f32 * share;
  match axis {
    wm_common::TilingDirection::Horizontal => pixels.round() as i32,
    wm_common::TilingDirection::Vertical => pixels as i32,
  }
}

#[delegatable_trait]
pub trait PositionGetters {
  fn to_rect(&self) -> anyhow::Result<Rect>;
}

/// Implements the `PositionGetters` trait for tiling containers that can
/// be resized. This is used by `SplitContainer` and `TilingWindow`.
///
/// Expects that the struct has a wrapping `RefCell` containing a struct
/// with an `id` and a `parent` field.
#[macro_export]
macro_rules! impl_position_getters_as_resizable {
  ($struct_name:ident) => {
    impl PositionGetters for $struct_name {
      fn to_rect(&self) -> anyhow::Result<Rect> {
        let parent = self
          .parent()
          .and_then(|parent| parent.as_direction_container().ok())
          .context("Parent does not have a tiling direction.")?;

        let parent_rect = parent.to_rect()?;
        if let DirectionContainer::Workspace(workspace) = &parent {
          if let Some(side) = workspace.solo_side(self.id()) {
            return Ok($crate::models::half_rect(&parent_rect, &side));
          }
        }

        let (horizontal_gap, vertical_gap) = self.inner_gaps()?;
        let inner_gap = match parent.tiling_direction() {
          TilingDirection::Vertical => vertical_gap,
          TilingDirection::Horizontal => horizontal_gap,
        };

        let axis = parent.tiling_direction();
        let gaps =
          inner_gap * i32::try_from(self.tiling_siblings().count())?;
        let pixels = |length| {
          $crate::traits::tile_pixels(
            &axis,
            length - gaps,
            self.tiling_size(),
          )
        };
        let (width, height) = match axis {
          TilingDirection::Vertical => {
            (parent_rect.width(), pixels(parent_rect.height()))
          }
          TilingDirection::Horizontal => {
            (pixels(parent_rect.width()), parent_rect.height())
          }
        };
        let (x, y) = {
          let mut prev_siblings = self
            .prev_siblings()
            .filter_map(|sibling| sibling.as_tiling_container().ok());

          match prev_siblings.next() {
            None => (parent_rect.x(), parent_rect.y()),
            Some(sibling) => {
              let sibling_rect = sibling.to_rect()?;

              match parent.tiling_direction() {
                TilingDirection::Vertical => (
                  parent_rect.x(),
                  sibling_rect.y() + sibling_rect.height() + inner_gap,
                ),
                TilingDirection::Horizontal => (
                  sibling_rect.x() + sibling_rect.width() + inner_gap,
                  parent_rect.y(),
                ),
              }
            }
          }
        };

        Ok(Rect::from_xy(x, y, width, height))
      }
    }
  };
}
