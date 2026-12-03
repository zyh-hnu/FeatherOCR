//! 全局快捷键线程。
//!
//! `global-hotkey` 在 Windows 上会创建一个隐藏窗口并用 `RegisterHotKey` 注册，
//! WM_HOTKEY 只投递给创建它的线程。因此必须在**同一线程**创建 manager、
//! 注册快捷键并跑消息循环，否则永远收不到按键事件。

#![allow(unsafe_code)]

use std::sync::mpsc::{Sender, channel};
use std::thread;
use std::time::Duration;

use anyhow::Result;
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage, WM_QUIT,
};

/// 启动快捷键线程。返回 `Some(实际注册成功的快捷键字符串)`；
/// `None` 表示初始化失败或所有候选快捷键都被占用（此时只能用托盘菜单截图）。
/// 不需要 egui Context 唤醒：托盘阶段 10ms 轮询、GUI 阶段 250ms Tick 都会排空事件。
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
            // SAFETY: msg 在本线程栈上；只 peek 本线程队列（hwnd=None），取出即处理，
            // 不跨越 await 或线程边界。PeekMessageW 对空队列返回假值，无副作用。
            while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                if msg.message == WM_QUIT {
                    return;
                }
                // SAFETY: msg 是刚从本线程队列取出的有效消息；Translate/Dispatch
                // 是标准消息泵用法，DispatchMessageW 只在本线程内派发。
                unsafe {
                    let _ = TranslateMessage(&msg);
                    let _ = DispatchMessageW(&msg);
                }
            }
            while let Ok(event) = GlobalHotKeyEvent::receiver().try_recv() {
                if event.id == id {
                    let _ = tx.send(());
                }
            }
            thread::sleep(Duration::from_millis(10));
        }
        // manager 随线程退出而销毁；不需要显式 drop。
    })?;

    Ok(id_rx.recv_timeout(Duration::from_secs(3)).unwrap_or(None))
}
