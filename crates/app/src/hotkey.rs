//! 全局快捷键线程。
//!
//! `global-hotkey` 在 Windows 上会创建一个隐藏窗口并用 `RegisterHotKey` 注册，
//! WM_HOTKEY 只投递给创建它的线程。因此必须在**同一线程**创建 manager、
//! 注册快捷键并跑消息循环，否则永远收不到按键事件。
//!
//! 消息循环用阻塞的 `GetMessageW`：没有按键时线程完全休眠，零唤醒。

#![allow(unsafe_code)]

use std::sync::mpsc::{Sender, channel};
use std::thread;
use std::time::Duration;

use anyhow::Result;
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MSG, PostThreadMessageW, TranslateMessage, WM_APP,
};

/// 快捷键文本能否被解析（空串视为无效）。设置页用它在输入时即时校验。
pub fn is_valid(text: &str) -> bool {
    !text.trim().is_empty() && text.parse::<HotKey>().is_ok()
}

/// 把 global-hotkey 的内部写法（`control+alt+KeyS`）转成用户习惯的显示形式（`Ctrl+Alt+S`）。
pub fn pretty(text: &str) -> String {
    text.split('+')
        .map(|part| {
            let p = part.trim();
            match p.to_ascii_lowercase().as_str() {
                "control" | "ctrl" => "Ctrl".to_owned(),
                "alt" | "option" => "Alt".to_owned(),
                "shift" => "Shift".to_owned(),
                "super" | "meta" | "win" => "Win".to_owned(),
                _ => {
                    if let Some(k) = p.strip_prefix("Key").filter(|k| k.len() == 1) {
                        k.to_ascii_uppercase()
                    } else if let Some(d) = p.strip_prefix("Digit").filter(|d| d.len() == 1) {
                        d.to_owned()
                    } else {
                        p.to_owned()
                    }
                }
            }
        })
        .collect::<Vec<_>>()
        .join("+")
}

/// 自定义线程消息：请求快捷键线程重新绑定（`WM_APP + 1`，只由本模块投递给本线程）。
const WM_REBIND: u32 = WM_APP + 1;

/// 候选快捷键：用户配置优先，被占用时依次回退到 Ctrl+Alt+F9 / F9。
fn candidates(configured: &str) -> Vec<String> {
    let mut v = vec![configured.to_string()];
    v.extend(["Ctrl+Alt+F9", "F9"].iter().map(|s| s.to_string()));
    v
}

/// 重新绑定请求：新的快捷键文本 + 应答通道（`Some(实际生效文本)` / `None` = 无法注册）。
struct RebindReq {
    text: String,
    reply: Sender<Option<String>>,
}

/// 快捷键线程的控制柄：改设置后无需重启即可换键。
pub struct HotkeyHandle {
    thread_id: u32,
    req_tx: Sender<RebindReq>,
}

impl HotkeyHandle {
    /// 把全局快捷键换成 `text`。返回实际生效的快捷键文本；
    /// `None` = `text` 无效或被别的程序占用（此时旧快捷键保持不变），或快捷键线程已不可用。
    pub fn rebind(&self, text: &str) -> Option<String> {
        if !is_valid(text) {
            return None;
        }
        let (reply, reply_rx) = channel();
        self.req_tx.send(RebindReq { text: text.to_string(), reply }).ok()?;
        // SAFETY: 只向快捷键线程的消息队列投递一条不带参数的自定义线程消息；
        // 线程 ID 由该线程自己上报（GetCurrentThreadId），其消息队列在创建隐藏窗口时已建立。
        unsafe { PostThreadMessageW(self.thread_id, WM_REBIND, WPARAM(0), LPARAM(0)) }.ok()?;
        reply_rx.recv_timeout(Duration::from_secs(2)).ok().flatten()
    }
}

/// 在快捷键线程内换键：先注销旧键再注册新键；新键注册失败则把旧键还原。
fn bind(manager: &GlobalHotKeyManager, current: &mut Option<HotKey>, text: &str) -> Option<String> {
    let new = text.parse::<HotKey>().ok()?;
    if let Some(cur) = *current
        && cur.id() == new.id()
    {
        return Some(cur.to_string());
    }
    let old = current.take();
    if let Some(old) = old {
        let _ = manager.unregister(old);
    }
    if manager.register(new).is_ok() {
        *current = Some(new);
        return Some(new.to_string());
    }
    if let Some(old) = old
        && manager.register(old).is_ok()
    {
        *current = Some(old);
    }
    None
}

