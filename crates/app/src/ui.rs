//! 桌面界面（egui）：仅在 GUI 会话期间创建，关窗即随 eframe 销毁以保持低内存。
//!
//! 全部控件（开关、滑块、分段胶囊、图标）均由 `egui::Painter` 矢量绘制，不加载额外位图资源；
//! 连续交互（滑块拖拽、文本编辑）只在松手或失焦时落盘，避免拖慢主线程。

use crate::lock_ext::LockExt;
use std::time::{Duration, Instant};

use eframe::egui;

use crate::autostart;
use crate::clipboard_watch;
use crate::fonts;
use crate::state::{Shared, UpdateState, View};
use crate::worker::Trigger;

/// 强调色（羽毛蓝）：主按钮、选中页签、开关与进度条。
const ACCENT: egui::Color32 = egui::Color32::from_rgb(45, 127, 249);
const ACCENT_HOVER: egui::Color32 = egui::Color32::from_rgb(66, 142, 255);
const ACCENT_PRESSED: egui::Color32 = egui::Color32::from_rgb(34, 108, 224);

/// 粗体字族（微软雅黑粗体 msyhbd.ttc，见 fonts::install）。
///
/// `RichText::strong()` 只加深颜色、不换字重；标题/主按钮用这个才真粗。
fn bold(size: f32) -> egui::FontId {
    let size = if fonts::has_true_bold() { size } else { size + 1.0 };
    egui::FontId::new(size, egui::FontFamily::Name("featherocr-cjk-bold".into()))
}

/// 配置里的主题名 → egui 主题偏好（未知值按「跟随系统」）。
fn theme_pref(name: &str) -> egui::ThemePreference {
    match name {
        "light" => egui::ThemePreference::Light,
        "dark" => egui::ThemePreference::Dark,
        _ => egui::ThemePreference::System,
    }
}

/// 按当前是否深色主题在两种颜色里选一个。
fn themed(ui: &egui::Ui, light: egui::Color32, dark: egui::Color32) -> egui::Color32 {
    if ui.visuals().dark_mode { dark } else { light }
}

fn text_primary(ui: &egui::Ui) -> egui::Color32 {
    themed(ui, egui::Color32::from_rgb(24, 28, 36), egui::Color32::from_rgb(234, 238, 245))
}

fn text_secondary(ui: &egui::Ui) -> egui::Color32 {
    themed(ui, egui::Color32::from_rgb(104, 113, 128), egui::Color32::from_rgb(148, 157, 172))
}

/// 初始化浅色与深色两套主题样式与滚动条外观。
pub fn apply_visuals(ctx: &egui::Context, theme: &str) {
    ctx.set_visuals_of(egui::Theme::Light, light_visuals());
    ctx.set_visuals_of(egui::Theme::Dark, dark_visuals());
    ctx.set_theme(theme_pref(theme));

    for t in [egui::Theme::Light, egui::Theme::Dark] {
        ctx.style_mut_of(t, |s| {
            s.spacing.item_spacing = egui::vec2(10.0, 10.0);
            s.spacing.button_padding = egui::vec2(12.0, 6.0);
            s.spacing.interact_size = egui::vec2(8.0, 26.0);
            // 细长柔灰滚动条 + 右侧预留 11px 呼吸槽位，避免黑条压住卡片边框
            s.spacing.scroll = egui::style::ScrollStyle {
                floating: true,
                foreground_color: false,
                bar_width: 6.0,
                floating_width: 4.5,
                floating_allocated_width: 11.0,
                bar_inner_margin: 3.0,
                bar_outer_margin: 1.0,
                handle_min_length: 28.0,
                dormant_background_opacity: 0.0,
                active_background_opacity: 0.0,
                interact_background_opacity: 0.0,
                dormant_handle_opacity: 0.45,
                active_handle_opacity: 0.78,
                interact_handle_opacity: 1.0,
                ..egui::style::ScrollStyle::floating()
            };
        });
    }
}

fn light_visuals() -> egui::Visuals {
    let rgb = egui::Color32::from_rgb;
    let mut v = egui::Visuals::light();
    v.panel_fill = rgb(244, 246, 249);
    v.faint_bg_color = rgb(233, 237, 243);
    v.extreme_bg_color = rgb(255, 255, 255);
    v.hyperlink_color = ACCENT;
    v.selection.bg_fill = egui::Color32::from_rgba_premultiplied(45, 127, 249, 55);
    v.selection.stroke = egui::Stroke::new(1.0, ACCENT);

    v.widgets.noninteractive.bg_fill = rgb(236, 240, 245);
    v.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, rgb(225, 229, 236));
    v.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0, rgb(92, 100, 114));

    // bg_fill 用于滚动条滑块等轨道填充，使用柔和中性灰
    v.widgets.inactive.bg_fill = rgb(198, 205, 216);
    v.widgets.hovered.bg_fill = rgb(160, 170, 185);
    v.widgets.active.bg_fill = rgb(124, 136, 154);

    v.widgets.inactive.weak_bg_fill = rgb(255, 255, 255);
    v.widgets.hovered.weak_bg_fill = rgb(240, 245, 252);
    v.widgets.active.weak_bg_fill = rgb(226, 235, 249);

    v.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, rgb(206, 212, 221));
    v.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, rgb(162, 185, 218));
    v.widgets.active.bg_stroke = egui::Stroke::new(1.0, ACCENT);

    v.widgets.inactive.fg_stroke = egui::Stroke::new(1.0, rgb(32, 37, 45));
    v.widgets.hovered.fg_stroke = egui::Stroke::new(1.5, rgb(16, 20, 28));
    v.widgets.active.fg_stroke = egui::Stroke::new(1.5, rgb(12, 16, 24));

    let round = egui::CornerRadius::same(8);
    v.widgets.noninteractive.corner_radius = round;
    v.widgets.inactive.corner_radius = round;
    v.widgets.hovered.corner_radius = round;
    v.widgets.active.corner_radius = round;
    v.widgets.open.corner_radius = round;
    v.window_corner_radius = egui::CornerRadius::same(12);
    v.menu_corner_radius = egui::CornerRadius::same(10);
    v.disabled_alpha = 0.48;
    v
}

fn dark_visuals() -> egui::Visuals {
    let rgb = egui::Color32::from_rgb;
    let mut v = egui::Visuals::dark();
    v.panel_fill = rgb(21, 23, 28);
    v.faint_bg_color = rgb(33, 37, 45);
    v.extreme_bg_color = rgb(17, 19, 24);
    v.hyperlink_color = ACCENT;
    v.selection.bg_fill = egui::Color32::from_rgba_unmultiplied(45, 127, 249, 85);
    v.selection.stroke = egui::Stroke::new(1.0, ACCENT);

    v.widgets.noninteractive.bg_fill = rgb(40, 44, 54);
    v.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, rgb(46, 51, 62));
    v.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0, rgb(156, 165, 180));

    v.widgets.inactive.bg_fill = rgb(72, 79, 94);
    v.widgets.hovered.bg_fill = rgb(96, 106, 124);
    v.widgets.active.bg_fill = rgb(122, 134, 154);

    v.widgets.inactive.weak_bg_fill = rgb(38, 42, 50);
    v.widgets.hovered.weak_bg_fill = rgb(48, 56, 70);
    v.widgets.active.weak_bg_fill = rgb(56, 68, 88);

    v.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, rgb(60, 66, 78));
    v.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, rgb(92, 114, 148));
    v.widgets.active.bg_stroke = egui::Stroke::new(1.0, ACCENT);

    v.widgets.inactive.fg_stroke = egui::Stroke::new(1.0, rgb(224, 228, 236));
    v.widgets.hovered.fg_stroke = egui::Stroke::new(1.5, rgb(246, 248, 252));
    v.widgets.active.fg_stroke = egui::Stroke::new(1.5, egui::Color32::WHITE);

    let round = egui::CornerRadius::same(8);
    v.widgets.noninteractive.corner_radius = round;
    v.widgets.inactive.corner_radius = round;
    v.widgets.hovered.corner_radius = round;
    v.widgets.active.corner_radius = round;
    v.widgets.open.corner_radius = round;
    v.window_corner_radius = egui::CornerRadius::same(12);
    v.menu_corner_radius = egui::CornerRadius::same(10);
    v.disabled_alpha = 0.45;
    v
}

