//! 剪贴板图片监视：开启后，剪贴板里出现新图片就自动识别
//! （其他截图工具、微信、浏览器的「复制图片」都适用）。
//!
//! 用 `GetClipboardSequenceNumber` 约每 0.8 s 比较一次序号，不打开剪贴板；
//! 序号变化才读图。默认关闭；关闭后线程自行退出，不留常驻唤醒。

#![allow(unsafe_code)]

use crate::lock_ext::LockExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use featherocr_capture::Frame;
use windows::Win32::System::DataExchange::GetClipboardSequenceNumber;

use crate::state::Controller;
use crate::worker::Trigger;

const POLL: Duration = Duration::from_millis(800);

/// 剪贴板图片的像素上限（2000 万 ≈ 双 4K 屏）。超过的图（如 8K 画布）直接跳过：
/// RGBA→BGRA 转换还要再占一份同样大小的内存，识别本身也只会更慢、更占内存。
const MAX_CLIPBOARD_PIXELS: u64 = 20_000_000;

/// 图片像素数是否在自动识别的上限内。
fn within_pixel_limit(width: u32, height: u32) -> bool {
    u64::from(width) * u64::from(height) <= MAX_CLIPBOARD_PIXELS
}

/// 监视线程是否在运行（防重复启动）。
static RUNNING: AtomicBool = AtomicBool::new(false);

fn sequence() -> u32 {
    // SAFETY: 无参数、无副作用的只读查询。
    unsafe { GetClipboardSequenceNumber() }
}

/// arboard 给的 RGBA 转成引擎吃的 BGRA 帧；尺寸与数据长度不符时返回 None。
pub fn rgba_to_frame(width: u32, height: u32, rgba: &[u8]) -> Option<Frame> {
    let expected = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    if width == 0 || height == 0 || rgba.len() != expected {
        return None;
    }
    let mut bgra = Vec::with_capacity(expected);
    let (pixels, _) = rgba.as_chunks::<4>();
    for &[r, g, b, a] in pixels {
        bgra.extend_from_slice(&[b, g, r, a]);
    }
    Some(Frame { width, height, stride: width * 4, bgra })
}

/// 按当前配置同步监视线程：已开启且未运行则启动；已关闭的由线程自己发现并退出。
pub fn sync(ctrl: &Arc<Controller>) {
    if !ctrl.config.lock_or_recover().clipboard_ocr {
        return;
    }
    if RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let ctrl = ctrl.clone();
    let spawned = thread::Builder::new().name("featherocr-clipboard".into()).spawn(move || {
        run(&ctrl);
        RUNNING.store(false, Ordering::SeqCst);
    });
    if spawned.is_err() {
        RUNNING.store(false, Ordering::SeqCst);
    }
}

fn run(ctrl: &Arc<Controller>) {
    // 以启动时的序号为基线：开启前就在剪贴板里的图片不会被识别。
    let mut last = sequence();
    loop {
        thread::sleep(POLL);
        if !ctrl.config.lock_or_recover().clipboard_ocr {
            return;
        }
        let seq = sequence();
        if seq == last {
            continue;
        }
        last = seq;
        let Ok(mut clipboard) = arboard::Clipboard::new() else { continue };
        // 剪贴板里是文本 / 文件等非图片内容时 get_image 返回 Err，直接略过
        let Ok(img) = clipboard.get_image() else { continue };
        let (w, h) = (img.width as u32, img.height as u32);
        if !within_pixel_limit(w, h) {
            tracing::info!("剪贴板图片 {w}x{h} 超过自动识别的像素上限，已跳过");
            continue;
        }
        if let Some(frame) = rgba_to_frame(w, h, &img.bytes) {
            tracing::debug!("剪贴板出现图片 {w}x{h}，开始识别");
            ctrl.submit_frame(frame, Trigger::Clipboard);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgba_to_bgra_swaps_channels() {
        let rgba = [1u8, 2, 3, 255, 10, 20, 30, 128];
        let frame = rgba_to_frame(2, 1, &rgba).unwrap();
        assert_eq!((frame.width, frame.height, frame.stride), (2, 1, 8));
        assert_eq!(frame.bgra, vec![3, 2, 1, 255, 30, 20, 10, 128]);
    }

    #[test]
    fn pixel_limit_allows_4k_and_rejects_8k() {
        assert!(within_pixel_limit(3840, 2160));
        assert!(within_pixel_limit(7680, 2160), "双 4K 并排应放行");
        assert!(!within_pixel_limit(7680, 4320), "8K 应被拦截");
        assert!(!within_pixel_limit(u32::MAX, u32::MAX), "乘法不能溢出");
    }

    #[test]
    fn rgba_to_bgra_rejects_bad_input() {
        assert!(rgba_to_frame(2, 2, &[0; 8]).is_none(), "长度不符");
        assert!(rgba_to_frame(0, 5, &[]).is_none(), "零尺寸");
    }
}
