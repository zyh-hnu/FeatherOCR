//! 手动验证全屏选区：运行后拖拽鼠标框选，结果打印到 stdout；ESC 取消。
//!
//! ```text
//! cargo run -p featherocr-capture --release --example select          # 手动拖拽
//! cargo run -p featherocr-capture --release --example select -- --demo # 预置选区（可视化验证渲染）
//! ```

use featherocr_capture::{capture_selection, debug_set_selection, ensure_dpi_aware};

fn main() -> anyhow::Result<()> {
    ensure_dpi_aware()?;
    if std::env::args().any(|arg| arg == "--demo") {
        // 1 s 后预置一个选区，便于截图验证：选区内亮、选区外暗、青色边框、尺寸标签、放大镜
        std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(1000));
            debug_set_selection((160, 120, 1120, 600));
        });
    }
    println!("READY");
    match capture_selection()? {
        Some(frame) => println!("OK {}x{} stride={}", frame.width, frame.height, frame.stride),
        None => println!("CANCELLED"),
    }
    Ok(())
}