/// 统一卡片容器：浅色下纯白、深色下略亮于面板，配细描边与舒适内边距。
fn card_frame(ui: &egui::Ui) -> egui::Frame {
    egui::Frame::group(ui.style())
        .fill(themed(ui, egui::Color32::WHITE, egui::Color32::from_rgb(29, 32, 39)))
        .stroke(egui::Stroke::new(
            1.0,
            themed(ui, egui::Color32::from_rgb(225, 229, 236), egui::Color32::from_rgb(46, 51, 62)),
        ))
        .corner_radius(egui::CornerRadius::same(12))
        .inner_margin(egui::Margin::symmetric(16, 14))
}

/// 卡片内细分割线，避免堆叠文字视觉拥挤。
fn hairline(ui: &mut egui::Ui) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 1.0), egui::Sense::hover());
    let color =
        themed(ui, egui::Color32::from_rgb(237, 240, 245), egui::Color32::from_rgb(40, 44, 54));
    ui.painter().hline(rect.x_range(), rect.center().y, egui::Stroke::new(1.0, color));
}

/// 主强调色按钮（带悬停/按下态）。
fn accent_button(ui: &mut egui::Ui, label: &str, min_size: egui::Vec2, font_size: f32) -> bool {
    let font = bold(font_size);
    let galley = ui.painter().layout_no_wrap(label.to_string(), font, egui::Color32::WHITE);
    let desired = egui::vec2((galley.size().x + 28.0).max(min_size.x), min_size.y);
    let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let fill = if resp.is_pointer_button_down_on() {
            ACCENT_PRESSED
        } else if resp.hovered() {
            ACCENT_HOVER
        } else {
            ACCENT
        };
        ui.painter().rect_filled(rect, egui::CornerRadius::same(8), fill);
        let text_pos = egui::pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        );
        ui.painter().galley(text_pos, galley, egui::Color32::WHITE);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// 顶栏「隐藏到托盘」按钮：矢量绘制托盘收起图标 + 文字，杜绝字符缺失方块。
fn tray_hide_button(ui: &mut egui::Ui) -> bool {
    let font = egui::FontId::new(12.5, egui::FontFamily::Proportional);
    let text_color = text_primary(ui);
    let galley = ui.painter().layout_no_wrap("隐藏到托盘".into(), font, text_color);
    let icon_w = 13.0;
    let gap = 6.0;
    let pad_x = 11.0;
    let size = egui::vec2(pad_x * 2.0 + icon_w + gap + galley.size().x, 28.0);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let visuals = ui.style().interact(&resp);
        let fill = if resp.is_pointer_button_down_on() || resp.hovered() {
            visuals.weak_bg_fill
        } else {
            themed(ui, egui::Color32::WHITE, egui::Color32::from_rgb(35, 39, 47))
        };
        let stroke = if resp.hovered() || resp.is_pointer_button_down_on() {
            visuals.bg_stroke
        } else {
            egui::Stroke::new(
                1.0,
                themed(
                    ui,
                    egui::Color32::from_rgb(214, 220, 228),
                    egui::Color32::from_rgb(56, 62, 74),
                ),
            )
        };
        ui.painter().rect(
            rect,
            egui::CornerRadius::same(8),
            fill,
            stroke,
            egui::StrokeKind::Inside,
        );

        // 矢量图标：下方托盘槽 + 向下箭头
        let p = ui.painter();
        let icon_color = if resp.hovered() { text_primary(ui) } else { text_secondary(ui) };
        let st = egui::Stroke::new(1.4, icon_color);
        let cx = rect.left() + pad_x + icon_w * 0.5;
        let cy = rect.center().y;
        // 向下箭杆与箭头
        p.line_segment([egui::pos2(cx, cy - 4.5), egui::pos2(cx, cy + 1.5)], st);
        p.line_segment([egui::pos2(cx - 3.0, cy - 1.2), egui::pos2(cx, cy + 1.8)], st);
        p.line_segment([egui::pos2(cx + 3.0, cy - 1.2), egui::pos2(cx, cy + 1.8)], st);
        // 托盘底框 ⊔
        p.line_segment([egui::pos2(cx - 5.0, cy + 2.0), egui::pos2(cx - 5.0, cy + 4.8)], st);
        p.line_segment([egui::pos2(cx - 5.0, cy + 4.8), egui::pos2(cx + 5.0, cy + 4.8)], st);
        p.line_segment([egui::pos2(cx + 5.0, cy + 4.8), egui::pos2(cx + 5.0, cy + 2.0)], st);

        let text_pos =
            egui::pos2(rect.left() + pad_x + icon_w + gap, rect.center().y - galley.size().y * 0.5);
        p.galley(text_pos, galley, icon_color);
    }
    resp.on_hover_text("关闭窗口并保留托盘后台运行（Esc）")
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

/// 顶栏左侧分段页签（「识别结果」|「设置」）：透明未选中态，仅在选中/悬停时呈现胶囊。
fn segmented_tabs(ui: &mut egui::Ui, view: View) -> Option<View> {
    let mut picked = None;
    let track_stroke = egui::Stroke::new(
        1.0,
        themed(ui, egui::Color32::from_rgb(222, 226, 234), egui::Color32::from_rgb(44, 49, 60)),
    );
    egui::Frame::default()
        .fill(ui.style().visuals.faint_bg_color)
        .stroke(track_stroke)
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(egui::Margin::same(3))
        .show(ui, |ui| {
            ui.scope_builder(
                egui::UiBuilder::new().layout(egui::Layout::left_to_right(egui::Align::Center)),
                |ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    for (target, label) in [(View::Result, "识别结果"), (View::Settings, "设置")]
                    {
                        if segment_item(ui, label, view == target, 80.0, 28.0, 13.5) {
                            picked = Some(target);
                        }
                    }
                },
            );
        });
    picked
}

/// 通用分段胶囊控件（用于主题、推理设备等互斥选择）。
fn segmented_pills(ui: &mut egui::Ui, current: &mut String, options: &[(&str, &str)]) -> bool {
    let mut changed = false;
    let track_stroke = egui::Stroke::new(
        1.0,
        themed(ui, egui::Color32::from_rgb(222, 226, 234), egui::Color32::from_rgb(46, 51, 62)),
    );
    egui::Frame::default()
        .fill(ui.style().visuals.faint_bg_color)
        .stroke(track_stroke)
        .corner_radius(egui::CornerRadius::same(9))
        .inner_margin(egui::Margin::same(3))
        .show(ui, |ui| {
            ui.scope_builder(
                egui::UiBuilder::new().layout(egui::Layout::left_to_right(egui::Align::Center)),
                |ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    for &(value, label) in options {
                        let active = current == value;
                        if segment_item(ui, label, active, 0.0, 26.0, 12.5) && !active {
                            *current = value.to_owned();
                            changed = true;
                        }
                    }
                },
            );
        });
    changed
}

fn segment_item(
    ui: &mut egui::Ui,
    label: &str,
    active: bool,
    min_width: f32,
    height: f32,
    font_size: f32,
) -> bool {
    let font = if active {
        bold(font_size)
    } else {
        egui::FontId::new(font_size, egui::FontFamily::Proportional)
    };
    let text_color = if active {
        egui::Color32::WHITE
    } else {
        themed(ui, egui::Color32::from_rgb(76, 84, 98), egui::Color32::from_rgb(176, 184, 198))
    };
    let galley = ui.painter().layout_no_wrap(label.to_string(), font, text_color);
    let desired = egui::vec2((galley.size().x + 24.0).max(min_width), height);
    let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        if active {
            let fill = if resp.hovered() { ACCENT_HOVER } else { ACCENT };
            p.rect_filled(rect, egui::CornerRadius::same(7), fill);
        } else if resp.hovered() {
            let hover_fill = themed(
                ui,
                egui::Color32::from_black_alpha(12),
                egui::Color32::from_white_alpha(16),
            );
            p.rect_filled(rect, egui::CornerRadius::same(7), hover_fill);
        }
        let final_color = if !active && resp.hovered() { text_primary(ui) } else { text_color };
        let text_pos = egui::pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        );
        p.galley(text_pos, galley, final_color);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// 顶栏右侧状态胶囊：明确左点右字，固定紧凑高度，超宽自动截断。
