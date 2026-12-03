//! 应用日志系统。
//!
//! 目标：替代散落的 `eprintln!`，把运行日志统一落盘、按大小轮转，便于内网
//! 部署后远程排查问题。
//!
//! 设计：
//! - 基于 `tracing` + `tracing-subscriber`：engine crate 已有的 `tracing::debug!`
//!   等输出也会统一进入本文件日志。
//! - 文件位于 `%APPDATA%\FeatherOCR\logs\featherocr.log`。
//! - 按大小轮转：单文件超过阈值（默认 8 MB）后重命名为 `.1`、`.2`…，只保留
//!   最近 `keep` 个副本（默认 5 个），不会无限增长。
//! - panic hook：把 panic 信息写入日志（并保留 stderr 输出），崩溃有迹可循。
//! - 日志系统绝不影响主流程：任何写入失败都静默降级，不 panic、不中断程序。
//!
//! 级别过滤：默认 INFO；可用环境变量 `RUST_LOG=trace|debug|info|warn|error`
//! 覆盖（与 tracing 生态惯例一致）。

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};

/// 单个日志文件大小上限（字节）。
pub const DEFAULT_MAX_BYTES: u64 = 8 * 1024 * 1024;
/// 轮转后保留的副本数（.1 到 .N）。
pub const DEFAULT_KEEP: usize = 5;
/// 日志目录名。
const LOG_DIR: &str = "logs";
/// 日志文件名。
const LOG_FILE: &str = "featherocr.log";

/// 当前打开的日志文件及其已写字节数。
///
/// 刻意用裸 `File`（无缓冲）：单条日志一行一写，量小；且进程可能经
/// `std::process::exit` 退出（不运行析构），缓冲层会丢日志——直接写文件
/// 保证任何退出路径都已落盘。
struct CurrentFile {
    writer: File,
    size: u64,
}

struct Inner {
    dir: PathBuf,
    log_name: String,
    max_bytes: u64,
    keep: usize,
    current: Mutex<Option<CurrentFile>>,
}

/// 按大小轮转的文件 writer。实现 `tracing_subscriber::fmt::writer::MakeWriter`。
#[derive(Clone)]
pub struct RollingFileWriter {
    inner: Arc<Inner>,
}

impl RollingFileWriter {
    /// 在 `dir` 下创建 writer；`log_name` 如 `"featherocr.log"`。
    pub fn new(dir: PathBuf, log_name: &str, max_bytes: u64, keep: usize) -> Self {
        Self {
            inner: Arc::new(Inner {
                dir,
                log_name: log_name.to_owned(),
                max_bytes,
                keep: keep.max(1),
                current: Mutex::new(None),
            }),
        }
    }

    /// 打开或复用当前文件（`current` 为 `None` 时创建）。
    fn ensure_open(inner: &Inner, cur: &mut Option<CurrentFile>) -> io::Result<()> {
        if cur.is_some() {
            return Ok(());
        }
        fs::create_dir_all(&inner.dir)?;
        let file =
            OpenOptions::new().create(true).append(true).open(inner.dir.join(&inner.log_name))?;
        let size = file.metadata().map(|m| m.len()).unwrap_or(0);
        *cur = Some(CurrentFile { writer: file, size });
        Ok(())
    }

    /// 轮转：当前文件 → `.1`；`.1` → `.2` …；保留副本数 = `keep - 1`
    /// （总文件数 ≤ `keep`，含当前 `.log`）。
    fn rotate(inner: &Inner) {
        let mut cur = match inner.current.lock() {
            Ok(g) => g,
            Err(_) => return, // 中毒不应发生在正常路径
        };
        // 先丢弃当前文件句柄（关闭文件），再重命名。
        cur.take();
        let base = inner.dir.join(&inner.log_name);
        let max_copy = inner.keep.saturating_sub(1);
        if max_copy == 0 {
            // 不留副本：直接删掉当前文件，下次写入时重建。
            let _ = fs::remove_file(&base);
            return;
        }
        // 先删最老副本，腾出 `.max_copy` 槽位（防止移位时覆盖）。
        let _ = fs::remove_file(base.with_file_name(format!("{}.{}", inner.log_name, max_copy)));
        // 倒序移动：.max_copy-1 → .max_copy … .1 → .2，最后 base → .1
        for i in (1..max_copy).rev() {
            let from = base.with_file_name(format!("{}.{}", inner.log_name, i));
            let to = base.with_file_name(format!("{}.{}", inner.log_name, i + 1));
            let _ = fs::rename(&from, &to);
        }
        let _ = fs::rename(&base, base.with_file_name(format!("{}.1", inner.log_name)));
    }
}

