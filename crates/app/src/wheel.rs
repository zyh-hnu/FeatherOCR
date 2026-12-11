//! 鼠标滚轮手感：接管 Windows 按「行」上报的滚轮事件。
//!
//! egui 默认把每格滚轮（40 pt）放进内部缓冲，按「0.1 s 走完 90%」指数平滑放出，
//! 实测帧率稳定（144 Hz、相邻帧 ≤9 ms）时滚动仍显得黏滞、跟手差。这里改为：
//! - 每格 [`POINTS_PER_LINE`] pt（略大于 egui 默认，长设置页少滚几格）；
//! - 自己做更短的平滑（时间常数 [`TAU_SECS`]，约 100 ms 走完 90%，高刷屏上是连续缓动而不是一步跳），每帧把这一步
//!   以「触控板式」事件（Start + Move，Point 单位）交给 egui，egui 当帧直接应用、不再二次平滑。
//!
//! Ctrl/Cmd + 滚轮（缩放）与触控板的像素级事件保持 egui 原样处理。

use std::cell::Cell;

use egui::{Event, MouseWheelSource, MouseWheelUnit, TouchPhase, Vec2};

/// 每格滚轮滚动的距离（pt）。
const POINTS_PER_LINE: f32 = 60.0;
/// 平滑时间常数（秒）：剩余距离按 exp(-dt/τ) 衰减。
const TAU_SECS: f32 = 0.045;

thread_local! {
    /// 尚未放出的滚动距离（GUI 只在主线程运行）。
    static PENDING: Cell<Vec2> = const { Cell::new(Vec2::ZERO) };
    /// 最近一次滚轮事件的修饰键（Shift 横向滚动需在平滑放出的后续帧里保持）。
    static MODIFIERS: Cell<egui::Modifiers> = const { Cell::new(egui::Modifiers::NONE) };
}

/// 新 GUI 会话开始时清空残留（上次关窗时可能还有没放完的距离）。
pub fn reset() {
    PENDING.with(|p| p.set(Vec2::ZERO));
    MODIFIERS.with(|m| m.set(egui::Modifiers::NONE));
}

/// 在 `App::raw_input_hook` 中调用。
pub fn hook(ctx: &egui::Context, raw: &mut egui::RawInput) {
    let mut pending = PENDING.with(Cell::get);
    let mut modifiers = MODIFIERS.with(Cell::get);
    raw.events.retain(|ev| match ev {
        Event::MouseWheel {
            unit: MouseWheelUnit::Line,
            delta,
            phase: TouchPhase::Move,
            modifiers: m,
            ..
        } if !m.ctrl && !m.command => {
            pending += *delta * POINTS_PER_LINE;
            modifiers = *m;
            false
        }
        _ => true,
    });
    MODIFIERS.with(|m| m.set(modifiers));
    if pending == Vec2::ZERO {
        return;
    }
    let dt = raw.predicted_dt.clamp(1.0 / 240.0, 0.1);
    let k = 1.0 - (-dt / TAU_SECS).exp();
    let mut step = pending * k;
    for d in 0..2 {
        // 不足 0.4 pt 的尾巴一次放完（肉眼不可见），避免无限逼近、空转重绘
        if (pending[d] - step[d]).abs() < 0.4 {
            step[d] = pending[d];
        }
    }
    pending -= step;
    PENDING.with(|p| p.set(pending));
    // Start 让 egui 进入「触摸中」状态：随后的 Move 当帧直接生效，不再走它自己的 0.1 s 平滑
    for phase in [TouchPhase::Start, TouchPhase::Move] {
        raw.events.push(Event::MouseWheel {
            unit: MouseWheelUnit::Point,
            delta: step,
            phase,
            source: MouseWheelSource::Unknown,
            modifiers,
        });
    }
    if pending != Vec2::ZERO {
        ctx.request_repaint();
    }
}