fn status_pill(ui: &mut egui::Ui, status: &str) {
    let max_text_w = (ui.available_width() - 36.0).clamp(90.0, 320.0);
    let mut job = egui::text::LayoutJob::simple_singleline(
        status.to_string(),
        egui::FontId::new(12.5, egui::FontFamily::Proportional),
        themed(ui, egui::Color32::from_rgb(78, 86, 100), egui::Color32::from_rgb(184, 192, 206)),
    );
    job.wrap = egui::text::TextWrapping {
        max_width: max_text_w,
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    let galley = ui.painter().layout_job(job);
    let pad_left = 11.0;
    let dot_r = 3.5;
    let gap = 7.0;
    let pad_right = 12.0;
    let width = pad_left + dot_r * 2.0 + gap + galley.size().x + pad_right;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, 28.0), egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        p.rect(
            rect,
            egui::CornerRadius::same(14),
            themed(ui, egui::Color32::WHITE, egui::Color32::from_rgb(31, 35, 43)),
            egui::Stroke::new(
                1.0,
                themed(
                    ui,
                    egui::Color32::from_rgb(224, 229, 236),
                    egui::Color32::from_rgb(48, 53, 64),
                ),
            ),
            egui::StrokeKind::Inside,
        );
        let dot_center = egui::pos2(rect.left() + pad_left + dot_r, rect.center().y);
        p.circle_filled(dot_center, dot_r, status_color(status));
        let text_pos = egui::pos2(
            rect.left() + pad_left + dot_r * 2.0 + gap,
            rect.center().y - galley.size().y * 0.5,
        );
        p.galley(
            text_pos,
            galley,
            themed(
                ui,
                egui::Color32::from_rgb(78, 86, 100),
                egui::Color32::from_rgb(184, 192, 206),
            ),
        );
    }
    resp.on_hover_text(status);
}

/// 现代胶囊开关：平滑过渡动画，零额外内存。
fn toggle_switch(ui: &mut egui::Ui, on: &mut bool) -> egui::Response {
    let size = egui::vec2(38.0, 21.0);
    let (rect, mut resp) = ui.allocate_exact_size(size, egui::Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    if ui.is_rect_visible(rect) {
        let t = ui.ctx().animate_bool_responsive(resp.id, *on);
        let off_bg = if resp.hovered() {
            themed(ui, egui::Color32::from_rgb(186, 194, 208), egui::Color32::from_rgb(78, 86, 102))
        } else {
            themed(ui, egui::Color32::from_rgb(206, 213, 224), egui::Color32::from_rgb(62, 68, 82))
        };
        let on_bg = if resp.hovered() { ACCENT_HOVER } else { ACCENT };
        let track_color = off_bg.lerp_to_gamma(on_bg, t);
        let p = ui.painter();
        p.rect_filled(rect, egui::CornerRadius::same(11), track_color);
        if !*on {
            p.rect_stroke(
                rect,
                egui::CornerRadius::same(11),
                egui::Stroke::new(
                    1.0,
                    themed(
                        ui,
                        egui::Color32::from_rgb(184, 192, 206),
                        egui::Color32::from_rgb(80, 88, 104),
                    ),
                ),
                egui::StrokeKind::Inside,
            );
        }
        let margin = 2.5;
        let r = (size.y - margin * 2.0) * 0.5;
        let x = egui::lerp((rect.left() + margin + r)..=(rect.right() - margin - r), t);
        let center = egui::pos2(x, rect.center().y);
        // 浅色主题下给圆形滑钮补一层极淡的投影，增强立体层次
        if !ui.visuals().dark_mode {
            p.circle_filled(center + egui::vec2(0.0, 0.8), r, egui::Color32::from_black_alpha(28));
        }
        p.circle_filled(center, r, egui::Color32::WHITE);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// 一行规范的开关设置项：左标题+说明，右胶囊开关；整行悬浮高亮且点击可切换。
fn setting_toggle_row(ui: &mut egui::Ui, value: &mut bool, title: &str, desc: &str) -> bool {
    let mut changed = false;
    let total_w = ui.available_width();
    let switch_col_w = 50.0;
    let text_w = (total_w - switch_col_w).max(120.0);

    let row_resp = ui.allocate_ui(egui::vec2(total_w, 0.0), |ui| {
        let hover_bg_idx = ui.painter().add(egui::Shape::Noop);
        let inner = ui.horizontal(|ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(text_w, 0.0),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(title).size(13.5).color(text_primary(ui)),
                        )
                        .selectable(false)
                        .wrap(),
                    );
                    if !desc.is_empty() {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(desc).size(11.8).color(text_secondary(ui)),
                            )
                            .selectable(false)
                            .wrap(),
                        );
                    }
                },
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if toggle_switch(ui, value).changed() {
                    changed = true;
                }
            });
        });
        let row_rect = inner.response.rect;
        // 若用户点了行内空白或文字，同样触发开关（避免与右侧开关重复计两次）
        let click_rect = egui::Rect::from_min_max(
            row_rect.min,
            egui::pos2((row_rect.right() - switch_col_w).max(row_rect.left()), row_rect.bottom()),
        );
        let text_resp = ui.interact(click_rect, ui.scope_id().with(title), egui::Sense::click());
        if text_resp.clicked() {
            *value = !*value;
            changed = true;
        }
        let hovered = row_rect
            .expand2(egui::vec2(6.0, 4.0))
            .contains(ui.ctx().pointer_hover_pos().unwrap_or(egui::Pos2::new(-1.0, -1.0)));
        if hovered {
            let tint = themed(
                ui,
                egui::Color32::from_rgba_unmultiplied(45, 127, 249, 10),
                egui::Color32::from_rgba_unmultiplied(255, 255, 255, 10),
            );
            ui.painter().set(
                hover_bg_idx,
                egui::epaint::RectShape::filled(
                    row_rect.expand2(egui::vec2(6.0, 4.0)),
                    egui::CornerRadius::same(8),
                    tint,
                ),
            );
        }
        text_resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    });
    let _ = row_resp;
    changed
}

/// 丝滑矢量滑块：线形映射到整数区间，无死区卡顿，返回是否正在按压/拖动（松手后才落盘）。
fn modern_slider(ui: &mut egui::Ui, value: &mut u64, min: u64, max: u64) -> bool {
    let width = ui.available_width().max(160.0);
    let height = 26.0;
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click_and_drag());
    let thumb_pad = 9.0;
    let track_left = rect.left() + thumb_pad;
    let track_right = (rect.right() - thumb_pad).max(track_left + 1.0);
    let track_span = track_right - track_left;

    let interacting = resp.is_pointer_button_down_on();
    if interacting && let Some(pos) = resp.interact_pointer_pos() {
        let t = ((pos.x - track_left) / track_span).clamp(0.0, 1.0);
        let next = min + ((max - min) as f32 * t).round() as u64;
        if next != *value {
            *value = next;
        }
    }

    if resp.has_focus() {
        let step = if ui.input(|i| i.modifiers.shift) { 10 } else { 1 };
        if ui.input(|i| i.key_pressed(egui::Key::ArrowLeft)) && *value > min {
            *value = value.saturating_sub(step).max(min);
        }
        if ui.input(|i| i.key_pressed(egui::Key::ArrowRight)) && *value < max {
            *value = value.saturating_add(step).min(max);
        }
    }

    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let t = ((*value).clamp(min, max) - min) as f32 / (max - min).max(1) as f32;
        let thumb_x = track_left + track_span * t;
        let cy = rect.center().y;

        // 背景轨道
        let track_rect = egui::Rect::from_min_max(
            egui::pos2(track_left, cy - 2.5),
            egui::pos2(track_right, cy + 2.5),
        );
        let rail_color =
            themed(ui, egui::Color32::from_rgb(220, 226, 235), egui::Color32::from_rgb(52, 58, 72));
        p.rect_filled(track_rect, egui::CornerRadius::same(3), rail_color);

        // 已选进度填充
        if thumb_x > track_left {
            let fill_rect = egui::Rect::from_min_max(
                egui::pos2(track_left, cy - 2.5),
                egui::pos2(thumb_x, cy + 2.5),
            );
            p.rect_filled(fill_rect, egui::CornerRadius::same(3), ACCENT);
        }

        // 圆形滑块 + 悬停光晕
        let center = egui::pos2(thumb_x, cy);
        let active_or_hover = interacting || resp.hovered();
        if active_or_hover {
            p.circle_filled(
                center,
                13.0,
                egui::Color32::from_rgba_unmultiplied(
                    45,
                    127,
                    249,
                    if interacting { 48 } else { 28 },
                ),
            );
        }
        let r = if active_or_hover { 8.5 } else { 7.5 };
        if !ui.visuals().dark_mode {
            p.circle_filled(center + egui::vec2(0.0, 1.0), r, egui::Color32::from_black_alpha(26));
        }
        p.circle_filled(center, r, egui::Color32::WHITE);
        p.circle_stroke(center, r, egui::Stroke::new(2.0, ACCENT));
    }

    resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    interacting
}