impl Write for RollingFileWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let inner = &self.inner;
        let mut cur = inner.current.lock().map_err(|_| io::Error::other("log mutex poisoned"))?;
        Self::ensure_open(inner, &mut cur)?;
        let Some(cf) = cur.as_mut() else { return Ok(0) };
        let n = cf.writer.write(buf)?;
        cf.size += n as u64;
        if cf.size >= inner.max_bytes {
            drop(cur);
            Self::rotate(inner);
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::writer::MakeWriter<'a> for RollingFileWriter {
    type Writer = RollingFileWriter;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// 解析级别字符串（对应 `RUST_LOG` 惯例）；非法值回退 INFO。
#[cfg(test)]
fn parse_level(value: Option<&str>) -> tracing::Level {
    match value {
        Some("trace") => tracing::Level::TRACE,
        Some("debug") => tracing::Level::DEBUG,
        Some("info") => tracing::Level::INFO,
        Some("warn") => tracing::Level::WARN,
        Some("error") => tracing::Level::ERROR,
        _ => tracing::Level::INFO,
    }
}

/// 全局已初始化标记（防止重复初始化）。
static INITIALIZED: AtomicBool = AtomicBool::new(false);

/// 初始化日志系统：tracing subscriber（文件 writer）+ panic hook。
///
/// 任何失败都**不**中止程序：日志不可用时直接降级（调用方仍可用 stderr）。
/// 幂等：重复调用仅首次生效。
pub fn init() {
    if INITIALIZED.swap(true, Ordering::SeqCst) {
        return;
    }

    let writer = match log_dir()
        .map(|dir| RollingFileWriter::new(dir, LOG_FILE, DEFAULT_MAX_BYTES, DEFAULT_KEEP))
    {
        Ok(w) => w,
        Err(err) => {
            eprintln!("日志初始化失败（忽略，继续运行）：{err}");
            install_panic_hook();
            return;
        }
    };

    // 过滤器：默认级别取 `RUST_LOG`（未设置为 INFO），并屏蔽 ORT 自带的
    // INFO 级图优化噪音（模型加载时会产生数千行，无排查价值）。
    use tracing_subscriber::filter::{EnvFilter, LevelFilter};
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new(LevelFilter::INFO.to_string()))
        .add_directive("featherocr_engine::ort::logging=warn".parse().unwrap())
        .add_directive("ort::logging=warn".parse().unwrap());
    let result = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_target(true)
        .with_thread_names(true)
        .with_env_filter(filter)
        .with_writer(move || writer.clone())
        .try_init();

    if let Err(err) = result {
        eprintln!("日志初始化失败（忽略，继续运行）：{err}");
    }
    install_panic_hook();
    tracing::info!("日志系统就绪");
}

/// 日志文件所在目录：`%APPDATA%\FeatherOCR\logs`。
pub fn log_dir() -> Result<PathBuf> {
    let dir = dirs::config_dir().context("找不到用户配置目录")?.join("FeatherOCR").join(LOG_DIR);
    Ok(dir)
}

/// 格式化一条 panic 信息（供 hook 使用）。
fn format_panic(info: &std::panic::PanicHookInfo<'_>) -> String {
    let payload = info
        .payload()
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
        .unwrap_or("unknown panic payload");
    match info.location() {
        Some(loc) => format!("PANIC: {payload} (at {}:{})", loc.file(), loc.line()),
        None => format!("PANIC: {payload} (location unknown)"),
    }
}

