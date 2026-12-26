#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod config;
mod game_mode;
mod monitor;
mod tray;

use std::sync::atomic::AtomicU64;
use std::sync::{mpsc, Arc};

use eframe::egui;
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};

use crate::app::{HotkeyAction, OverlayApp};
use crate::config::{OverlayConfig, MINI_SIZE};

fn main() -> eframe::Result {
    let config = OverlayConfig::load();

    // Keep `_hotkey_manager` alive on the main thread for the entire lifetime of the app
    // so Windows global hotkey registrations stay active while games are focused.
    let hotkey_manager = GlobalHotKeyManager::new();
    let hotkey_lock = HotKey::new(Some(Modifiers::ALT), Code::KeyO);
    let hotkey_mini = HotKey::new(Some(Modifiers::ALT), Code::KeyM);
    let hotkey_game = HotKey::new(Some(Modifiers::ALT), Code::KeyG);
    let hotkey_afk = HotKey::new(Some(Modifiers::ALT), Code::KeyA);
    let lock_id = hotkey_lock.id();
    let mini_id = hotkey_mini.id();
    let game_id = hotkey_game.id();
    let afk_id = hotkey_afk.id();

    let mut hotkey_warnings = Vec::new();
    match &hotkey_manager {
        Ok(manager) => {
            if let Err(err) = manager.register(hotkey_lock) {
                hotkey_warnings.push(format!("Alt+O unavailable ({err})"));
            }
            if let Err(err) = manager.register(hotkey_mini) {
                hotkey_warnings.push(format!("Alt+M unavailable ({err})"));
            }
            if let Err(err) = manager.register(hotkey_game) {
                hotkey_warnings.push(format!("Alt+G unavailable ({err})"));
            }
            if let Err(err) = manager.register(hotkey_afk) {
                hotkey_warnings.push(format!("Alt+A unavailable ({err})"));
            }
        }
        Err(err) => {
            hotkey_warnings.push(format!("Global hotkeys unavailable ({err})"));
        }
    }

    let hotkey_status = if hotkey_warnings.is_empty() {
        None
    } else {
        Some(hotkey_warnings.join(" | "))
    };

    // Start the background hardware monitoring thread (1s normal, 3s Boost, 5s AFK).
    let poll_interval_secs = Arc::new(AtomicU64::new(monitor::MONITOR_POLL_NORMAL_SECS));
    let stats = monitor::spawn_monitor(Arc::clone(&poll_interval_secs));

    // Thread-safe channels carrying hotkey and system-tray actions into the UI thread.
    let (hotkey_tx, hotkey_rx) = mpsc::channel::<HotkeyAction>();
    let (tray_tx, tray_rx) = mpsc::channel::<tray::TrayAction>();

    let initial_size = if config.mini_mode {
        MINI_SIZE
    } else {
        config.full_size
    };

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Game Overlay")
        .with_decorations(false)
        .with_transparent(true)
        .with_always_on_top()
        .with_resizable(true)
        .with_taskbar(false)
        .with_mouse_passthrough(false)
        // Small minimum size ensures Mini Mode can shrink cleanly without OS clamping.
        .with_min_inner_size([220.0, 28.0])
        .with_inner_size(initial_size);

    if let Some(pos) = config.window_pos {
        viewport = viewport.with_position(pos);
    }

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "Game Overlay",
        options,
        Box::new(move |cc| {
            let egui_ctx = cc.egui_ctx.clone();

            // Forward global hotkey presses straight into our channel and wake up the UI immediately,
            // even while the overlay sleeps at 1 Hz in Locked Mode or Mini Mode.
            GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
                if event.state() != HotKeyState::Pressed {
                    return;
                }
                let action = if event.id() == lock_id {
                    Some(HotkeyAction::Lock)
                } else if event.id() == mini_id {
                    Some(HotkeyAction::Mini)
                } else if event.id() == game_id {
                    Some(HotkeyAction::GameMode)
                } else if event.id() == afk_id {
                    Some(HotkeyAction::AfkMode)
                } else {
                    None
                };

                if let Some(action) = action {
                    let _ = hotkey_tx.send(action);
                    egui_ctx.request_repaint();
                }
            }));

            let initial_tray_flags = tray::TRAY_FLAG_VISIBLE
                | if config.mini_mode {
                    tray::TRAY_FLAG_MINI
                } else {
                    0
                };
            let tray = tray::TrayController::spawn(
                tray_tx,
                cc.egui_ctx.clone(),
                initial_tray_flags,
            );

            Ok(Box::new(OverlayApp::new(
                cc,
                stats,
                poll_interval_secs,
                config,
                hotkey_rx,
                tray,
                tray_rx,
                hotkey_status,
            )))
        }),
    )
}