/// 预设时间胶囊按钮。
fn preset_chip(ui: &mut egui::Ui, label: &str, active: bool) -> bool {
    let font = egui::FontId::new(12.0, egui::FontFamily::Proportional);
    let text_color = if active { ACCENT } else { text_secondary(ui) };
    let galley = ui.painter().layout_no_wrap(label.to_string(), font, text_color);
    let size = egui::vec2(galley.size().x + 18.0, 24.0);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let (fill, stroke_color) = if active {
            (
                themed(
                    ui,
                    egui::Color32::from_rgba_unmultiplied(45, 127, 249, 22),
                    egui::Color32::from_rgba_unmultiplied(45, 127, 249, 44),
                ),
                ACCENT,
            )
        } else if resp.hovered() {
            (
                themed(
                    ui,
                    egui::Color32::from_rgb(240, 244, 250),
                    egui::Color32::from_rgb(44, 50, 62),
                ),
                themed(
                    ui,
                    egui::Color32::from_rgb(184, 198, 220),
                    egui::Color32::from_rgb(80, 94, 118),
                ),
            )
        } else {
            (
                themed(
                    ui,
                    egui::Color32::from_rgb(246, 248, 251),
                    egui::Color32::from_rgb(35, 39, 48),
                ),
                themed(
                    ui,
                    egui::Color32::from_rgb(222, 227, 235),
                    egui::Color32::from_rgb(52, 58, 70),
                ),
            )
        };
        p.rect(
            rect,
            egui::CornerRadius::same(12),
            fill,
            egui::Stroke::new(1.0, stroke_color),
            egui::StrokeKind::Inside,
        );
        let text_pos = egui::pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        );
        p.galley(
            text_pos,
            galley,
            if resp.hovered() && !active { text_primary(ui) } else { text_color },
        );
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// 状态圆点颜色：红=出错，黄=进行中，绿=完成/就绪，灰=其他。
fn status_color(status: &str) -> egui::Color32 {
    if status.contains("失败") || status.contains("错误") {
        egui::Color32::from_rgb(216, 66, 56)
    } else if status.contains("选区中") || status.contains("识别中") {
        egui::Color32::from_rgb(218, 138, 24)
    } else if status.contains("完成")
        || status.contains("就绪")
        || status.contains("已复制")
        || status.contains("已保存")
    {
        egui::Color32::from_rgb(38, 162, 74)
    } else {
        egui::Color32::from_rgb(132, 140, 154)
    }
}

/// 结果/设置窗口（每个 GUI 会话重建；共享状态都在 Controller 里）。
pub struct FeatherApp {
    ctrl: Shared,
    auto_close_at: Option<Instant>,
    /// 缓存版本号字符串（例如 "v0.1.0"），避免每帧格式化分配。
    version_label: String,
    /// 引导当前步骤（0..3）。
    onboard_step: usize,
    /// 快捷键输入框内容已变、尚未落盘（失焦/回车时再写盘）。
    hotkey_dirty: bool,
    /// 空闲卸载滑块/数值框正在拖动或编辑，松手后再一次性写盘。
    idle_dirty: bool,
    /// 更新源输入框内容已变、尚未落盘（失焦/回车后再写盘）。
    update_url_dirty: bool,
    /// 开机自启当前状态（会话开始时读注册表，切换时同步）。
    autostart: bool,
    /// 最近一次有效的快捷键文本（输入非法时还原用，非法值绝不落盘）。
    hotkey_saved: String,
}

impl FeatherApp {
    pub fn new(ctrl: Shared, auto_close_at: Option<Instant>) -> Self {
        crate::wheel::reset();
        let hotkey_saved = ctrl.config.lock_or_recover().hotkey.clone();
        Self {
            hotkey_saved,
            ctrl,
            auto_close_at,
            version_label: format!("v{}", featherocr_engine::VERSION),
            onboard_step: 0,
            hotkey_dirty: false,
            idle_dirty: false,
            update_url_dirty: false,
            autostart: autostart::is_enabled(),
        }
    }

    fn flush_pending_saves(&mut self) {
        // 切页 / 关窗时把还没提交的输入落盘，并让改动热生效（与 update 里的提交路径一致）。
        let (hotkey_was_dirty, worker_was_dirty) = (self.hotkey_dirty, self.idle_dirty);
        self.flush_pending_saves_inner();
        if worker_was_dirty {
            self.ctrl.apply_worker_settings();
        }
        if hotkey_was_dirty {
            let hotkey = self.ctrl.config.lock_or_recover().hotkey.clone();
            self.ctrl.apply_hotkey(&hotkey);
        }
    }

    fn flush_pending_saves_inner(&mut self) {
        if self.hotkey_dirty || self.idle_dirty || self.update_url_dirty {
            if self.hotkey_dirty {
                // 关窗/切页时输入框里可能还是写到一半的非法值：还原，不落盘
                let mut c = self.ctrl.config.lock_or_recover();
                if crate::hotkey::is_valid(&c.hotkey) {
                    self.hotkey_saved = c.hotkey.clone();
                } else {
                    c.hotkey = self.hotkey_saved.clone();
                }
            }
            self.hotkey_dirty = false;
            self.idle_dirty = false;
            self.update_url_dirty = false;
            let _ = self.ctrl.save_config();
        }
    }

