//! 屏幕区域抓取存 PNG——真实截图数据集（`test-data/screenshots/`）的采集入口。
//!
//! ```text
//! # 列出显示器与虚拟桌面（物理像素）
//! cargo run -p featherocr-capture --release --example snap -- --list
//! # 抓取矩形 (x, y, w, h) 存 PNG（--layered 连悬浮窗一起截入）
//! cargo run -p featherocr-capture --release --example snap -- 0 0 760 220 out.png
//! ```
//!
//! 批量采集与 OCR 草稿：`tools/collect-screenshots.ps1`（见 docs/testing.md）。

use std::path::Path;

use featherocr_capture::{
    CaptureOptions, Frame, ensure_dpi_aware, grab_region_with, list_monitors, virtual_desktop_rect,
};

/// BGRA → RGBA 存 PNG（与 select.rs 的 --demo-confirm 同一转换）。
fn save_png(frame: &Frame, out: &Path) -> anyhow::Result<()> {
    let mut rgba = frame.bgra.clone();
    for px in rgba.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    let img = image::RgbaImage::from_raw(frame.width, frame.height, rgba)
        .ok_or_else(|| anyhow::anyhow!("像素数据长度不符"))?;
    if let Some(dir) = out.parent()
        && !dir.as_os_str().is_empty()
    {
        std::fs::create_dir_all(dir)?;
    }
    img.save(out)?;
    Ok(())
}

fn main() -> anyhow::Result<()> {
    ensure_dpi_aware()?;
    let args: Vec<String> = std::env::args().skip(1).collect();

    if args.iter().any(|a| a == "--list") {
        let (x, y, w, h) = virtual_desktop_rect();
        println!("virtual_desktop x={x} y={y} w={w} h={h}");
        for m in list_monitors()? {
            let (l, t, r, b) = m.rect;
            let (w, h) = (r - l, b - t);
            println!(
                "monitor x={l} y={t} w={w} h={h} primary={} dpi={} scale={:.2}",
                m.is_primary,
                m.dpi,
                m.dpi as f32 / 96.0
            );
        }
        return Ok(());
    }

    let layered = args.iter().any(|a| a == "--layered");
    let nums: Vec<i32> = args
        .iter()
        .filter(|a| a.chars().next().is_some_and(|c| c.is_ascii_digit() || c == '-'))
        .filter_map(|a| a.parse().ok())
        .collect();
    anyhow::ensure!(
        nums.len() == 4,
        "用法：snap <x> <y> <w> <h> <out.png> [--layered]；--list 列显示器"
    );
    let (x, y, w, h) = (nums[0], nums[1], nums[2], nums[3]);
    let out = args
        .iter()
        .rev()
        .find(|a| a.to_ascii_lowercase().ends_with(".png"))
        .ok_or_else(|| anyhow::anyhow!("缺少输出路径（.png）"))?;
    anyhow::ensure!(w > 0 && h > 0, "宽高必须为正");

    let opts = CaptureOptions { layered };
    // CLI 语义是 (x, y, w, h)；grab_region 的矩形是 (left, top, right, bottom)
    let frame = grab_region_with((x, y, x + w, y + h), &opts)?;
    save_png(&frame, Path::new(out))?;
    println!("OK {}x{} -> {}", frame.width, frame.height, out);
    Ok(())
}
