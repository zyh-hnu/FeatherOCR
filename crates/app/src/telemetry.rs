//! 本地使用埋点：把每次识别的耗时、尺寸、结果规模追加到配置目录的 `usage.jsonl`。
//!
//! 原则：
//! - **只记指标，不记内容**——识别出的文本、屏幕像素一概不落盘，日志无隐私信息。
//! - 埋点永不影响主流程：写失败只打 stderr 调试信息，不报错给界面。
//! - 文件超过 32 MB 自动轮转为 `usage-<时间戳>.jsonl`，不会无限增长。
//!
//! 事件由调用方组装（`serde_json::json!`），本模块只负责"追加 + 轮转"这一件小事；
//! 聚合分析见 `tools/usage-report.ps1`，字段说明见 docs/testing.md。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde_json::Value;

/// 单文件上限（字节）：超过则轮转。
pub const ROTATE_BYTES: u64 = 32 * 1024 * 1024;

/// usage.jsonl 的路径（与 config.json 同目录，见 config.rs）。
pub fn usage_path() -> Result<PathBuf> {
    let dir = dirs::config_dir().context("找不到用户配置目录")?.join("FeatherOCR");
    Ok(dir.join("usage.jsonl"))
}

/// 当前时间的 Unix 毫秒（分析脚本按本地时区显示）。
pub fn epoch_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// UTC ISO-8601（毫秒精度），便于人直接翻看日志；不引第三方 chrono 依赖。
pub fn utc_iso_now() -> String {
    iso_from_epoch_ms(epoch_ms())
}

/// epoch 毫秒 → UTC ISO 字符串（`2026-12-03T01:23:45.678Z`）。
fn iso_from_epoch_ms(ms: u64) -> String {
    let (secs, millis) = (ms / 1000, ms % 1000);
    let (y, m, d) = civil_from_days((secs / 86400) as i64);
    let tod = secs % 86400;
    let (h, min, s) = (tod / 3600, (tod % 3600) / 60, tod % 60);
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{min:02}:{s:02}.{millis:03}Z")
}

/// 1970-01-01 起的天数 → 公历年月日（Howard Hinnant 算法）。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// 追加一条事件（best-effort：失败只提示到 stderr，绝不影响识别流程）。
pub fn log(event: &Value) {
    let path = match usage_path() {
        Ok(p) => p,
        Err(err) => {
            tracing::warn!("使用埋点不可用（忽略）：{err}");
            return;
        }
    };
    if let Err(err) = append_event(&path, event, ROTATE_BYTES) {
        tracing::warn!("使用埋点写入失败（忽略）：{err}");
    }
}

/// 核心：追加一行 JSON；文件超过 `rotate_bytes` 时先轮转成带时间戳的备份。
fn append_event(path: &Path, event: &Value, rotate_bytes: u64) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if let Ok(meta) = std::fs::metadata(path)
        && meta.len() > rotate_bytes
    {
        let stamp = utc_iso_now().replace(['-', ':', '.'], "").replace('T', "-");
        let rotated = path.with_file_name(format!("usage-{stamp}.jsonl"));
        let _ = std::fs::rename(path, rotated); // 失败就继续写原文件，不阻塞
    }
    let mut line = serde_json::to_string(event).context("事件序列化失败")?;
    line.push('\n');
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("打开失败：{}", path.display()))?;
    file.write_all(line.as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// 每个测试用独立临时目录，结束即删。
    struct TempDir(PathBuf);
    impl TempDir {
        fn new(name: &str) -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let n = N.fetch_add(1, Ordering::SeqCst);
            let dir = std::env::temp_dir()
                .join(format!("featherocr-telemetry-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("创建临时目录");
            let _ = name;
            Self(dir)
        }
        fn path(&self, file: &str) -> PathBuf {
            self.0.join(file)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn civil_from_days_known_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(10_957), (2000, 1, 1));
        assert_eq!(civil_from_days(20_454), (2026, 1, 1));
        // 闰日：2024-01-01 是 19723，2 月 29 日 = 19723 + 31 + 28 = 19782
        assert_eq!(civil_from_days(19_782), (2024, 2, 29));
    }

    #[test]
    fn iso_from_epoch_known_instant() {
        // 2026-01-01T00:00:00Z = 20454 * 86400 * 1000 ms
        let ms = 20_454u64 * 86_400_000;
        assert_eq!(iso_from_epoch_ms(ms), "2026-01-01T00:00:00.000Z");
        // 半天后
        assert_eq!(iso_from_epoch_ms(ms + 43_200_001), "2026-01-01T12:00:00.001Z");
    }

    #[test]
    fn append_event_writes_jsonl_and_rotates() {
        let tmp = TempDir::new("rotate");
        let path = tmp.path("usage.jsonl");
        // 阈值 10 字节：`{"kind":"a"}\n` 有 14 字节，第二次写入前已超限，应触发轮转
        append_event(&path, &serde_json::json!({"kind":"a"}), 10).expect("写入 1");
        append_event(&path, &serde_json::json!({"kind":"b"}), 10).expect("写入 2");
        let rotated: Vec<_> = std::fs::read_dir(&tmp.0)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("usage-"))
            .collect();
        assert!(!rotated.is_empty(), "超过阈值后应产生轮转文件：{rotated:?}");
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
        assert_eq!(lines.len(), 1, "轮转后原文件只含新事件");
        assert!(lines[0].contains("\"kind\":\"b\""));
        // 轮转文件里是旧内容
        let old = std::fs::read_to_string(tmp.path(&rotated[0])).unwrap();
        assert!(old.contains("\"kind\":\"a\""));
    }

    #[test]
    fn append_event_appends_in_order() {
        let tmp = TempDir::new("append");
        let path = tmp.path("usage.jsonl");
        for i in 0..5 {
            append_event(&path, &serde_json::json!({"i": i}), ROTATE_BYTES).expect("写入");
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
        assert_eq!(lines.len(), 5, "逐条追加 5 行");
        assert!(lines[0].contains("\"i\":0") && lines[4].contains("\"i\":4"));
    }
}