    fn ui_result(&self, ui: &mut egui::Ui) {
        // ---- 错误指引（模型/dll 缺失等）：柔和提示卡片 ----
        if let Some(hint) = self.ctrl.error_hint.lock_or_recover().clone() {
            card_frame(ui)
                .fill(themed(
                    ui,
                    egui::Color32::from_rgb(254, 241, 240),
                    egui::Color32::from_rgb(54, 32, 32),
                ))
                .stroke(egui::Stroke::new(
                    1.0,
                    themed(
                        ui,
                        egui::Color32::from_rgb(238, 178, 172),
                        egui::Color32::from_rgb(118, 60, 58),
                    ),
                ))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        // 矢量警示图标
                        let (icon_rect, _) =
                            ui.allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::hover());
                        let err_c = themed(
                            ui,
                            egui::Color32::from_rgb(198, 52, 42),
                            egui::Color32::from_rgb(255, 132, 120),
                        );
                        let c = icon_rect.center();
                        ui.painter().add(egui::Shape::closed_line(
                            vec![
                                egui::pos2(c.x, c.y - 6.0),
                                egui::pos2(c.x + 6.5, c.y + 5.5),
                                egui::pos2(c.x - 6.5, c.y + 5.5),
                            ],
                            egui::Stroke::new(1.5, err_c),
                        ));
                        ui.painter().line_segment(
                            [egui::pos2(c.x, c.y - 2.2), egui::pos2(c.x, c.y + 1.5)],
                            egui::Stroke::new(1.5, err_c),
                        );
                        ui.painter().circle_filled(egui::pos2(c.x, c.y + 3.6), 0.9, err_c);
                        ui.label(egui::RichText::new("无法识别").font(bold(14.0)).color(err_c));
                    });
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new(&hint).size(13.0).color(themed(
                        ui,
                        egui::Color32::from_rgb(122, 54, 48),
                        egui::Color32::from_rgb(236, 184, 176),
                    )));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("打开日志目录").clicked() {
                            let dir = crate::logging::log_dir().unwrap_or_else(|_| {
                                std::path::PathBuf::from(
                                    std::env::var("APPDATA").unwrap_or_default(),
                                )
                            });
                            let _ = std::process::Command::new("explorer").arg(dir).spawn();
                        }
                        if ui.button("复制错误信息").clicked()
                            && let Ok(mut cb) = arboard::Clipboard::new()
                        {
                            let _ = cb.set_text(hint.clone());
                        }
                    });
                });
            ui.add_space(10.0);
        }

        // ---- 识别结果编辑区（单层边框卡片 + 无内框 TextEdit，告别嵌套双框）----
        let editor_h = (ui.available_height() - 48.0).max(140.0);
        let hint = match self.ctrl.hotkey_text.lock_or_recover().as_deref() {
            Some(k) if !k.is_empty() => {
                format!(
                    "按 {} 截图取字；识别结果会显示在这里，支持直接编辑与选中复制",
                    crate::hotkey::pretty(k)
                )
            }
            _ => "识别结果会显示在这里，支持直接编辑与选中复制".to_owned(),
        };
        let mut text = self.ctrl.result.lock_or_recover().clone();
        let has_text = !text.is_empty();
        let char_count = text.chars().count();
        let editor_id = ui.make_persistent_id("result_text_edit");
        let focused = ui.ctx().memory(|m| m.has_focus(editor_id));
        let border = if focused {
            egui::Stroke::new(1.5, ACCENT)
        } else {
            egui::Stroke::new(
                1.0,
                themed(
                    ui,
                    egui::Color32::from_rgb(220, 225, 233),
                    egui::Color32::from_rgb(48, 53, 64),
                ),
            )
        };

        let mut text_changed = false;
        egui::Frame::default()
            .fill(ui.style().visuals.extreme_bg_color)
            .stroke(border)
            .corner_radius(egui::CornerRadius::same(12))
            .inner_margin(egui::Margin::symmetric(14, 12))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.set_min_height((editor_h - 24.0).max(110.0));
                egui::ScrollArea::vertical().max_height((editor_h - 24.0).max(110.0)).show(
                    ui,
                    |ui| {
                        let rows = ((editor_h - 32.0) / 20.0).clamp(5.0, 60.0) as usize;
                        let resp = ui.add(
                            egui::TextEdit::multiline(&mut text)
                                .id(editor_id)
                                .frame(egui::Frame::NONE)
                                .desired_rows(rows)
                                .desired_width(f32::INFINITY)
                                .font(egui::FontId::new(15.0, egui::FontFamily::Proportional))
                                .hint_text(hint.as_str()),
                        );
                        text_changed = resp.changed();
                    },
                );
            });
        if text_changed {
            *self.ctrl.result.lock_or_recover() = text;
        }

        ui.add_space(10.0);

        // ---- 底部操作条：主 CTA + 次要操作 + 字数/耗时 ----
        ui.horizontal(|ui| {
            if accent_button(ui, "重新截图", egui::vec2(96.0, 32.0), 14.0) {
                *self.ctrl.view.lock_or_recover() = View::Result;
                self.ctrl.start_selection(Trigger::ResultWindow);
            }
            if ui
                .add_enabled(
                    has_text,
                    egui::Button::new("复制全部").min_size(egui::vec2(76.0, 32.0)),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
            {
                let copy_text = self.ctrl.result.lock_or_recover().clone();
                if !copy_text.is_empty() {
                    match arboard::Clipboard::new().and_then(|mut c| c.set_text(copy_text)) {
                        Ok(()) => *self.ctrl.status.lock_or_recover() = "已复制".into(),
                        Err(err) => {
                            *self.ctrl.status.lock_or_recover() = format!("复制失败：{err}")
                        }
                    }
                }
            }
            if has_text
                && ui
                    .add(egui::Button::new("清空").min_size(egui::vec2(56.0, 32.0)))
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
            {
                self.ctrl.result.lock_or_recover().clear();
            }
            if has_text {
                // 按原行 / 合并段落：只重跑排版，不重跑模型。
                let merged = self.ctrl.merged_view();
                let label = if merged { "合并段落" } else { "按原行" };
                if ui
                    .add(egui::Button::new(label).min_size(egui::vec2(76.0, 32.0)))
                    .on_hover_text(
                        "切换排版：按原行 / 合并段落（软换行接成一行）。会覆盖结果框里的手动编辑",
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    self.ctrl.set_merged_view(!merged);
                }
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let timing = self.ctrl.timing_text.lock_or_recover().clone();
                let show_timing = self.ctrl.config.lock_or_recover().show_timing;
                if !timing.is_empty() {
                    let lbl = if show_timing {
                        egui::RichText::new(&timing).size(12.0).color(text_secondary(ui))
                    } else {
                        egui::RichText::new(&timing).small().color(text_secondary(ui))
                    };
                    ui.add(egui::Label::new(lbl).truncate()).on_hover_text(&timing);
                }
                ui.label(
                    egui::RichText::new(format!("{char_count} 字"))
                        .size(12.0)
                        .color(text_secondary(ui)),
                );
            });
        });
    }

    /// 首次使用引导：三步（欢迎 → 快捷键 → 试截图），直接绘于主面板内。
    fn ui_onboarding(&mut self, ui: &mut egui::Ui) {
        let hotkey = self.ctrl.hotkey_text.lock_or_recover().clone();
        let step = self.onboard_step;

        ui.add_space(12.0);
        ui.vertical_centered(|ui| {
            ui.label(egui::RichText::new("FeatherOCR").font(bold(28.0)).color(text_primary(ui)));
            ui.add_space(2.0);
            ui.label(
                egui::RichText::new("轻量本地截图取字 · 框选即复制")
                    .size(14.0)
                    .color(text_secondary(ui)),
            );
            ui.add_space(20.0);

            // 矢量步骤指示条（替代字形圆点）
            let total_w = 24.0 + 8.0 * 2.0 + 8.0 * 2.0;
            let (dots_rect, _) =
                ui.allocate_exact_size(egui::vec2(total_w, 8.0), egui::Sense::hover());
            let mut x = dots_rect.left();
            let cy = dots_rect.center().y;
            for i in 0..3 {
                let on = i == step;
                let w = if on { 24.0 } else { 8.0 };
                let r = egui::Rect::from_min_size(egui::pos2(x, cy - 3.0), egui::vec2(w, 6.0));
                let c = if on {
                    ACCENT
                } else {
                    themed(
                        ui,
                        egui::Color32::from_rgb(206, 212, 224),
                        egui::Color32::from_rgb(66, 72, 86),
                    )
                };
                ui.painter().rect_filled(r, egui::CornerRadius::same(3), c);
                x += w + 8.0;
            }
        });
        ui.add_space(20.0);

        card_frame(ui).inner_margin(egui::Margin::same(20)).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            match step {
                0 => {
                    ui.label(egui::RichText::new("欢迎使用").font(bold(17.0)).color(text_primary(ui)));
                    ui.add_space(8.0);
                    ui.label(
                        "FeatherOCR 是一款轻量截图取字工具：框选屏幕上任意文字区域，\
                         本地推理识别并自动复制到剪贴板，全程不联网、空闲自动释放内存。",
                    );
                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new("下一步：确认全局快捷键。")
                            .size(13.0)
                            .color(text_secondary(ui)),
                    );
                }
                1 => {
                    ui.label(egui::RichText::new("快捷键").font(bold(17.0)).color(text_primary(ui)));
                    ui.add_space(8.0);
                    match &hotkey {
                        Some(k) => {
                            ui.label(format!("当前生效的全局快捷键：{}", crate::hotkey::pretty(k)));
                            ui.add_space(6.0);
                            ui.label(
                                egui::RichText::new(
                                    "被占用时会自动回退到 Ctrl+Alt+F9 / F9，稍后可在设置页修改。",
                                )
                                .size(13.0)
                                .color(text_secondary(ui)),
                            );
                        }
                        None => {
                            ui.label("没有可用的全局快捷键（候选组合均被占用）。");
                            ui.add_space(6.0);
                            ui.label(
                                egui::RichText::new(
                                    "可通过右键托盘菜单或双击托盘图标截图，并在设置页重新配置快捷键。",
                                )
                                .size(13.0)
                                .color(text_secondary(ui)),
                            );
                        }
                    }
                }
                _ => {
                    ui.label(egui::RichText::new("试试看").font(bold(17.0)).color(text_primary(ui)));
                    ui.add_space(8.0);
                    ui.label("按下快捷键（或双击托盘图标）框选屏幕文字，识别完成后会自动复制。");
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add(egui::Button::new("现在截图试试").min_size(egui::vec2(108.0, 32.0)))
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            self.ctrl.start_selection(Trigger::Onboarding);
                        }
                        ui.label(
                            egui::RichText::new("识别结果会展示在结果页")
                                .size(12.5)
                                .color(text_secondary(ui)),
                        );
                    });
                }
            }
        });

        ui.add_space(18.0);
        ui.horizontal(|ui| {
            if step > 0
                && ui
                    .add(egui::Button::new("上一步").min_size(egui::vec2(76.0, 32.0)))
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
            {
                self.onboard_step -= 1;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if step < 2 {
                    if accent_button(ui, "下一步", egui::vec2(84.0, 32.0), 14.0) {
                        self.onboard_step += 1;
                    }
                } else if accent_button(ui, "开始使用", egui::vec2(96.0, 32.0), 14.0) {
                    self.ctrl.finish_onboarding();
                }
            });
        });
    }

    fn ui_settings(&mut self, ui: &mut egui::Ui) {
        let default_hotkey = "Ctrl+Alt+S";

        // 仅在开头短锁读取界面展示所需的字段，不拷贝路径缓存，不长时间持锁
        let (
            mut hotkey,
            mut auto_copy,
            mut silent_small,
            mut warmup,
            mut show_timing,
            mut insert_cjk_spaces,
            mut capture_layered,
            mut usage_log,
            mut theme,
            mut clipboard_ocr,
            mut clipboard_auto_copy,
            mut provider,
            mut idle_unload_secs,
            mut update_url,
            mut auto_check_update,
        ) = {
            let c = self.ctrl.config.lock_or_recover();
            (
                c.hotkey.clone(),
                c.auto_copy,
                c.silent_small,
                c.warmup,
                c.show_timing,
                c.insert_cjk_spaces,
                c.capture_layered,
                c.usage_log,
                c.theme.clone(),
                c.clipboard_ocr,
                c.clipboard_auto_copy,
                c.provider.clone(),
                c.idle_unload_secs,
                c.update_url.clone(),
                c.auto_check_update,
            )
        };

        let prev_hotkey = hotkey.clone();
        let prev_auto_copy = auto_copy;
        let prev_silent_small = silent_small;
        let prev_warmup = warmup;
        let prev_show_timing = show_timing;
        let prev_cjk = insert_cjk_spaces;
        let prev_layered = capture_layered;
        let prev_usage_log = usage_log;
        let prev_theme = theme.clone();
        let prev_clip = clipboard_ocr;
        let prev_clip_copy = clipboard_auto_copy;
        let prev_provider = provider.clone();
        let prev_idle = idle_unload_secs;
        let prev_update_url = update_url.clone();
        let prev_auto_check = auto_check_update;

        let mut hotkey_commit = false;
        let mut idle_commit = false;
        let mut idle_interacting = false;
        let mut update_url_commit = false;
        let mut autostart_toggle: Option<bool> = None;

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_space(2.0);
                ui.spacing_mut().item_spacing.y = 12.0;

                // ---- 1. 全局快捷键 ----
                let hotkey_invalid = !crate::hotkey::is_valid(&hotkey);
                card_frame(ui).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 8.0;
                    ui.label(
                        egui::RichText::new("全局快捷键").font(bold(14.5)).color(text_primary(ui)),
                    );
                    ui.horizontal(|ui| {
                        ui.allocate_ui_with_layout(
                            egui::vec2((ui.available_width() - 255.0).max(120.0), 0.0),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                ui.label(
                                    egui::RichText::new("截图触发热键")
                                        .size(13.5)
                                        .color(text_primary(ui)),
                                );
                                ui.label(
                                    egui::RichText::new(
                                        "格式如 Ctrl+Alt+A；修改后立即生效，被占用时保留原快捷键",
                                    )
                                    .size(11.8)
                                    .color(text_secondary(ui)),
                                );
                            },
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let is_default = hotkey == default_hotkey;
                            if ui
                                .add_enabled(
                                    !is_default,
                                    egui::Button::new("恢复默认").min_size(egui::vec2(72.0, 28.0)),
                                )
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .clicked()
                            {
                                hotkey = default_hotkey.to_owned();
                                hotkey_commit = true;
                            }
                            let resp = ui.add(
                                egui::TextEdit::singleline(&mut hotkey)
                                    .desired_width(146.0)
                                    .align(egui::Align2::LEFT_CENTER),
                            );
                            if hotkey_invalid {
                                ui.painter().rect_stroke(
                                    resp.rect,
                                    egui::CornerRadius::same(6),
                                    egui::Stroke::new(1.5, egui::Color32::from_rgb(216, 66, 56)),
                                    egui::StrokeKind::Inside,
                                );
                            }
                            if resp.lost_focus() {
                                hotkey_commit = true;
                            }
                        });
                    });
                    if hotkey_invalid {
                        ui.label(
                            egui::RichText::new(
                                "快捷键格式无效，离开输入框时将还原为上次有效值（示例：Ctrl+Alt+S、F9）",
                            )
                            .size(11.8)
                            .color(egui::Color32::from_rgb(216, 66, 56)),
                        );
                    }
                });

                // ---- 2. 行为与识别 ----
                card_frame(ui).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 9.0;
                    ui.label(
                        egui::RichText::new("识别与行为").font(bold(14.5)).color(text_primary(ui)),
                    );

                    setting_toggle_row(
                        ui,
                        &mut auto_copy,
                        "识别完成后自动复制到剪贴板",
                        "框选识别出字后自动写入系统剪贴板",
                    );
                    hairline(ui);
                    setting_toggle_row(
                        ui,
                        &mut silent_small,
                        "小选区静默复制",
                        "选区 ≤20 万像素或 ≤40 字时不弹窗，直接复制并给托盘提示（需开启自动复制）",
                    );
                    hairline(ui);
                    setting_toggle_row(
                        ui,
                        &mut insert_cjk_spaces,
                        "中西文边界补空格（推荐）",
                        "在中英文与数字混排边界自动插入空格，改善阅读排版",
                    );
                    hairline(ui);
                    setting_toggle_row(
                        ui,
                        &mut show_timing,
                        "结果页显示各阶段耗时",
                        "在结果页底栏展示加载、检测、识别等各阶段详细耗时",
                    );
                    hairline(ui);
                    setting_toggle_row(
                        ui,
                        &mut warmup,
                        "启动时后台预热模型",
                        "程序启动时预加载一次模型文件页，缩短首次截图的识别等待（重启生效）",
                    );
                    hairline(ui);
                    setting_toggle_row(
                        ui,
                        &mut capture_layered,
                        "截取分层窗口（悬浮 UI / 下拉菜单）",
                        "默认关闭；开启后可捕获悬浮窗，但可能拍入鼠标光标或引起个别显卡闪屏",
                    );
                    hairline(ui);
                    setting_toggle_row(
                        ui,
                        &mut usage_log,
                        "本地使用统计（用于性能优化）",
                        "仅记录耗时、截图尺寸与字数，写入 %APPDATA%\\FeatherOCR\\usage.jsonl（分析：tools/usage-report.ps1）",
                    );
                });

                // ---- 3. 外观与系统 ----
                card_frame(ui).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 9.0;
                    ui.label(
                        egui::RichText::new("外观与系统").font(bold(14.5)).color(text_primary(ui)),
                    );

                    ui.horizontal(|ui| {
                        ui.allocate_ui_with_layout(
                            egui::vec2((ui.available_width() - 250.0).max(120.0), 0.0),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                ui.label(
                                    egui::RichText::new("界面主题")
                                        .size(13.5)
                                        .color(text_primary(ui)),
                                );
                                ui.label(
                                    egui::RichText::new("切换浅色、深色或跟随系统")
                                        .size(11.8)
                                        .color(text_secondary(ui)),
                                );
                            },
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if segmented_pills(
                                ui,
                                &mut theme,
                                &[("auto", "跟随系统"), ("light", "浅色"), ("dark", "深色")],
                            ) {
                                ui.ctx().set_theme(theme_pref(&theme));
                            }
                        });
                    });

                    hairline(ui);
                    let mut autostart_val = self.autostart;
                    if setting_toggle_row(
                        ui,
                        &mut autostart_val,
                        "开机自启动（登录后常驻托盘）",
                        "写入当前用户启动项，不需要管理员权限",
                    ) {
                        autostart_toggle = Some(autostart_val);
                    }

                    hairline(ui);
                    setting_toggle_row(
                        ui,
                        &mut clipboard_ocr,
                        "自动识别剪贴板图片",
                        "检测到其他应用复制图片后自动识字（约每 0.8 秒检查一次，默认关闭）",
                    );

                    hairline(ui);
                    setting_toggle_row(
                        ui,
                        &mut clipboard_auto_copy,
                        "剪贴板图片识别后把文字写回剪贴板",
                        "默认关闭：避免覆盖你刚复制、准备发给别人的图片；结果可在窗口里手动复制",
                    );
                });

                // ---- 4. 推理设备 ----
                card_frame(ui).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 8.0;
                    ui.label(
                        egui::RichText::new("推理设备").font(bold(14.5)).color(text_primary(ui)),
                    );
                    ui.horizontal(|ui| {
                        ui.allocate_ui_with_layout(
                            egui::vec2((ui.available_width() - 260.0).max(120.0), 0.0),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                ui.label(
                                    egui::RichText::new("推理加速引擎")
                                        .size(13.5)
                                        .color(text_primary(ui)),
                                );
                                ui.label(
                                    egui::RichText::new(
                                        "DirectML 需额外放置 dll，内存约 2–4 倍（详见 docs/benchmark.md）；切换后立即生效，下次识别用新设备重建引擎进程",
                                    )
                                    .size(11.8)
                                    .color(text_secondary(ui)),
                                );
                            },
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            segmented_pills(
                                ui,
                                &mut provider,
                                &[("cpu", "CPU（默认）"), ("directml", "DirectML（高速）")],
                            );
                        });
                    });
                });

                // ---- 5. 空闲卸载模型（丝滑矢量滑块 + 快捷档位 + 延迟落盘）----
                card_frame(ui).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 8.0;
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("空闲卸载模型")
                                .font(bold(14.5))
                                .color(text_primary(ui)),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let dv = ui.add(
                                egui::DragValue::new(&mut idle_unload_secs)
                                    .range(0..=3600)
                                    .speed(1)
                                    .suffix(" 秒")
                                    .update_while_editing(false),
                            );
                            if dv.is_pointer_button_down_on() || dv.has_focus() {
                                idle_interacting = true;
                            }
                            if dv.lost_focus() {
                                idle_commit = true;
                            }
                            if idle_unload_secs == 0 {
                                ui.label(
                                    egui::RichText::new("从不卸载")
                                        .size(12.0)
                                        .color(ACCENT),
                                );
                            }
                        });
                    });

                    if modern_slider(ui, &mut idle_unload_secs, 0, 600) {
                        idle_interacting = true;
                    }

                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                        for (secs, label) in [
                            (0u64, "从不"),
                            (15, "15 秒"),
                            (30, "30 秒"),
                            (60, "1 分钟"),
                            (180, "3 分钟"),
                            (600, "10 分钟"),
                        ] {
                            if preset_chip(ui, label, idle_unload_secs == secs) {
                                idle_unload_secs = secs;
                                idle_commit = true;
                            }
                        }
                    });

                    ui.label(
                        egui::RichText::new(
                            "空闲超时后识别引擎进程整体退出，内存全部归还；按下快捷键时会提前重新启动，重载时间与拖选区重叠（0 = 从不退出；修改后立即生效）。",
                        )
                        .size(11.8)
                        .color(text_secondary(ui)),
                    );
                });

                // ---- 6. 软件更新 ----
                let update_state = self.ctrl.update_state();
                card_frame(ui).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 8.0;
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("软件更新").font(bold(14.5)).color(text_primary(ui)),
                        );
                        egui::Frame::default()
                            .fill(ui.style().visuals.faint_bg_color)
                            .corner_radius(egui::CornerRadius::same(6))
                            .inner_margin(egui::Margin::symmetric(7, 2))
                            .show(ui, |ui| {
                                ui.label(
                                    egui::RichText::new(&self.version_label)
                                        .size(11.5)
                                        .color(text_secondary(ui)),
                                );
                            });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let busy = matches!(
                                update_state,
                                UpdateState::Checking | UpdateState::Downloading
                            );
                            let can_check = !busy && !update_url.trim().is_empty();
                            if ui
                                .add_enabled(
                                    can_check,
                                    egui::Button::new("检查更新").min_size(egui::vec2(76.0, 28.0)),
                                )
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .clicked()
                            {
                                self.ctrl.check_update();
                            }
                        });
                    });

                    match &update_state {
                        UpdateState::Idle => {
                            ui.label(
                                egui::RichText::new("配置更新源后可手动检查，或开启启动时自动检查。")
                                    .size(12.0)
                                    .color(text_secondary(ui)),
                            );
                        }
                        UpdateState::Checking => {
                            ui.label(
                                egui::RichText::new("正在检查更新…")
                                    .size(12.5)
                                    .color(text_primary(ui)),
                            );
                        }
                        UpdateState::UpToDate => {
                            ui.label(
                                egui::RichText::new("已是最新版本。")
                                    .size(12.5)
                                    .color(egui::Color32::from_rgb(38, 162, 74)),
                            );
                        }
                        UpdateState::Available(info) => {
                            ui.label(
                                egui::RichText::new(format!("发现新版本 v{}", info.version))
                                    .font(bold(13.5))
                                    .color(egui::Color32::from_rgb(38, 162, 74)),
                            );
                            if !info.notes.trim().is_empty() {
                                ui.label(
                                    egui::RichText::new(&info.notes)
                                        .size(12.0)
                                        .color(text_secondary(ui)),
                                );
                            }
                            if accent_button(ui, "下载并更新（将自动重启）", egui::vec2(160.0, 30.0), 13.0)
                            {
                                self.ctrl.apply_update();
                            }
                        }
                        UpdateState::Downloading => {
                            ui.label("正在下载并校验更新包…");
                        }
                        UpdateState::ReadyToRestart { version } => {
                            ui.label(format!("更新 v{version} 已就绪，正在重启应用…"));
                        }
                        UpdateState::Error(e) => {
                            ui.label(
                                egui::RichText::new(format!("更新失败：{e}"))
                                    .size(12.5)
                                    .color(egui::Color32::from_rgb(216, 66, 56)),
                            );
                        }
                    }

                    hairline(ui);
                    ui.label(
                        egui::RichText::new("更新源（HTTP(S) 或本地路径）")
                            .size(13.0)
                            .color(text_primary(ui)),
                    );
                    let url_resp = ui.add(
                        egui::TextEdit::singleline(&mut update_url)
                            .desired_width(f32::INFINITY)
                            .hint_text("例如 http://内网服务器/featherocr 或 D:\\updates\\featherocr"),
                    );
                    if !url_resp.has_focus() && (self.update_url_dirty || update_url != prev_update_url) {
                        update_url_commit = true;
                    }

                    hairline(ui);
                    setting_toggle_row(
                        ui,
                        &mut auto_check_update,
                        "启动时自动检查更新",
                        "仅当更新源已填写时生效；检查失败静默写入日志，不打扰使用",
                    );
                });

                ui.add_space(6.0);
            });

        // ---- 状态回写与延迟落盘（拖动/输入期间绝不阻塞写盘） ----
        if hotkey != prev_hotkey {
            self.hotkey_dirty = true;
        }
        if idle_unload_secs != prev_idle {
            self.idle_dirty = true;
        }
        if update_url != prev_update_url {
            self.update_url_dirty = true;
        }

        let immediate_changed = auto_copy != prev_auto_copy
            || silent_small != prev_silent_small
            || warmup != prev_warmup
            || show_timing != prev_show_timing
            || insert_cjk_spaces != prev_cjk
            || capture_layered != prev_layered
            || usage_log != prev_usage_log
            || theme != prev_theme
            || clipboard_ocr != prev_clip
            || clipboard_auto_copy != prev_clip_copy
            || provider != prev_provider
            || auto_check_update != prev_auto_check;

        let mut commit_hotkey = hotkey_commit && (self.hotkey_dirty || hotkey != prev_hotkey);
        if commit_hotkey {
            if crate::hotkey::is_valid(&hotkey) {
                self.hotkey_saved = hotkey.clone();
            } else {
                hotkey = self.hotkey_saved.clone();
                self.hotkey_dirty = false;
                commit_hotkey = false;
                *self.ctrl.status.lock_or_recover() = "快捷键格式无效，已还原".into();
            }
        }
        let commit_idle =
            (idle_commit || (!idle_interacting && self.idle_dirty)) && !idle_interacting;
        let commit_url =
            update_url_commit && (self.update_url_dirty || update_url != prev_update_url);

        if commit_hotkey {
            self.hotkey_dirty = false;
        }
        if commit_idle {
            self.idle_dirty = false;
        }
        if commit_url {
            self.update_url_dirty = false;
        }

        let any_memory_update = immediate_changed
            || hotkey != prev_hotkey
            || idle_unload_secs != prev_idle
            || update_url != prev_update_url;

        if any_memory_update {
            let mut c = self.ctrl.config.lock_or_recover();
            c.hotkey = hotkey.clone();
            c.auto_copy = auto_copy;
            c.silent_small = silent_small;
            c.warmup = warmup;
            c.show_timing = show_timing;
            c.insert_cjk_spaces = insert_cjk_spaces;
            c.capture_layered = capture_layered;
            c.usage_log = usage_log;
            c.theme = theme;
            c.clipboard_ocr = clipboard_ocr;
            c.clipboard_auto_copy = clipboard_auto_copy;
            c.provider = provider.clone();
            c.idle_unload_secs = idle_unload_secs;
            c.update_url = update_url;
            c.auto_check_update = auto_check_update;
        }

        let should_save = immediate_changed || commit_hotkey || commit_idle || commit_url;
        if should_save {
            // 只有「启动时预热」仍是启动期读取的设置；其余都已热生效。
            let needs_restart = warmup != prev_warmup;
            if let Err(err) = self.ctrl.save_config() {
                *self.ctrl.status.lock_or_recover() = format!("保存配置失败：{err}");
            } else if needs_restart {
                *self.ctrl.status.lock_or_recover() = "已保存（预热设置重启后生效）".into();
            } else {
                *self.ctrl.status.lock_or_recover() = "已保存".into();
            }
        }

        // 识别相关设置热生效：空闲退出秒数、中西文补空格、推理设备（引擎在子进程里，无需重启）。
        if commit_idle || insert_cjk_spaces != prev_cjk || provider != prev_provider {
            self.ctrl.apply_worker_settings();
        }
        // 全局快捷键：注销旧键、注册新键；结果写进状态栏（放在“已保存”之后以免被覆盖）。
        if commit_hotkey {
            self.ctrl.apply_hotkey(&hotkey);
        }
        if clipboard_ocr != prev_clip {
            clipboard_watch::sync(&self.ctrl);
        }
        if let Some(on) = autostart_toggle {
            match autostart::set_enabled(on) {
                Ok(()) => self.autostart = on,
                Err(err) => {
                    *self.ctrl.status.lock_or_recover() = format!("设置开机自启失败：{err:#}");
                }
            }
        }
    }
}

