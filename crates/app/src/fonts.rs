//! 中文字体加载。
//!
//! 界面默认字体（Ubuntu-Light）不含 CJK，不加载则中文全是方块。
//! 字体文件用**只读内存映射**而不是整读进堆：19.7 MB 的微软雅黑
//! 变成文件页（可被系统在内存压力下直接丢弃），私有提交省约 20 MB。
//! 映射的生命周期跟随 egui FontDefinitions（窗口关闭即解除）。
//!
//! 粗体用同一文件的另一面（msyh.ttc face 1，雅黑粗体）：再映一次同一文件，
//! 物理页由系统共享，不另占内存。`RichText::strong()` 只加深颜色、不换字重，
//! 标题/主按钮要真粗得走 `featherocr-cjk-bold` 字族（见 main.rs 的 bold()）。

#![allow(unsafe_code)]

use std::sync::Arc;

use egui::FontData;

/// 把 CJK 字体装进 egui（微软雅黑 TTC face 0 常规 + face 1 粗体，缺失时回退黑体，再退整读）。
pub fn install(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    // （路径，说明，粗体面在 TTC 里的序号；黑体是单面 TTF，无粗体面，用常规面兜底）
    let candidates = [
        (r"C:\Windows\Fonts\msyh.ttc", "微软雅黑（内存映射）", 1u32),
        (r"C:\Windows\Fonts\simhei.ttf", "黑体（内存映射）", 0u32),
    ];
    for (path, desc, bold_face) in candidates {
        match load_mapped(path, 0) {
            Some(data) => {
                // 粗体：同一文件的另一面；黑体无粗体面时用常规面兜底，粗体字族恒存在，
                // 调用方无需判空（无真粗体时退化为常规字重，即现状）。
                let bold = if bold_face == 0 {
                    data.clone()
                } else {
                    load_mapped(path, bold_face).unwrap_or_else(|| data.clone())
                };
                fonts.font_data.insert("featherocr-cjk".into(), Arc::new(data));
                fonts.font_data.insert("featherocr-cjk-bold".into(), Arc::new(bold));
                for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                    if let Some(list) = fonts.families.get_mut(&family) {
                        list.insert(0, "featherocr-cjk".into());
                    }
                }
                fonts.families.insert(
                    egui::FontFamily::Name("featherocr-cjk-bold".into()),
                    vec!["featherocr-cjk-bold".into()],
                );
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
/// `face` 是 TTC 里的序号（0=常规，1=粗体）；整读回退只能取 face 0，粗体退化为常规。
fn load_mapped(path: &str, face: u32) -> Option<FontData> {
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
    // TTC 取指定面；同一文件映两次时物理页由系统共享，不另占内存。
    Some(FontData::from_blob(Arc::new(mapped), face))
}
