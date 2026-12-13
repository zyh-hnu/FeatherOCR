//! 屏幕抓取：GDI BitBlt 方案，输出 BGRA8 像素缓冲（不经过 PNG 编码）。

#![allow(unsafe_code)]

use anyhow::{Context, Result, bail};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleBitmap,
    CreateCompatibleDC, CreateDCW, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDIBits, SRCCOPY,
    SelectObject,
};

use crate::CaptureOptions;

/// 一帧捕获结果：BGRA8，行距见 `stride`（GDI 行对齐到 4 字节，这里 32bpp 恰好无额外填充）。
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// 每行字节数（= width * 4，32bpp 下天然 4 字节对齐）。
    pub stride: u32,
    /// BGRA8 像素数据，大小为 stride * height，按从上到下行序排列。
    pub bgra: Vec<u8>,
}

/// 抓取虚拟桌面坐标系下的一块矩形区域（物理像素），(left, top, right, bottom)。
/// 默认捕获选项（不截分层窗口）。
/// 调用前应确保进程已通过 [`crate::ensure_dpi_aware`] 声明为 DPI aware。
pub fn grab_region(rect: (i32, i32, i32, i32)) -> Result<Frame> {
    grab_region_with(rect, &CaptureOptions::default())
}

/// 按给定选项抓取一块矩形区域；选项含义见 [`crate::CaptureOptions`]。
pub fn grab_region_with(rect: (i32, i32, i32, i32), opts: &CaptureOptions) -> Result<Frame> {
    let (left, top, right, bottom) = rect;
    let width = (right - left).max(1);
    let height = (bottom - top).max(1);

    // SAFETY: 本函数内创建的 HDC/HBITMAP 等 GDI 句柄均在返回前显式释放
    // （含出错的提前返回路径），不存在句柄泄漏或悬垂指针。
    unsafe {
        let screen_dc = CreateDCW(windows::core::w!("DISPLAY"), None, None, None);
        if screen_dc.is_invalid() {
            bail!("CreateDCW(DISPLAY) 失败");
        }

        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        if mem_dc.is_invalid() {
            let _ = DeleteDC(screen_dc);
            bail!("CreateCompatibleDC 失败");
        }

        let bitmap = CreateCompatibleBitmap(screen_dc, width, height);
        if bitmap.is_invalid() {
            let _ = DeleteDC(mem_dc);
            let _ = DeleteDC(screen_dc);
            bail!("CreateCompatibleBitmap 失败");
        }

        let old_obj = SelectObject(mem_dc, bitmap.into());

        // CAPTUREBLT：连分层窗口（悬浮 UI / 下拉菜单）一起截入；
        // 代价是可能拍到光标、个别驱动会闪，故默认不加。
        let rop = if opts.layered { SRCCOPY | CAPTUREBLT } else { SRCCOPY };
        let blt_result = BitBlt(mem_dc, 0, 0, width, height, Some(screen_dc), left, top, rop);

        let result: Result<Frame> = if blt_result.is_err() {
            Err(anyhow::anyhow!("BitBlt 失败"))
        } else {
            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    // 负高度：要求 GDI 按从上到下的行顺序输出（避免上下翻转）。
                    biHeight: -height,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };

            let stride = (width * 4) as usize;
            let mut buffer = vec![0u8; stride * height as usize];

            let scanlines = GetDIBits(
                mem_dc,
                bitmap,
                0,
                height as u32,
                Some(buffer.as_mut_ptr() as *mut _),
                &mut bmi,
                DIB_RGB_COLORS,
            );

            if scanlines == 0 {
                Err(anyhow::anyhow!("GetDIBits 失败"))
            } else {
                Ok(Frame {
                    width: width as u32,
                    height: height as u32,
                    stride: stride as u32,
                    bgra: buffer,
                })
            }
        };

        SelectObject(mem_dc, old_obj);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(mem_dc);
        let _ = DeleteDC(screen_dc);

        result.context("屏幕抓取失败")
    }
}

/// 抓取整个虚拟桌面（跨所有显示器，混合 DPI 下仍以物理像素输出）。
pub fn grab_virtual_desktop() -> Result<Frame> {
    grab_region(crate::monitor::virtual_desktop_rect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "需要真实桌面会话（屏幕捕获）"]
    fn grab_small_region_has_expected_size() {
        let frame = grab_region((0, 0, 64, 48)).expect("grab region");
        assert_eq!(frame.width, 64);
        assert_eq!(frame.height, 48);
        assert_eq!(frame.bgra.len(), (frame.stride * frame.height) as usize);
    }

    #[test]
    #[ignore = "需要真实桌面会话（屏幕捕获）"]
    fn grab_virtual_desktop_is_nonempty() {
        let frame = grab_virtual_desktop().expect("grab virtual desktop");
        assert!(frame.width > 0);
        assert!(frame.height > 0);
        assert_eq!(frame.bgra.len(), (frame.stride * frame.height) as usize);
    }
}
