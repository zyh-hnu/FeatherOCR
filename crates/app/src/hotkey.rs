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
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MSG, TranslateMessage,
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

/// 启动快捷键线程。返回 `Some(实际注册成功的快捷键字符串)`；
/// `None` 表示初始化失败或所有候选快捷键都被占用（此时只能用托盘菜单截图）。
/// 事件发出后调 `tray_loop::wake()` 唤醒托盘消息泵；GUI 阶段由 250ms Tick 排空。
pub fn spawn(configured: &str, tx: Sender<()>) -> Result<Option<String>> {
    let (id_tx, id_rx) = channel::<Option<String>>();
    let configured = configured.to_string();
    thread::Builder::new().name("featherocr-hotkey".into()).spawn(move || {
        let Ok(manager) = GlobalHotKeyManager::new() else {
            tracing::warn!("初始化全局快捷键失败");
            let _ = id_tx.send(None);
            return;
        };
        let mut candidates = vec![configured];
        candidates.extend(["Ctrl+Alt+F9", "F9"].iter().map(|s| s.to_string()));
        let mut registered: Option<HotKey> = None;
        for candidate in candidates {
            if let Ok(hotkey) = candidate.parse::<HotKey>()
                && manager.register(hotkey).is_ok()
            {
                registered = Some(hotkey);
                break;
            }
        }
        let Some(hotkey) = registered else {
            tracing::warn!("所有候选全局快捷键都被占用，用托盘菜单触发截图");
            let _ = id_tx.send(None);
            return;
        };
        let text = hotkey.to_string();
        let id = hotkey.id();
        let _ = id_tx.send(Some(text.clone()));
        tracing::info!("全局快捷键：{text}");

        let mut msg = MSG::default();
        loop {
            // SAFETY: msg 在本线程栈上；GetMessageW 只取本线程队列（hwnd=None）的消息，
            // 队列为空时阻塞到有消息为止；返回 0 是 WM_QUIT，-1 是错误，都应退出循环。
            let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
            if ret.0 <= 0 {
                return;
            }
            // SAFETY: msg 是刚从本线程队列取出的有效消息；Translate/Dispatch
            // 是标准消息泵用法，DispatchMessageW 只在本线程内派发。
            // WM_HOTKEY 由 global-hotkey 的隐藏窗口过程处理，并写入其事件 channel。
            unsafe {
                let _ = TranslateMessage(&msg);
                let _ = DispatchMessageW(&msg);
            }
            while let Ok(event) = GlobalHotKeyEvent::receiver().try_recv() {
                if event.id == id {
                    let _ = tx.send(());
                    crate::tray_loop::wake();
                }
            }
        }
        // manager 随线程退出而销毁；不需要显式 drop。
    })?;

    Ok(id_rx.recv_timeout(Duration::from_secs(3)).unwrap_or(None))
}

#[cfg(test)]
mod pretty_tests {
    use super::{is_valid, pretty};

    #[test]
    fn pretty_converts_internal_names() {
        assert_eq!(pretty("control+alt+KeyS"), "Ctrl+Alt+S");
        assert_eq!(pretty("shift+super+Digit1"), "Shift+Win+1");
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
