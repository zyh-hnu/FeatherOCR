//! 中文字体加载。
//!
//! 界面默认字体（Ubuntu-Light）不含 CJK，不加载则中文全是方块。
//! 字体文件用**只读内存映射**而不是整读进堆：19.7 MB 的微软雅黑
//! 变成文件页（可被系统在内存压力下直接丢弃），私有提交省约 20 MB。
//! 映射的生命周期跟随 egui FontDefinitions（窗口关闭即解除）。

#![allow(unsafe_code)]

use std::sync::Arc;

use egui::FontData;

/// 把 CJK 字体装进 egui（微软雅黑 TTC face 0，缺失时回退黑体，再退整读）。
pub fn install(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let candidates = [
        (r"C:\Windows\Fonts\msyh.ttc", "微软雅黑（内存映射）"),
        (r"C:\Windows\Fonts\simhei.ttf", "黑体（内存映射）"),
    ];
    for (path, desc) in candidates {
        match load_mapped(path) {
            Some(data) => {
                fonts.font_data.insert("featherocr-cjk".into(), Arc::new(data));
                for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                    if let Some(list) = fonts.families.get_mut(&family) {
                        list.insert(0, "featherocr-cjk".into());
                    }
                }
                tracing::info!("中文字体：{path}（{desc}）");
                ctx.set_fonts(fonts);
                return;
            }
            None => tracing::warn!("中文字体加载失败，尝试下一个候选：{path}"),
        }
    }
    tracing::warn!("警告：未找到可用中文字体，界面中文将显示为方块");
}

/// 只读内存映射一个字体文件；失败时回退为整读（兼容映射不可用的场景）。
fn load_mapped(path: &str) -> Option<FontData> {
    let file = std::fs::File::open(path).ok()?;
    // SAFETY: 只读映射；Mmap 持有文件句柄，存活期间映射始终有效（只读映射不存在
    // 别的写入者引入数据竞争的问题；系统字体文件在本进程生命周期内不会变化）。
    let mapped = match unsafe { memmap2::Mmap::map(&file) } {
        Ok(m) => m,
        Err(err) => {
            tracing::warn!("内存映射失败（{err}），回退整读：{path}");
            return std::fs::read(path).ok().map(FontData::from_owned);
        }
    };
    // TTC 取 face 0（微软雅黑常规字重）
    Some(FontData::from_blob(Arc::new(mapped), 0))
}
