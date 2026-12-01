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

/// 启动快捷键线程；返回实际注册成功的快捷键字符串。
pub fn spawn(configured: &str, ctx: egui::Context, tx: Sender<()>) -> Result<String> {
    let fallback = configured.to_string();
    let (id_tx, id_rx) = channel::<String>();
    let configured = configured.to_string();
    thread::Builder::new().name("featherocr-hotkey".into()).spawn(move || {
        let Ok(manager) = GlobalHotKeyManager::new() else {
            eprintln!("初始化全局快捷键失败");
            return;
        };
        let mut candidates = vec![configured];
        candidates.extend(["Ctrl+Shift+F9", "Ctrl+Alt+F9", "F9"].iter().map(|s| s.to_string()));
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
            eprintln!("所有候选全局快捷键都被占用");
            return;
        };
        let text = hotkey.to_string();
        let id = hotkey.id();
        let _ = id_tx.send(text.clone());
        eprintln!("全局快捷键：{text}");

        let mut msg = MSG::default();
        loop {
            while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                if msg.message == WM_QUIT {
                    return;
                }
                if msg.message == 0x0312 {
                    eprintln!("收到 WM_HOTKEY: {}", msg.wParam.0);
                }
                unsafe {
                    let _ = TranslateMessage(&msg);
                    let _ = DispatchMessageW(&msg);
                }
            }
            while let Ok(event) = GlobalHotKeyEvent::receiver().try_recv() {
                if event.id == id {
                    let _ = tx.send(());
                    ctx.request_repaint();
                }
            }
            thread::sleep(Duration::from_millis(10));
        }
        // manager 随线程退出而销毁；不需要显式 drop。
    })?;

    Ok(id_rx.recv_timeout(Duration::from_secs(3)).unwrap_or(fallback))
}
