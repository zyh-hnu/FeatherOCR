//! 配置持久化（JSON，位于用户配置目录）。

use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// 全局快捷键，格式见 `global-hotkey` 的 HotKey::from_str。
    pub hotkey: String,
    /// 识别完成后自动复制到剪贴板。
    pub auto_copy: bool,
    /// 小选区（面积小或文字少）识别后静默复制、不弹结果窗（仅当 auto_copy 开启时生效）。
    pub silent_small: bool,
    /// 推理提供者："cpu" 或 "directml"。
    pub provider: String,
    /// 空闲多少秒后卸载模型（0 = 从不卸载）。
    pub idle_unload_secs: u64,
    /// 启动时后台预热模型（加载后立即卸载，模型页留在系统文件缓存，
    /// 首次真实截图的重载成本从约 370 ms 降到约 100 ms）。
    pub warmup: bool,
    /// 已解析的模型目录绝对路径（首次启动自动解析并缓存，避免每次向上扫目录）。
    pub models_dir: Option<String>,
    /// 已解析的 CPU 版 onnxruntime.dll 绝对路径。
    pub ort_dll_cpu: Option<String>,
    /// 已解析的 DirectML 版 onnxruntime.dll 绝对路径。
    pub ort_dll_dml: Option<String>,
    /// 中西文边界补空格（默认开，见 docs/decisions/0009-cjk-space-post.md）。
    pub insert_cjk_spaces: bool,
    /// 结果弹窗是否显示各阶段耗时。
    pub show_timing: bool,
    /// 截图时附加 CAPTUREBLT：连分层窗口（悬浮 UI / 下拉菜单）一起截入。
    /// 代价：可能把鼠标光标拍进图里干扰识别、个别驱动会闪；OCR 默认关闭。
    pub capture_layered: bool,
    /// 本地使用埋点：识别耗时/尺寸/结果规模写入配置目录的 usage.jsonl。
    /// 只记指标不记识别内容（见 telemetry.rs），用于真实场景的性能优化。
    pub usage_log: bool,
    /// 更新源基础目录：HTTP(S) URL 或本地路径/UNC（见 update.rs 协议）。
    /// 空表示禁用更新检查。
    pub update_url: String,
    /// 启动时在后台自动检查更新（仅当 update_url 非空）。
    pub auto_check_update: bool,
    /// 是否已完成首次使用引导（false 时启动显示 3 步引导）。
    pub onboarded: bool,
    /// 界面主题："auto"（跟随系统）/ "light" / "dark"。
    pub theme: String,
    /// 自动识别剪贴板里新出现的图片（轮询剪贴板序号，默认关闭）。
    pub clipboard_ocr: bool,
    /// 剪贴板图片识别后是否把文字写回剪贴板（默认关闭：避免覆盖用户刚复制、要发给别人的图片）。
    pub clipboard_auto_copy: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            hotkey: "Ctrl+Alt+S".into(),
            auto_copy: true,
            silent_small: true,
            provider: "cpu".into(),
            // 引擎在子进程里，空闲超时即整个进程退出归还内存；按下快捷键时会并行预热，
            // 重载时间被「拖选区」的交互掩盖，所以可以取得比较短。
            idle_unload_secs: 15,
            warmup: true,
            models_dir: None,
            ort_dll_cpu: None,
            ort_dll_dml: None,
            insert_cjk_spaces: true,
            show_timing: false,
            capture_layered: false,
            usage_log: true,
            update_url: String::new(),
            auto_check_update: false,
            onboarded: false,
            theme: "auto".into(),
            clipboard_ocr: false,
            clipboard_auto_copy: false,
        }
    }
}

fn path() -> Result<PathBuf> {
    let dir = dirs::config_dir().context("找不到用户配置目录")?.join("FeatherOCR");
    Ok(dir.join("config.json"))
}

impl Config {
    pub fn load() -> Result<Self> {
        let path = path()?;
        if !path.is_file() {
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("读取配置失败：{}", path.display()))?;
        // Windows 上用 PowerShell 写出的 UTF-8 常带 BOM，serde_json 不接受。
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        serde_json::from_str(text).with_context(|| format!("解析配置失败：{}", path.display()))
    }

    pub fn save(&self) -> Result<()> {
        let path = path()?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = serde_json::to_string_pretty(self)?;
        // 原子写：先写同目录临时文件再 rename 覆盖（Windows 上 std::fs::rename 会替换已存在文件）。
        // 直接 write 在写到一半断电 / 崩溃时会留下截断的 config.json，下次启动解析失败。
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, text).with_context(|| format!("写入配置失败：{}", tmp.display()))?;
        std::fs::rename(&tmp, &path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            anyhow::Error::new(e).context(format!("替换配置失败：{}", path.display()))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_reasonable() {
        let c = Config::default();
        assert_eq!(c.hotkey, "Ctrl+Alt+S");
        assert!(c.auto_copy);
        assert!(c.silent_small, "小选区静默复制默认开启");
        assert_eq!(c.provider, "cpu");
        assert_eq!(c.idle_unload_secs, 15);
        assert!(c.warmup, "启动预热默认开启");
        assert!(c.models_dir.is_none(), "路径缓存默认空（首次启动解析）");
        assert!(c.insert_cjk_spaces, "默认应开启中西文空格后处理");
        assert!(!c.capture_layered, "OCR 默认不截分层窗口（可能拍到光标）");
        assert!(c.usage_log, "使用埋点默认开启（只记指标，不记内容）");
        assert!(c.update_url.is_empty(), "更新源默认空 = 禁用");
        assert!(!c.auto_check_update, "自动检查默认关闭");
        assert_eq!(c.theme, "auto", "主题默认跟随系统");
        assert!(!c.clipboard_ocr, "剪贴板监视默认关闭（避免意外轮询）");
        assert!(!c.clipboard_auto_copy, "剪贴板识别默认不写回剪贴板（不覆盖图片）");
    }

    #[test]
    fn serde_roundtrip() {
        let c = Config { hotkey: "Ctrl+Shift+X".into(), auto_copy: false, ..Default::default() };
        let json = serde_json::to_string(&c).unwrap();
        let back: Config = serde_json::from_str(&json).unwrap();
        assert_eq!(back.hotkey, "Ctrl+Shift+X");
        assert!(!back.auto_copy);
    }

    #[test]
    fn old_config_without_new_fields_loads() {
        // 旧版 config.json 没有 theme / clipboard_ocr，应回落默认值而不是报错
        let back: Config = serde_json::from_str(r#"{"hotkey":"Ctrl+Alt+A"}"#).unwrap();
        assert_eq!(back.hotkey, "Ctrl+Alt+A");
        assert_eq!(back.theme, "auto");
        assert!(!back.clipboard_ocr);
        assert!(!back.clipboard_auto_copy);
    }
}