/// 安装 panic hook：把 panic 写入日志文件（尽力而为），并保留 stderr 输出。
fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let msg = format_panic(info);
        eprintln!("{msg}");
        // 写入日志：直接追加一行，避免依赖 tracing（panic 期间全局 subscriber 不可靠）。
        if let Ok(dir) = log_dir() {
            let _ = fs::create_dir_all(&dir);
            let path = dir.join(LOG_FILE);
            if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
                let _ = writeln!(f, "[panic] {msg}");
            }
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(name: &str) -> Self {
            static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = N.fetch_add(1, Ordering::SeqCst);
            let dir =
                std::env::temp_dir().join(format!("featherocr-logging-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("创建临时目录");
            let _ = name;
            Self(dir)
        }
        fn path(&self, file: &str) -> PathBuf {
            self.0.join(file)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn writes_lines_to_file() {
        let tmp = TempDir::new("write");
        let path = tmp.path(LOG_FILE);
        let mut w =
            RollingFileWriter::new(tmp.0.clone(), LOG_FILE, DEFAULT_MAX_BYTES, DEFAULT_KEEP);
        writeln!(w, "hello 日志").unwrap();
        w.flush().unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("hello 日志"), "内容应写入: {text:?}");
    }

    #[test]
    fn rotates_when_over_threshold() {
        let tmp = TempDir::new("rotate");
        let mut w = RollingFileWriter::new(tmp.0.clone(), LOG_FILE, 64, 3);
        // 写 5 段，每段 32 字节 → 第 2 段触发首次轮转
        for i in 0..5u32 {
            let line = format!("line-{i}-{:0<28}\n", "");
            writeln!(w, "{line}").unwrap();
        }
        w.flush().unwrap();
        let files: Vec<String> = fs::read_dir(&tmp.0)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("featherocr.log"))
            .collect();
        // 应有 log（当前）、.1、.2（keep=3 → 最多 3 个文件）
        assert!(files.contains(&LOG_FILE.to_string()), "当前文件应存在: {files:?}");
        assert!(files.contains(&"featherocr.log.1".to_string()), "应有 .1: {files:?}");
        assert!(files.contains(&"featherocr.log.2".to_string()), "应有 .2: {files:?}");
        assert_eq!(files.len(), 3, "不应超过 keep=3: {files:?}");
        // 当前日志文件应包含最新行
        let current = fs::read_to_string(tmp.path(LOG_FILE)).unwrap();
        assert!(current.contains("line-4"), "当前文件应含最新行: {current:?}");
    }

    #[test]
    fn rotate_removes_oldest_beyond_keep() {
        let tmp = TempDir::new("keep");
        let mut w = RollingFileWriter::new(tmp.0.clone(), LOG_FILE, 32, 2);
        for i in 0..8u32 {
            writeln!(w, "line-{i}-{:0<24}\n", "").unwrap();
        }
        w.flush().unwrap();
        let files: Vec<String> = fs::read_dir(&tmp.0)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("featherocr.log") && *n != LOG_FILE)
            .collect();
        assert_eq!(files.len(), 1, "keep=2 时只保留一个副本: {files:?}");
        assert_eq!(files[0], "featherocr.log.1", "应为 .1: {files:?}");
    }

    #[test]
    fn level_parse_falls_back_to_info() {
        assert_eq!(parse_level(None), tracing::Level::INFO);
        assert_eq!(parse_level(Some("trace")), tracing::Level::TRACE);
        assert_eq!(parse_level(Some("debug")), tracing::Level::DEBUG);
        assert_eq!(parse_level(Some("info")), tracing::Level::INFO);
        assert_eq!(parse_level(Some("warn")), tracing::Level::WARN);
        assert_eq!(parse_level(Some("error")), tracing::Level::ERROR);
        assert_eq!(parse_level(Some("bogus")), tracing::Level::INFO);
    }

    #[test]
    fn init_is_idempotent() {
        init();
        init(); // 第二次应直接返回，不重复安装
        assert!(INITIALIZED.load(Ordering::SeqCst));
    }
}
