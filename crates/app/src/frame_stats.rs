//! 调试：GUI 帧耗时统计（仅 `FEATHEROCR_FRAME_STATS=1` 时启用），每秒写一行日志。
//!
//! - `cpu_avg_ms` / `cpu_max_ms`：eframe 报告的上一帧 CPU 耗时（App::ui + 渲染，不含 vsync 等待）；
//! - `gap_max_ms`：相邻两帧的最大墙钟间隔（滚动期间 > 20 ms 即可感知卡顿）。
//!
//! 未启用时只有一次原子读，零开销。

use crate::lock_ext::LockExt;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

struct Stats {
    window_start: Instant,
    last_frame: Option<Instant>,
    frames: u32,
    cpu_sum: f32,
    cpu_max: f32,
    gap_max: f32,
    ui_sum: f32,
    ui_max: f32,
}

impl Stats {
    fn new(now: Instant, last_frame: Option<Instant>) -> Self {
        Self {
            window_start: now,
            last_frame,
            frames: 0,
            cpu_sum: 0.0,
            cpu_max: 0.0,
            gap_max: 0.0,
            ui_sum: 0.0,
            ui_max: 0.0,
        }
    }
}

static ENABLED: OnceLock<bool> = OnceLock::new();
static STATS: Mutex<Option<Stats>> = Mutex::new(None);

/// 是否启用（供调用方决定是否计时）。
pub fn enabled() -> bool {
    *ENABLED.get_or_init(|| std::env::var_os("FEATHEROCR_FRAME_STATS").is_some())
}

/// 记录本帧 `App::ui` 的耗时（布局 + 生成 shape，不含细分三角化与 GL）。
pub fn record_ui(elapsed: Duration) {
    if !enabled() {
        return;
    }
    let ms = elapsed.as_secs_f32() * 1000.0;
    let mut guard = STATS.lock_or_recover();
    let s = guard.get_or_insert_with(|| Stats::new(Instant::now(), None));
    s.ui_sum += ms;
    s.ui_max = s.ui_max.max(ms);
}

/// 每帧调用一次（传 `frame.info().cpu_usage`）。
pub fn record(cpu_usage: Option<f32>) {
    if !*ENABLED.get_or_init(|| std::env::var_os("FEATHEROCR_FRAME_STATS").is_some()) {
        return;
    }
    let now = Instant::now();
    let mut guard = STATS.lock_or_recover();
    let s = guard.get_or_insert_with(|| Stats::new(now, None));
    if let Some(last) = s.last_frame {
        s.gap_max = s.gap_max.max((now - last).as_secs_f32() * 1000.0);
    }
    s.last_frame = Some(now);
    let cpu_ms = cpu_usage.unwrap_or(0.0) * 1000.0;
    s.frames += 1;
    s.cpu_sum += cpu_ms;
    s.cpu_max = s.cpu_max.max(cpu_ms);
    if now - s.window_start >= Duration::from_secs(1) {
        tracing::info!(
            "frame_stats frames={} cpu_avg_ms={:.2} cpu_max_ms={:.2} ui_avg_ms={:.2} ui_max_ms={:.2} gap_max_ms={:.1}",
            s.frames,
            s.cpu_sum / s.frames as f32,
            s.cpu_max,
            s.ui_sum / s.frames as f32,
            s.ui_max,
            s.gap_max
        );
        *s = Stats::new(now, Some(now));
    }
}
