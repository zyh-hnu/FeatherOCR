//! 手动验证全屏选区：运行后拖拽鼠标框选，结果打印到 stdout；ESC 取消。
//! cargo run -p featherocr-capture --example select --release

use featherocr_capture::{capture_selection, ensure_dpi_aware};

fn main() -> anyhow::Result<()> {
    ensure_dpi_aware()?;
    println!("READY");
    match capture_selection()? {
        Some(frame) => println!("OK {}x{} stride={}", frame.width, frame.height, frame.stride),
        None => println!("CANCELLED"),
    }
    Ok(())
}
