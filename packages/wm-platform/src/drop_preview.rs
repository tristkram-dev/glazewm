use std::cell::RefCell;

use windows::{
  core::w,
  Win32::{
    Foundation::{COLORREF, HWND, POINT, SIZE},
    Graphics::Gdi::{
      CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject,
      SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO,
      BITMAPINFOHEADER, BLENDFUNCTION, DIB_RGB_COLORS,
    },
    UI::WindowsAndMessaging::{
      CreateWindowExW, DestroyWindow, SetWindowPos, UpdateLayeredWindow,
      HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
      SWP_SHOWWINDOW, ULW_ALPHA, WS_EX_LAYERED, WS_EX_NOACTIVATE,
      WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    },
  },
};

use crate::{Dispatcher, Rect};

thread_local! {
  static OVERLAY: RefCell<Option<Overlay>> = const { RefCell::new(None) };
}

impl Dispatcher {
  /// Keep all HWND creation, painting and destruction on the event thread.
  pub fn show_drop_preview(
    &self,
    rect: Option<Rect>,
  ) -> crate::Result<()> {
    self.dispatch_sync(move || {
      OVERLAY.with_borrow_mut(|slot| {
        let Some(rect) = rect else {
          *slot = None;
          return Ok(());
        };
        if slot.is_none() {
          *slot = Some(Overlay::new()?);
        }
        if let Some(overlay) = slot {
          overlay.show(&rect)?;
        }
        Ok(())
      })
    })?
  }
}

struct Overlay(HWND);

impl Drop for Overlay {
  fn drop(&mut self) {
    // SAFETY: The thread-local owner created this window on this thread.
    unsafe {
      let _ = DestroyWindow(self.0);
    }
  }
}

impl Overlay {
  fn new() -> windows::core::Result<Self> {
    // SAFETY: STATIC is a system class. No application pointers are
    // retained.
    let hwnd = unsafe {
      CreateWindowExW(
        WS_EX_LAYERED
          | WS_EX_TRANSPARENT
          | WS_EX_NOACTIVATE
          | WS_EX_TOOLWINDOW
          | WS_EX_TOPMOST,
        w!("STATIC"),
        w!("GlazeWM Drop Preview"),
        WS_POPUP,
        0,
        0,
        0,
        0,
        None,
        None,
        None,
        None,
      )
    };
    if hwnd.0 == 0 {
      return Err(windows::core::Error::from_win32());
    }
    Ok(Self(hwnd))
  }

  fn show(&self, rect: &Rect) -> windows::core::Result<()> {
    let (width, height) = (rect.width(), rect.height());
    if width <= 0 || height <= 0 {
      return Err(windows::core::Error::from(
        windows::Win32::Foundation::E_INVALIDARG,
      ));
    }
    let stride = width.unsigned_abs() as usize;
    let rows = height.unsigned_abs() as usize;
    let count = stride
      .checked_mul(rows)
      .filter(|n| *n <= isize::MAX as usize / size_of::<u32>())
      .ok_or_else(|| {
        windows::core::Error::from(
          windows::Win32::Foundation::E_INVALIDARG,
        )
      })?;
    let info = BITMAPINFO {
      bmiHeader: BITMAPINFOHEADER {
        biSize: u32::try_from(std::mem::size_of::<BITMAPINFOHEADER>())
          .unwrap_or_default(),
        biWidth: width,
        biHeight: -height,
        biPlanes: 1,
        biBitCount: 32,
        ..Default::default()
      },
      ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    // SAFETY: A successful top-down 32-bit DIB has exactly width pixels
    // per row. Its memory stays live until deselection and DeleteObject.
    // The DC, bitmap and window are all confined to the event thread.
    unsafe {
      let bitmap = CreateDIBSection(
        None,
        &raw const info,
        DIB_RGB_COLORS,
        &raw mut bits,
        None,
        0,
      )?;
      let dc = CreateCompatibleDC(None);
      if dc.0 == 0 {
        let err = windows::core::Error::from_win32();
        let _ = DeleteObject(bitmap);
        return Err(err);
      }
      let previous = SelectObject(dc, bitmap);
      if previous.0 == 0 || bits.is_null() {
        let err = windows::core::Error::from_win32();
        let _ = DeleteDC(dc);
        let _ = DeleteObject(bitmap);
        return Err(err);
      }
      let pixels =
        std::slice::from_raw_parts_mut(bits.cast::<u32>(), count);
      paint(pixels, stride, rows);
      let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER.to_le_bytes()[0],
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA.to_le_bytes()[0],
      };
      let result = UpdateLayeredWindow(
        self.0,
        None,
        Some(&POINT {
          x: rect.left,
          y: rect.top,
        }),
        Some(&SIZE {
          cx: width,
          cy: height,
        }),
        dc,
        Some(&POINT::default()),
        COLORREF(0),
        Some(&raw const blend),
        ULW_ALPHA,
      );
      SelectObject(dc, previous);
      let _ = DeleteDC(dc);
      let _ = DeleteObject(bitmap);
      result?;
      SetWindowPos(
        self.0,
        HWND_TOPMOST,
        0,
        0,
        0,
        0,
        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
      )
    }
  }
}

/// Premultiplied ARGB. A light blue rim and dark inner keyline stay
/// visible on both light and dark applications. Keep the centre readable.
fn paint(pixels: &mut [u32], width: usize, height: usize) {
  const FILL: u32 = 0x380e_2538;
  const RIM: u32 = 0xe569_b9e5;
  const SHADOW: u32 = 0x950b_1b2b;
  let radius = 12.min(width / 2).min(height / 2);
  for (y, row) in pixels.chunks_exact_mut(width).enumerate() {
    let dy = y.min(height - 1 - y);
    row.fill(match dy {
      0 | 1 => RIM,
      2 => SHADOW,
      _ => FILL,
    });
    for x in 0..radius.max(3).min(width / 2) {
      let distance = if x < radius && dy < radius {
        let a = radius - x - 1;
        let b = radius - dy - 1;
        radius.saturating_sub((a * a + b * b).isqrt())
      } else {
        x.min(dy) + 1
      };
      let color = match distance {
        0 => 0,
        1 | 2 => RIM,
        3 => SHADOW,
        _ => FILL,
      };
      row[x] = color;
      row[width - 1 - x] = color;
    }
  }
}

#[cfg(test)]
mod tests {
  #[test]
  fn preview_has_clear_corners_and_a_translucent_centre() {
    let mut pixels = [0; 64 * 48];
    super::paint(&mut pixels, 64, 48);
    assert_eq!(pixels[0], 0);
    let centre = pixels[24 * 64 + 32] >> 24;
    assert!(centre > 0 && centre < 100);
    assert!(pixels[32] >> 24 > centre);
    assert_eq!(pixels[32], pixels[47 * 64 + 32]);
  }
}