/// 启动快捷键线程。返回 `(实际注册成功的快捷键字符串, 控制柄)`：
/// 全部候选都被占用时快捷键为 `None`（只能用托盘菜单截图），但线程仍保持运行，之后可经控制柄重新绑定；
/// 初始化失败时两者都是 `None`。
/// 事件发出后调 `tray_loop::wake()` 唤醒托盘消息泵；GUI 阶段由 250ms Tick 排空。
pub fn spawn(configured: &str, tx: Sender<()>) -> Result<(Option<String>, Option<HotkeyHandle>)> {
    let (init_tx, init_rx) = channel::<Option<(Option<String>, u32)>>();
    let (req_tx, req_rx) = channel::<RebindReq>();
    let configured = configured.to_string();
    thread::Builder::new().name("featherocr-hotkey".into()).spawn(move || {
        let Ok(manager) = GlobalHotKeyManager::new() else {
            tracing::warn!("初始化全局快捷键失败");
            let _ = init_tx.send(None);
            return;
        };
        let mut current: Option<HotKey> = None;
        for candidate in candidates(&configured) {
            if let Ok(hotkey) = candidate.parse::<HotKey>()
                && manager.register(hotkey).is_ok()
            {
                current = Some(hotkey);
                break;
            }
        }
        match current {
            Some(h) => tracing::info!("全局快捷键：{h}"),
            None => tracing::warn!("所有候选全局快捷键都被占用，用托盘菜单触发截图"),
        }
        // SAFETY: 无参数的只读查询。
        let thread_id = unsafe { GetCurrentThreadId() };
        let _ = init_tx.send(Some((current.map(|h| h.to_string()), thread_id)));

        let mut msg = MSG::default();
        loop {
            // SAFETY: msg 在本线程栈上；GetMessageW 只取本线程队列（hwnd=None）的消息，
            // 队列为空时阻塞到有消息为止；返回 0 是 WM_QUIT，-1 是错误，都应退出循环。
            let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
            if ret.0 <= 0 {
                return;
            }
            if msg.message == WM_REBIND {
                // 线程消息（hwnd 为空）不需要派发；把积压的换键请求按顺序处理完。
                while let Ok(req) = req_rx.try_recv() {
                    let applied = bind(&manager, &mut current, &req.text);
                    if let Some(text) = &applied {
                        tracing::info!("全局快捷键已切换：{text}");
                    }
                    let _ = req.reply.send(applied);
                }
                continue;
            }
            // SAFETY: msg 是刚从本线程队列取出的有效消息；Translate/Dispatch
            // 是标准消息泵用法，DispatchMessageW 只在本线程内派发。
            // WM_HOTKEY 由 global-hotkey 的隐藏窗口过程处理，并写入其事件 channel。
            unsafe {
                let _ = TranslateMessage(&msg);
                let _ = DispatchMessageW(&msg);
            }
            while let Ok(event) = GlobalHotKeyEvent::receiver().try_recv() {
                if current.is_some_and(|h| h.id() == event.id) {
                    let _ = tx.send(());
                    crate::tray_loop::wake();
                }
            }
        }
        // manager 随线程退出而销毁；不需要显式 drop。
    })?;

    Ok(match init_rx.recv_timeout(Duration::from_secs(3)) {
        Ok(Some((text, thread_id))) => (text, Some(HotkeyHandle { thread_id, req_tx })),
        _ => (None, None),
    })
}

#[cfg(test)]
mod pretty_tests {
    use super::{candidates, is_valid, pretty};

    #[test]
    fn pretty_converts_internal_names() {
        assert_eq!(pretty("control+alt+KeyS"), "Ctrl+Alt+S");
        assert_eq!(pretty("shift+super+Digit1"), "Shift+Win+1");
    }

    #[test]
    fn candidates_user_choice_first_then_fallbacks() {
        assert_eq!(candidates("Ctrl+Alt+A"), ["Ctrl+Alt+A", "Ctrl+Alt+F9", "F9"]);
    }

    #[test]
    fn pretty_keeps_already_friendly_and_function_keys() {
        assert_eq!(pretty("Ctrl+Alt+F9"), "Ctrl+Alt+F9");
        assert_eq!(pretty("F9"), "F9");
        assert_eq!(pretty(""), "");
    }

    #[test]
    fn is_valid_accepts_good_and_rejects_bad() {
        assert!(is_valid("Ctrl+Alt+S"));
        assert!(is_valid("F9"));
        assert!(!is_valid(""));
        assert!(!is_valid("   "));
        assert!(!is_valid("Ctrl+Alt"));
        assert!(!is_valid("Ctrl+Alt+NoSuchKey"));
    }
}
