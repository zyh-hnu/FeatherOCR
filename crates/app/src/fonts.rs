//! 中文字体加载。
//!
//! 界面默认字体（Ubuntu-Light）不含 CJK，不加载则中文全是方块。
//! 字体文件用**只读内存映射**而不是整读进堆：19.7 MB 的微软雅黑
//! 变成文件页（可被系统在内存压力下直接丢弃），私有提交省约 20 MB。
//! 映射的生命周期跟随 egui FontDefinitions（窗口关闭即解除）。
//!
//! 粗体用独立的 msyhbd.ttc（雅黑粗体）：msyh.ttc 的两个 face 是 YaHei / YaHei UI，
//! 字重都是常规，不能当粗体用。映射是惰性的，只有真正画出粗体字形时才会缺页读入，
//! 常驻内存只多出标题/按钮用到的少量字形页。
//! 找不到粗体文件时，粗体字族退化为常规字重，`has_true_bold()` 返回 false，
//! 调用方（main.rs 的 bold()）据此放大字号来维持层级。

#![allow(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use egui::FontData;

/// 是否加载到了真正的粗体字面（GUI 会话开始时由 `install` 设置）。
static TRUE_BOLD: AtomicBool = AtomicBool::new(false);

/// 当前是否有真粗体可用。
pub fn has_true_bold() -> bool {
    TRUE_BOLD.load(Ordering::Relaxed)
}

/// 把 CJK 字体装进 egui（微软雅黑常规 + 雅黑粗体，缺失时回退黑体）。
pub fn install(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    // （常规字体路径，粗体字体路径，说明）；黑体没有独立粗体文件。
    let candidates = [
        (
            r"C:\Windows\Fonts\msyh.ttc",
            Some(r"C:\Windows\Fonts\msyhbd.ttc"),
            "微软雅黑（内存映射）",
        ),
        (r"C:\Windows\Fonts\simhei.ttf", None, "黑体（内存映射）"),
    ];
    for (path, bold_path, desc) in candidates {
        let Some(data) = load_mapped(path, 0) else {
            tracing::warn!("中文字体加载失败，尝试下一个候选：{path}");
            continue;
        };
        // 粗体：独立文件的 face 0；没有则用常规面兜底，粗体字族恒存在，调用方无需判空。
        let true_bold = bold_path.and_then(|p| load_mapped(p, 0));
        TRUE_BOLD.store(true_bold.is_some(), Ordering::Relaxed);
        let bold = true_bold.unwrap_or_else(|| data.clone());
        fonts.font_data.insert("featherocr-cjk".into(), Arc::new(data));
        fonts.font_data.insert("featherocr-cjk-bold".into(), Arc::new(bold));
        for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            if let Some(list) = fonts.families.get_mut(&family) {
                list.insert(0, "featherocr-cjk".into());
            }
        }
        // 粗体字族保留常规与系统默认字体兜底（同一份 FontData Arc，零额外内存），
        // 避免粗体标题遇到特殊符号时回退缺失变成方块。
        let mut bold_family =
            fonts.families.get(&egui::FontFamily::Proportional).cloned().unwrap_or_default();
        bold_family.insert(0, "featherocr-cjk-bold".into());
        fonts.families.insert(egui::FontFamily::Name("featherocr-cjk-bold".into()), bold_family);
        tracing::info!("中文字体：{path}（{desc}），真粗体：{}", has_true_bold());
        ctx.set_fonts(fonts);
        return;
    }
    tracing::warn!("警告：未找到可用中文字体，界面中文将显示为方块");
}

/// 只读内存映射一个字体文件；失败时回退为整读（兼容映射不可用的场景）。
/// `face` 是 TTC 里的序号；整读回退同样按 `face` 取。
fn load_mapped(path: &str, face: u32) -> Option<FontData> {
    let file = std::fs::File::open(path).ok()?;
    // SAFETY: 只读映射；Mmap 持有文件句柄，存活期间映射始终有效（只读映射不存在
    // 别的写入者引入数据竞争的问题）。
    // 假设：系统字体文件在本进程生命周期内不会被外部截断或改写（C:\Windows\Fonts 需要管理员
    // 权限才能写）。若文件被截断，访问映射页会触发 SIGBUS/访问违例，属 memmap2 已知的不可
    // 完全消除风险，这里接受它；字体来自系统目录而非用户可写路径，风险可控。
    let mapped = match unsafe { memmap2::Mmap::map(&file) } {
        Ok(m) => m,
        Err(err) => {
            tracing::warn!("内存映射失败（{err}），回退整读：{path}");
            return std::fs::read(path).ok().map(FontData::from_owned);
        }
    };
    Some(FontData::from_blob(Arc::new(mapped), face))
}