impl eframe::App for FeatherApp {
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        crate::frame_stats::record(frame.info().cpu_usage);
        self.ctrl.drain_hotkey();
        self.ctrl.drain_worker();
        self.ctrl.drain_ctrl();
        self.ctrl.poll_menus();
        if self.ctrl.take_window_request() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        if self.ctrl.take_quit() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if let Some(at) = self.auto_close_at
            && Instant::now() >= at
        {
            self.auto_close_at = None;
            eprintln!("FEATHEROCR_BENCH 自动关闭结果窗口");
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        // Esc 关闭窗口回到托盘：仅在没有输入控件获得焦点、且不在首次引导时生效
        // （文本框里按 Esc 只是让它失焦，第二次 Esc 才关窗）。
        if ctx.input(|i| i.key_pressed(egui::Key::Escape))
            && ctx.memory(|m| m.focused().is_none())
            && *self.ctrl.view.lock_or_recover() != View::Onboarding
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        // 快捷键 / 选区 / 识别结果 / 更新状态由 tray_loop::wake() 主动 request_repaint，不再定时轮询。
        // 托盘菜单与托盘双击事件由 tray-icon 的 channel 送达、没有唤醒回调，只能保留低频兜底
        // （原 250 ms → 500 ms）；调试自检的自动关窗需要精确到点唤醒。
        const TRAY_EVENT_POLL: Duration = Duration::from_millis(500);
        let mut next = TRAY_EVENT_POLL;
        if let Some(at) = self.auto_close_at {
            next = next.min(at.saturating_duration_since(Instant::now()));
        }
        ctx.request_repaint_after(next);
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        crate::wheel::hook(ctx, raw_input);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let t0 = crate::frame_stats::enabled().then(Instant::now);
        self.ui_body(ui);
        if let Some(t0) = t0 {
            crate::frame_stats::record_ui(t0.elapsed());
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.flush_pending_saves();
        let _ = self.ctrl.save_config();
    }
}

impl FeatherApp {
    fn ui_body(&mut self, ui: &mut egui::Ui) {
        let panel =
            egui::Frame::central_panel(ui.style()).inner_margin(egui::Margin::symmetric(18, 14));
        egui::CentralPanel::default().frame(panel).show(ui, |ui| {
            let view = *self.ctrl.view.lock_or_recover();
            if view == View::Onboarding {
                self.ui_onboarding(ui);
                return;
            }

            // ---- 标题行：应用名 + 版本胶囊 | 隐藏到托盘 ----
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("FeatherOCR").font(bold(20.0)).color(text_primary(ui)),
                );
                egui::Frame::default()
                    .fill(ui.style().visuals.faint_bg_color)
                    .corner_radius(egui::CornerRadius::same(6))
                    .inner_margin(egui::Margin::symmetric(7, 2))
                    .show(ui, |ui| {
                        ui.label(
                            egui::RichText::new(&self.version_label)
                                .size(11.5)
                                .color(text_secondary(ui)),
                        );
                    });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if tray_hide_button(ui) {
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                });
            });
            ui.add_space(10.0);

            // ---- 导航条：分段页签 | 状态胶囊 ----
            ui.horizontal(|ui| {
                if let Some(next_view) = segmented_tabs(ui, view)
                    && next_view != view
                {
                    self.flush_pending_saves();
                    *self.ctrl.view.lock_or_recover() = next_view;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let status = self.ctrl.status.lock_or_recover().clone();
                    status_pill(ui, &status);
                });
            });
            ui.add_space(10.0);
            hairline(ui);
            ui.add_space(8.0);

            let current_view = *self.ctrl.view.lock_or_recover();
            match current_view {
                View::Onboarding => self.ui_onboarding(ui),
                View::Result => self.ui_result(ui),
                View::Settings => self.ui_settings(ui),
            }
        });
    }
}
