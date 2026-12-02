//! 手动验证全屏选区：运行后拖拽鼠标框选，结果打印到 stdout；ESC 取消。
//!
//! ```text
//! cargo run -p featherocr-capture --release --example select            # 手动拖拽
//! cargo run -p featherocr-capture --release --example select -- --demo # 预置选区（可视化验证渲染）
//! cargo run -p featherocr-capture --release --example select -- --demo-confirm
//!   # 预置选区并自动确认，把裁剪结果存成 demo-crop.png（端到端验证裁剪像素）
//! ```

use featherocr_capture::{capture_selection, debug_confirm, debug_set_selection, ensure_dpi_aware};

fn main() -> anyhow::Result<()> {
    ensure_dpi_aware()?;
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--demo" || a == "--demo-confirm") {
        let confirm = args.iter().any(|a| a == "--demo-confirm");
        std::thread::spawn(move || {
            // 1 s 后预置一个选区，便于截图验证渲染；
            // --demo-confirm 再等 0.6 s 自动确认，验证选区裁剪出来的真实像素
            std::thread::sleep(std::time::Duration::from_millis(1000));
            debug_set_selection((240, 160, 1200, 700));
            if confirm {
                std::thread::sleep(std::time::Duration::from_millis(600));
                debug_confirm();
            }
        });
    }
    println!("READY");
    match capture_selection()? {
        Some(frame) => {
            println!("OK {}x{} stride={}", frame.width, frame.height, frame.stride);
            if args.iter().any(|a| a == "--demo-confirm") {
                // BGRA → RGBA 存 PNG，供 featherocr-bench 做识别验证
                let mut rgba = frame.bgra.clone();
                for px in rgba.as_chunks_mut::<4>().0 {
                    px.swap(0, 2);
                }
                let img = image::RgbaImage::from_raw(frame.width, frame.height, rgba)
                    .ok_or_else(|| anyhow::anyhow!("像素数据长度不符"))?;
                img.save("demo-crop.png")?;
                println!("SAVED demo-crop.png");
            }
        }
        None => println!("CANCELLED"),
    }
    Ok(())
}
