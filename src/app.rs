use std::fs;
use std::sync::atomic::AtomicU64;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Local;
use eframe::egui;

use crate::config::{
    is_plausible_window_pos, OverlayConfig, MAX_AFK_CPU_MAX_PERCENT, MAX_OPACITY, MINI_SIZE,
    MIN_AFK_CPU_MAX_PERCENT, MIN_FULL_HEIGHT, MIN_FULL_WIDTH, MIN_OPACITY,
};
use crate::game_mode::{format_elapsed_compact, format_elapsed_hms, GameModeController};
use crate::monitor::SystemStats;
use crate::tray::{
    ensure_overlay_hidden_from_taskbar, TrayAction, TrayController, TRAY_FLAG_AFK,
    TRAY_FLAG_BOOST, TRAY_FLAG_LOCKED, TRAY_FLAG_MINI, TRAY_FLAG_VISIBLE,
};

const REPAINT_INTERVAL: Duration = Duration::from_secs(1);
const REPAINT_INTERVAL_AFK_LOCKED: Duration = Duration::from_secs(5);
const AUTOSAVE_DEBOUNCE: Duration = Duration::from_millis(350);
const BOOST_BADGE_COLOR: egui::Color32 = egui::Color32::from_rgb(100, 240, 150);
const BOOST_SUMMARY_COLOR: egui::Color32 = egui::Color32::from_rgb(140, 235, 175);
const AFK_BADGE_COLOR: egui::Color32 = egui::Color32::from_rgb(180, 160, 255);
const AFK_SUMMARY_COLOR: egui::Color32 = egui::Color32::from_rgb(195, 180, 255);

/// Actions sent from the global hotkey handler to the UI thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyAction {
    Lock,
    Mini,
    GameMode,
    AfkMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    Boost,
    Afk,
}

pub struct OverlayApp {
    stats: Arc<Mutex<SystemStats>>,
    game_mode: GameModeController,
    show_boost_settings: bool,
    settings_tab: SettingsTab,
    config: OverlayConfig,
    /// `true` = Locked Mode (click-through enabled, controls hidden).
    /// `false` = Interactive Mode (editable, draggable, resizable).
    is_locked: bool,
    is_visible: bool,
    hotkey_rx: mpsc::Receiver<HotkeyAction>,
    tray: TrayController,
    tray_rx: mpsc::Receiver<TrayAction>,
    config_dirty: bool,
    last_dirty_at: Option<Instant>,
    hotkey_status: Option<String>,
}

impl OverlayApp {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        stats: Arc<Mutex<SystemStats>>,
        poll_interval_secs: Arc<AtomicU64>,
        mut config: OverlayConfig,
        hotkey_rx: mpsc::Receiver<HotkeyAction>,
        tray: TrayController,
        tray_rx: mpsc::Receiver<TrayAction>,
        hotkey_status: Option<String>,
    ) -> Self {
        cc.egui_ctx.set_visuals(egui::Visuals::dark());
        install_thai_fallback_font(&cc.egui_ctx);

        // Crash-recovery: restore Windows CPU throttle & Power Mode if a previous session crashed.
        let mut recovered = false;
        if let Some(saved_cpu) = config.pending_cpu_power_restore.take() {
            GameModeController::recover_orphaned_cpu_power(&saved_cpu);
            recovered = true;
        }
        if let Some(saved_power) = config.pending_power_mode_restore.take() {
            GameModeController::recover_orphaned_power_mode(&saved_power);
            recovered = true;
        }
        if recovered {
            config.save();
        }

        Self {
            stats,
            game_mode: GameModeController::new(poll_interval_secs),
            show_boost_settings: false,
            settings_tab: SettingsTab::Boost,
            config,
            is_locked: false,
            is_visible: true,
            hotkey_rx,
            tray,
            tray_rx,
            config_dirty: false,
            last_dirty_at: None,
            hotkey_status,
        }
    }

    fn sync_tray_state(&self) {
        let mut flags = 0u8;
        if self.is_visible {
            flags |= TRAY_FLAG_VISIBLE;
        }
        if self.is_locked {
            flags |= TRAY_FLAG_LOCKED;
        }
        if self.config.mini_mode {
            flags |= TRAY_FLAG_MINI;
        }
        if self.game_mode.is_boost_active() {
            flags |= TRAY_FLAG_BOOST;
        } else if self.game_mode.is_afk_active() {
            flags |= TRAY_FLAG_AFK;
        }
        self.tray.update_state(flags);
    }

    fn set_visible(&mut self, ctx: &egui::Context, visible: bool) {
        self.is_visible = visible;
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(visible));
        if visible && !self.is_locked {
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        self.sync_tray_state();
        ctx.request_repaint();
    }

    fn exit_app(&mut self, ctx: &egui::Context) {
        self.game_mode.deactivate();
        self.sync_pending_power_restore();
        self.flush_config_if_needed(true);
        self.tray.shutdown();
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn process_tray_actions(&mut self, ctx: &egui::Context) {
        while let Ok(action) = self.tray_rx.try_recv() {
            match action {
                TrayAction::ToggleVisible => {
                    self.set_visible(ctx, !self.is_visible);
                }
                TrayAction::ShowAndUnlock => {
                    self.set_visible(ctx, true);
                    self.set_locked_internal(ctx, false, true);
                }
                TrayAction::ToggleLock => {
                    self.set_locked_internal(ctx, !self.is_locked, true);
                }
                TrayAction::ToggleMini => {
                    self.toggle_mini_mode(ctx);
                }
                TrayAction::ToggleGameMode => {
                    self.toggle_game_mode(ctx);
                }
                TrayAction::ToggleAfkMode => {
                    self.toggle_afk_mode(ctx);
                }
                TrayAction::Exit => {
                    self.exit_app(ctx);
                }
            }
        }
    }

    /// Durably syncs active CPU throttle & Power Mode restore snapshots into `overlay_config.json`.
    fn sync_pending_power_restore(&mut self) {
        let current_cpu = self.game_mode.pending_cpu_power_restore();
        let current_power = self.game_mode.pending_power_mode_restore();
        if current_cpu != self.config.pending_cpu_power_restore
            || current_power != self.config.pending_power_mode_restore
        {
            self.config.pending_cpu_power_restore = current_cpu;
            self.config.pending_power_mode_restore = current_power;
            self.config.save();
            self.config_dirty = false;
            self.last_dirty_at = None;
        }
    }

    /// Non-blocking poll for global hotkey events triggered even while a game has focus.
    fn process_hotkeys(&mut self, ctx: &egui::Context) {
        while let Ok(action) = self.hotkey_rx.try_recv() {
            match action {
                HotkeyAction::Lock => {
                    self.set_locked_internal(ctx, !self.is_locked, true);
                }
                HotkeyAction::Mini => {
                    self.toggle_mini_mode(ctx);
                }
                HotkeyAction::GameMode => {
                    self.toggle_game_mode(ctx);
                }
                HotkeyAction::AfkMode => {
                    self.toggle_afk_mode(ctx);
                }
            }
        }
    }

    /// Toggles Game Mode (boost) and optionally auto-locks the overlay when enabled.
    fn toggle_game_mode(&mut self, ctx: &egui::Context) {
        let active = self.game_mode.toggle(&self.config.game_mode);
        self.sync_pending_power_restore();
        if active && self.config.game_mode.auto_lock_on_boost && !self.is_locked {
            self.set_locked_internal(ctx, true, false);
        }
        self.sync_tray_state();
        ctx.request_repaint();
    }

    /// Toggles AFK Mode (lower heat/power while keeping games online).
    fn toggle_afk_mode(&mut self, ctx: &egui::Context) {
        self.game_mode
            .toggle_afk(&self.config.afk_mode, &self.config.game_mode.custom_bg_apps);
        self.sync_pending_power_restore();
        self.sync_tray_state();
        ctx.request_repaint();
    }

    /// Re-applies active Game Boost settings after an engine checkbox changes.
    fn reapply_game_mode_if_active(&mut self) {
        if self.game_mode.is_boost_active() {
            self.game_mode.deactivate();
            self.game_mode.activate(&self.config.game_mode);
            self.sync_pending_power_restore();
        }
    }

    /// Re-applies active AFK settings after an AFK checkbox/slider changes.
    fn reapply_afk_mode_if_active(&mut self) {
        if self.game_mode.is_afk_active() {
            self.game_mode
                .reapply_afk(&self.config.afk_mode, &self.config.game_mode.custom_bg_apps);
            self.sync_pending_power_restore();
        }
    }

    /// Switches between Locked (click-through) and Interactive modes using `ViewportCommand::MousePassthrough`.
    fn set_locked_internal(&mut self, ctx: &egui::Context, locked: bool, apply_link: bool) {
        self.is_locked = locked;
        ctx.send_viewport_cmd(egui::ViewportCommand::MousePassthrough(self.is_locked));
        if apply_link
            && self.config.game_mode.link_with_locked_mode
            && !self.game_mode.is_afk_active()
        {
            if self.is_locked {
                self.game_mode.activate(&self.config.game_mode);
            } else {
                self.game_mode.deactivate();
            }
            self.sync_pending_power_restore();
        }
        if self.is_locked {
            self.flush_config_if_needed(true);
        }
        self.sync_tray_state();
        ctx.request_repaint();
    }

    /// Switches between Full Mode and Mini Mode and resizes the native viewport immediately.
    fn toggle_mini_mode(&mut self, ctx: &egui::Context) {
        self.config.mini_mode = !self.config.mini_mode;

        let [w, h] = if self.config.mini_mode {
            MINI_SIZE
        } else {
            self.config.full_size
        };

        // Programmatically shrink or restore the frameless window via ViewportCommand::InnerSize.
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(w, h)));
        self.config.save();
        self.config_dirty = false;
        self.last_dirty_at = None;
        self.sync_tray_state();
        ctx.request_repaint();
    }

    /// Tracks window position and Full Mode size so they are persisted in `overlay_config.json`.
    fn sync_window_geometry(&mut self, ctx: &egui::Context) {
        if !self.is_visible {
            return;
        }
        let (outer_rect, inner_rect) =
            ctx.input(|i| (i.viewport().outer_rect, i.viewport().inner_rect));

        if let Some(rect) = outer_rect {
            let new_pos = [rect.min.x, rect.min.y];
            if is_plausible_window_pos(new_pos) {
                let changed = match self.config.window_pos {
                    Some([ox, oy]) => (ox - new_pos[0]).abs() > 1.0 || (oy - new_pos[1]).abs() > 1.0,
                    None => true,
                };
                if changed {
                    self.config.window_pos = Some(new_pos);
                    self.mark_dirty();
                }
            }
        }

        if !self.config.mini_mode {
            if let Some(rect) = inner_rect {
                let new_size = [rect.width(), rect.height()];
                if new_size[0] >= MIN_FULL_WIDTH
                    && new_size[1] >= MIN_FULL_HEIGHT
                    && ((self.config.full_size[0] - new_size[0]).abs() > 2.0
                        || (self.config.full_size[1] - new_size[1]).abs() > 2.0)
                {
                    self.config.full_size = new_size;
                    self.mark_dirty();
                }
            }
        }
    }

    fn mark_dirty(&mut self) {
        self.config_dirty = true;
        self.last_dirty_at = Some(Instant::now());
    }

    fn flush_config_if_needed(&mut self, force: bool) {
        if !self.config_dirty {
            return;
        }
        let should_save = force
            || self
                .last_dirty_at
                .map(|t| t.elapsed() >= AUTOSAVE_DEBOUNCE)
                .unwrap_or(true);

        if should_save {
            self.config.save();
            self.config_dirty = false;
            self.last_dirty_at = None;
        }
    }

    fn snapshot_stats(&self) -> SystemStats {
        self.stats.lock().map(|g| g.clone()).unwrap_or_default()
    }

    fn render_mini_mode(&mut self, ui: &mut egui::Ui, time_str: &str, stats: &SystemStats) {
        let gpu_text = format_gpu_text(stats);
        let boost_active = self.game_mode.is_boost_active();
        let afk_active = self.game_mode.is_afk_active();
        let afk_elapsed_compact = self
            .game_mode
            .afk_elapsed()
            .map(format_elapsed_compact)
            .unwrap_or_else(|| "0s".to_owned());

        ui.horizontal_centered(|ui| {
            // Attach drag ONLY to the left metrics strip so it never intercepts button clicks.
            let metrics_resp = ui
                .horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;

                    ui.label(
                        egui::RichText::new(time_str)
                            .monospace()
                            .strong()
                            .size(13.0)
                            .color(egui::Color32::from_rgb(235, 242, 255)),
                    );

                    ui.label(
                        egui::RichText::new("|")
                            .size(12.0)
                            .color(egui::Color32::from_gray(110)),
                    );

                    ui.label(
                        egui::RichText::new(format!("CPU {:>2.0}%", stats.cpu_usage))
                            .monospace()
                            .size(12.5)
                            .color(usage_color(stats.cpu_usage)),
                    );

                    ui.label(
                        egui::RichText::new("|")
                            .size(12.0)
                            .color(egui::Color32::from_gray(110)),
                    );

                    ui.label(
                        egui::RichText::new(gpu_text)
                            .monospace()
                            .size(12.5)
                            .color(gpu_color(stats.gpu_usage)),
                    );

                    if boost_active {
                        ui.label(
                            egui::RichText::new("[BOOST]")
                                .monospace()
                                .strong()
                                .size(11.0)
                                .color(BOOST_BADGE_COLOR),
                        );
                    } else if afk_active {
                        ui.label(
                            egui::RichText::new(format!("[AFK {afk_elapsed_compact}]"))
                                .monospace()
                                .strong()
                                .size(11.0)
                                .color(AFK_BADGE_COLOR),
                        );
                    }
                })
                .response;

            if !self.is_locked && metrics_resp.interact(egui::Sense::drag()).drag_started() {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }

            // Hide all buttons and controls while in Locked Mode.
            if !self.is_locked {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    if ui.small_button("Full").on_hover_text("Expand (Alt+M)").clicked() {
                        self.toggle_mini_mode(ui.ctx());
                    }
                    let afk_text = if afk_active {
                        egui::RichText::new("AFK").strong().color(AFK_BADGE_COLOR)
                    } else {
                        egui::RichText::new("AFK")
                    };
                    if ui
                        .small_button(afk_text)
                        .on_hover_text("AFK Mode (Alt+A)")
                        .clicked()
                    {
                        self.toggle_afk_mode(ui.ctx());
                    }
                    let boost_text = if boost_active {
                        egui::RichText::new("Boost")
                            .strong()
                            .color(BOOST_BADGE_COLOR)
                    } else {
                        egui::RichText::new("Boost")
                    };
                    if ui
                        .small_button(boost_text)
                        .on_hover_text("Game Boost (Alt+G)")
                        .clicked()
                    {
                        self.toggle_game_mode(ui.ctx());
                    }
                });
            }
        });
    }

    fn render_full_mode(&mut self, ui: &mut egui::Ui, time_str: &str, stats: &SystemStats) {
        let gpu_text = format_gpu_text(stats);
        let boost_active = self.game_mode.is_boost_active();
        let afk_active = self.game_mode.is_afk_active();
        let afk_elapsed_hms = self
            .game_mode
            .afk_elapsed()
            .map(format_elapsed_hms)
            .unwrap_or_else(|| "00:00:00".to_owned());

        // Top hardware monitor & clock bar (acts as drag handle in Interactive Mode).
        let header_resp = ui
            .horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 7.0;

                ui.label(
                    egui::RichText::new(time_str)
                        .monospace()
                        .strong()
                        .size(14.0)
                        .color(egui::Color32::from_rgb(235, 242, 255)),
                );

                ui.label(
                    egui::RichText::new("|")
                        .size(12.0)
                        .color(egui::Color32::from_gray(105)),
                );

                ui.label(
                    egui::RichText::new(format!("CPU {:>2.0}%", stats.cpu_usage))
                        .monospace()
                        .size(12.0)
                        .color(usage_color(stats.cpu_usage)),
                );

                ui.label(
                    egui::RichText::new(format!(
                        "RAM {:.1}/{:.1} GB",
                        stats.ram_used_gb, stats.ram_total_gb
                    ))
                    .monospace()
                    .size(12.0)
                    .color(egui::Color32::from_rgb(175, 215, 255)),
                );

                ui.label(
                    egui::RichText::new(gpu_text)
                        .monospace()
                        .size(12.0)
                        .color(gpu_color(stats.gpu_usage)),
                );

                if boost_active {
                    ui.label(
                        egui::RichText::new("[BOOST]")
                            .monospace()
                            .strong()
                            .size(11.0)
                            .color(BOOST_BADGE_COLOR),
                    );
                } else if afk_active {
                    ui.label(
                        egui::RichText::new(format!("[AFK {afk_elapsed_hms}]"))
                            .monospace()
                            .strong()
                            .size(11.0)
                            .color(AFK_BADGE_COLOR),
                    );
                }
            })
            .response;

        if !self.is_locked && header_resp.interact(egui::Sense::drag()).drag_started() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }

        // Interactive-only controls bar (hidden completely in Locked Mode).
        if !self.is_locked {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                ui.spacing_mut().slider_width = 48.0;

                ui.label(
                    egui::RichText::new("[EDIT]")
                        .monospace()
                        .strong()
                        .size(11.0)
                        .color(egui::Color32::from_rgb(80, 210, 255)),
                );

                ui.label(
                    egui::RichText::new("Opacity")
                        .size(11.0)
                        .color(egui::Color32::from_gray(190)),
                );

                let slider = ui.add(
                    egui::Slider::new(&mut self.config.opacity, MIN_OPACITY..=MAX_OPACITY)
                        .show_value(false),
                );
                if slider.changed() {
                    self.mark_dirty();
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .small_button("X")
                        .on_hover_text("ปิดโปรแกรมทั้งหมด")
                        .clicked()
                    {
                        self.exit_app(ui.ctx());
                    }
                    if ui
                        .small_button("_")
                        .on_hover_text("ซ่อนลงถาดไอคอนมุมขวาล่าง (ระบบยังรันอยู่)")
                        .clicked()
                    {
                        self.set_visible(ui.ctx(), false);
                    }
                    if ui
                        .small_button("Lock")
                        .on_hover_text("Enable click-through (Alt+O)")
                        .clicked()
                    {
                        self.set_locked_internal(ui.ctx(), true, true);
                    }
                    if ui
                        .small_button("Mini")
                        .on_hover_text("Mini Mode (Alt+M)")
                        .clicked()
                    {
                        self.toggle_mini_mode(ui.ctx());
                    }
                    let opts_text = if self.show_boost_settings {
                        egui::RichText::new("Opts")
                            .strong()
                            .color(egui::Color32::from_rgb(80, 210, 255))
                    } else {
                        egui::RichText::new("Opts")
                    };
                    if ui
                        .small_button(opts_text)
                        .on_hover_text("ตั้งค่าโหมดเล่นเกม / AFK")
                        .clicked()
                    {
                        self.show_boost_settings = !self.show_boost_settings;
                        if self.show_boost_settings {
                            self.settings_tab = if afk_active {
                                SettingsTab::Afk
                            } else {
                                SettingsTab::Boost
                            };
                        }
                    }
                    // Keep fixed button labels so toggling ON/OFF never shifts toolbar layout.
                    let afk_text = if afk_active {
                        egui::RichText::new("AFK")
                            .strong()
                            .color(AFK_BADGE_COLOR)
                    } else {
                        egui::RichText::new("AFK")
                    };
                    let afk_clicked = accented_small_button(
                        ui,
                        afk_active,
                        afk_text,
                        "เปิด/ปิด โหมด AFK ประหยัดไฟ/ลดความร้อน (Alt+A)",
                        egui::Color32::from_rgba_unmultiplied(72, 52, 130, 210),
                        egui::Color32::from_rgba_unmultiplied(92, 68, 165, 225),
                        egui::Color32::from_rgba_unmultiplied(180, 160, 255, 160),
                    );
                    if afk_clicked {
                        self.toggle_afk_mode(ui.ctx());
                    }
                    let boost_text = if boost_active {
                        egui::RichText::new("Boost")
                            .strong()
                            .color(BOOST_BADGE_COLOR)
                    } else {
                        egui::RichText::new("Boost")
                    };
                    let boost_clicked = accented_small_button(
                        ui,
                        boost_active,
                        boost_text,
                        "เปิด/ปิด โหมดเล่นเกม (Alt+G)",
                        egui::Color32::from_rgba_unmultiplied(32, 100, 58, 200),
                        egui::Color32::from_rgba_unmultiplied(45, 130, 76, 220),
                        egui::Color32::from_rgba_unmultiplied(100, 240, 150, 150),
                    );
                    if boost_clicked {
                        self.toggle_game_mode(ui.ctx());
                    }
                });
            });

            if boost_active {
                ui.add_space(2.0);
                ui.label(
                    egui::RichText::new(self.game_mode.status().summary_line())
                        .monospace()
                        .size(10.5)
                        .color(BOOST_SUMMARY_COLOR),
                );
            } else if afk_active {
                ui.add_space(2.0);
                ui.label(
                    egui::RichText::new(format!(
                        "AFK {afk_elapsed_hms} | {}",
                        self.game_mode.status().summary_line()
                    ))
                    .monospace()
                    .size(10.5)
                    .color(AFK_SUMMARY_COLOR),
                );
            }

            if self.show_boost_settings {
                ui.add_space(4.0);
                let frame_stroke_color = match self.settings_tab {
                    SettingsTab::Boost => egui::Color32::from_rgba_unmultiplied(100, 240, 150, 65),
                    SettingsTab::Afk => egui::Color32::from_rgba_unmultiplied(180, 160, 255, 80),
                };
                let card_frame = egui::Frame::new()
                    .fill(egui::Color32::from_rgba_unmultiplied(10, 14, 20, 185))
                    .stroke(egui::Stroke::new(1.0, frame_stroke_color))
                    .corner_radius(egui::CornerRadius::same(6))
                    .inner_margin(egui::Margin::symmetric(8, 6));

                let opts_max_height = (ui.available_height() - 100.0).clamp(90.0, 250.0);
                card_frame.show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    egui::ScrollArea::vertical()
                        .id_salt("opts_scroll")
                        .max_height(opts_max_height)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {

                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let boost_tab_selected = self.settings_tab == SettingsTab::Boost;
                        let boost_tab_label = if boost_tab_selected {
                            egui::RichText::new("Boost (Alt+G)")
                                .strong()
                                .size(11.0)
                                .color(BOOST_BADGE_COLOR)
                        } else {
                            egui::RichText::new("Boost (Alt+G)").size(11.0)
                        };
                        if ui.selectable_label(boost_tab_selected, boost_tab_label).clicked() {
                            self.settings_tab = SettingsTab::Boost;
                        }

                        let afk_tab_selected = self.settings_tab == SettingsTab::Afk;
                        let afk_tab_label = if afk_tab_selected {
                            egui::RichText::new("AFK (Alt+A)")
                                .strong()
                                .size(11.0)
                                .color(AFK_BADGE_COLOR)
                        } else {
                            egui::RichText::new("AFK (Alt+A)").size(11.0)
                        };
                        if ui.selectable_label(afk_tab_selected, afk_tab_label).clicked() {
                            self.settings_tab = SettingsTab::Afk;
                        }
                    });
                    ui.separator();

                    match self.settings_tab {
                        SettingsTab::Boost => {
                            let mut engine_changed = false;
                            let mut any_changed = false;

                            if ui
                                .checkbox(
                                    &mut self.config.game_mode.power_mode_boost,
                                    egui::RichText::new("โหมดพลังงานสูงสุด (Power Boost)").size(11.0),
                                )
                                .changed()
                            {
                                engine_changed = true;
                                any_changed = true;
                            }
                            if ui
                                .checkbox(
                                    &mut self.config.game_mode.throttle_bg_apps,
                                    egui::RichText::new("ลด Priority แอปเบื้องหลัง").size(11.0),
                                )
                                .changed()
                            {
                                engine_changed = true;
                                any_changed = true;
                            }
                            if ui
                                .checkbox(
                                    &mut self.config.game_mode.trim_bg_ram,
                                    egui::RichText::new("เคลียร์ RAM แอปเบื้องหลัง").size(11.0),
                                )
                                .changed()
                            {
                                engine_changed = true;
                                any_changed = true;
                            }
                            if ui
                                .checkbox(
                                    &mut self.config.game_mode.high_res_timer_and_awake,
                                    egui::RichText::new("Timer แม่นยำ & กันหน้าจอดับ").size(11.0),
                                )
                                .changed()
                            {
                                engine_changed = true;
                                any_changed = true;
                            }
                            if ui
                                .checkbox(
                                    &mut self.config.game_mode.eco_monitor_polling,
                                    egui::RichText::new("ลดความถี่ Monitor (Eco 3s)").size(11.0),
                                )
                                .changed()
                            {
                                engine_changed = true;
                                any_changed = true;
                            }

                            ui.separator();

                            if ui
                                .checkbox(
                                    &mut self.config.game_mode.link_with_locked_mode,
                                    egui::RichText::new("ผูก Boost กับโหมด Lock (Alt+O)")
                                        .size(11.0),
                                )
                                .changed()
                            {
                                any_changed = true;
                            }
                            if ui
                                .checkbox(
                                    &mut self.config.game_mode.auto_lock_on_boost,
                                    egui::RichText::new("ล็อกอัตโนมัติเมื่อเปิด Boost")
                                        .size(11.0),
                                )
                                .changed()
                            {
                                any_changed = true;
                            }

                            if any_changed {
                                self.mark_dirty();
                            }
                            if engine_changed {
                                self.reapply_game_mode_if_active();
                            }

                            ui.add_space(2.0);
                            ui.label(
                                egui::RichText::new(
                                    "Anti-Cheat Safe: ลดเฉพาะแอปเบื้องหลัง + คืนค่าอัตโนมัติเมื่อปิด",
                                )
                                .size(10.0)
                                .color(egui::Color32::from_gray(150)),
                            );
                        }
                        SettingsTab::Afk => {
                            let mut afk_changed = false;
                            let mut afk_reapply = false;

                            if ui
                                .checkbox(
                                    &mut self.config.afk_mode.power_saver_mode,
                                    egui::RichText::new("โหมดประหยัดไฟ (Power Efficiency)")
                                        .size(11.0),
                                )
                                .changed()
                            {
                                afk_changed = true;
                                afk_reapply = true;
                            }
                            if ui
                                .checkbox(
                                    &mut self.config.afk_mode.limit_cpu_max_state,
                                    egui::RichText::new("จำกัดเพดาน CPU สูงสุด (ลดความร้อน)")
                                        .size(11.0),
                                )
                                .changed()
                            {
                                afk_changed = true;
                                afk_reapply = true;
                            }
                            ui.horizontal(|ui| {
                                ui.add_space(18.0);
                                ui.label(
                                    egui::RichText::new("เพดาน CPU")
                                        .size(10.5)
                                        .color(egui::Color32::from_gray(185)),
                                );
                                let cpu_slider = ui.add_enabled(
                                    self.config.afk_mode.limit_cpu_max_state,
                                    egui::Slider::new(
                                        &mut self.config.afk_mode.cpu_max_percent,
                                        MIN_AFK_CPU_MAX_PERCENT..=MAX_AFK_CPU_MAX_PERCENT,
                                    )
                                    .suffix("%"),
                                );
                                if cpu_slider.changed() {
                                    afk_changed = true;
                                    if !cpu_slider.dragged() {
                                        afk_reapply = true;
                                    }
                                }
                                if cpu_slider.drag_stopped() {
                                    afk_reapply = true;
                                }
                            });
                            if ui
                                .checkbox(
                                    &mut self.config.afk_mode.minimize_game_window,
                                    egui::RichText::new("ย่อหน้าต่างเกม (ลดโหลด GPU)").size(11.0),
                                )
                                .changed()
                            {
                                afk_changed = true;
                                afk_reapply = true;
                            }
                            if ui
                                .checkbox(
                                    &mut self.config.afk_mode.throttle_and_trim_bg,
                                    egui::RichText::new("ลด Priority + เคลียร์ RAM แอปเบื้องหลัง")
                                        .size(11.0),
                                )
                                .changed()
                            {
                                afk_changed = true;
                                afk_reapply = true;
                            }
                            if ui
                                .checkbox(
                                    &mut self.config.afk_mode.keep_system_online,
                                    egui::RichText::new("กันเครื่องหลับ (ให้ออนเกมต่อได้)")
                                        .size(11.0),
                                )
                                .changed()
                            {
                                afk_changed = true;
                                afk_reapply = true;
                            }
                            if ui
                                .checkbox(
                                    &mut self.config.afk_mode.turn_off_display,
                                    egui::RichText::new("ปิดหน้าจออัตโนมัติ (หน่วง 1.5s)")
                                        .size(11.0),
                                )
                                .changed()
                            {
                                afk_changed = true;
                                afk_reapply = true;
                            }
                            if ui
                                .checkbox(
                                    &mut self.config.afk_mode.ultra_eco_monitor,
                                    egui::RichText::new("ลดความถี่ Monitor (Ultra Eco 5s)")
                                        .size(11.0),
                                )
                                .changed()
                            {
                                afk_changed = true;
                                afk_reapply = true;
                            }

                            if afk_changed {
                                self.mark_dirty();
                            }
                            if afk_reapply {
                                self.reapply_afk_mode_if_active();
                            }

                            ui.add_space(2.0);
                            ui.label(
                                egui::RichText::new(
                                    "Anti-Cheat Safe: ไม่แตะตัวเกม ย่อหน้าต่าง+ลดไฟ OS และคืนค่าอัตโนมัติเมื่อออก",
                                )
                                .size(10.0)
                                .color(egui::Color32::from_gray(150)),
                            );
                        }
                    }
                        });
                });
            }

            if let Some(status) = &self.hotkey_status {
                ui.label(
                    egui::RichText::new(status)
                        .size(10.5)
                        .color(egui::Color32::from_rgb(255, 190, 90)),
                );
            }
        }

        ui.add_space(4.0);
        ui.separator();
        ui.add_space(4.0);

        // Leave room for the bottom hint + resize grip while editing.
        let footer_reserve = if self.is_locked { 0.0 } else { 20.0 };
        let notes_height = (ui.available_height() - footer_reserve).max(40.0);

        ui.allocate_ui(egui::vec2(ui.available_width(), notes_height), |ui| {
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if self.is_locked {
                        // Clean read-only view during gameplay (no TextEdit chrome).
                        if self.config.notes.is_empty() {
                            ui.label(
                                egui::RichText::new("(No notes)")
                                    .size(12.0)
                                    .italics()
                                    .color(egui::Color32::from_gray(145)),
                            );
                        } else {
                            ui.label(
                                egui::RichText::new(&self.config.notes)
                                    .size(13.0)
                                    .color(egui::Color32::from_rgb(235, 238, 245)),
                            );
                        }
                    } else {
                        let editor = egui::TextEdit::multiline(&mut self.config.notes)
                            .desired_width(f32::INFINITY)
                            .desired_rows(6)
                            .frame(egui::Frame::new())
                            .hint_text("จดโน้ตกันลืม / สูตรเกม... (บันทึกอัตโนมัติ)");

                        if ui.add_sized(ui.available_size(), editor).changed() {
                            self.mark_dirty();
                        }
                    }
                });
        });

        // Bottom hint & custom corner resize handle (only in Interactive Mode).
        if !self.is_locked {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Alt+O: Lock | Alt+M: Mini | Alt+G: Boost | Alt+A: AFK")
                        .size(10.5)
                        .color(egui::Color32::from_gray(155)),
                );

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let grip = ui
                        .add(
                            egui::Label::new(
                                egui::RichText::new("◢")
                                    .size(13.0)
                                    .color(egui::Color32::from_gray(180)),
                            )
                            .sense(egui::Sense::drag()),
                        )
                        .on_hover_cursor(egui::CursorIcon::ResizeNwSe)
                        .on_hover_text("Drag to resize");

                    if grip.drag_started() {
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::BeginResize(
                            egui::ResizeDirection::SouthEast,
                        ));
                    }
                });
            });
        }
    }
}

impl eframe::App for OverlayApp {
    /// Keep the OS window surface completely transparent so only our custom rounded panel shows.
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        egui::Color32::TRANSPARENT.to_normalized_gamma_f32()
    }

    /// Non-visual per-frame logic: poll hotkeys/tray, hide from taskbar, track foreground,
    /// sync geometry, debounce auto-save, schedule repaint.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.process_hotkeys(ctx);
        self.process_tray_actions(ctx);
        // Re-assert WS_EX_TOOLWINDOW (cheap cached HWND check) because winit re-applies
        // WS_EX_APPWINDOW whenever window flags change (e.g. startup, MousePassthrough, Show/Hide).
        ensure_overlay_hidden_from_taskbar();
        self.game_mode.track_foreground_window();
        self.sync_window_geometry(ctx);
        self.flush_config_if_needed(false);

        // Repaint at 5s in AFK ultra-eco when locked or hidden, otherwise 1s for zero FPS impact.
        let interval = if self.game_mode.is_afk_active()
            && (self.is_locked || !self.is_visible)
            && self.config.afk_mode.ultra_eco_monitor
        {
            REPAINT_INTERVAL_AFK_LOCKED
        } else {
            REPAINT_INTERVAL
        };
        ctx.request_repaint_after(interval);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let stats = self.snapshot_stats();
        let time_str = Local::now().format("%H:%M:%S").to_string();

        let alpha = (self.config.opacity.clamp(MIN_OPACITY, MAX_OPACITY) * 255.0).round() as u8;
        let bg_color = egui::Color32::from_rgba_unmultiplied(15, 18, 24, alpha);
        let border_color = if self.is_locked {
            if self.game_mode.is_afk_active() {
                egui::Color32::from_rgba_unmultiplied(180, 160, 255, 85)
            } else if self.game_mode.is_boost_active() {
                egui::Color32::from_rgba_unmultiplied(100, 240, 150, 75)
            } else {
                egui::Color32::from_rgba_unmultiplied(255, 255, 255, 28)
            }
        } else {
            egui::Color32::from_rgba_unmultiplied(80, 210, 255, 165)
        };

        let inner_margin = if self.config.mini_mode {
            egui::Margin::symmetric(10, 4)
        } else {
            egui::Margin::same(10)
        };

        let panel_frame = egui::Frame::new()
            .fill(bg_color)
            .stroke(egui::Stroke::new(1.0, border_color))
            .corner_radius(egui::CornerRadius::same(8))
            .inner_margin(inner_margin);

        // eframe 0.38 / egui 0.38: `CentralPanel::show` takes `&mut egui::Ui` directly.
        egui::CentralPanel::default()
            .frame(panel_frame)
            .show(ui, |ui| {
                if self.config.mini_mode {
                    self.render_mini_mode(ui, &time_str, &stats);
                } else {
                    self.render_full_mode(ui, &time_str, &stats);
                }
            });
    }

    fn on_exit(&mut self) {
        self.game_mode.deactivate();
        self.sync_pending_power_restore();
        self.flush_config_if_needed(true);
        self.tray.shutdown();
    }
}

fn accented_small_button(
    ui: &mut egui::Ui,
    accent: bool,
    text: egui::RichText,
    hover_text: &str,
    inactive_fill: egui::Color32,
    hovered_fill: egui::Color32,
    stroke_color: egui::Color32,
) -> bool {
    if !accent {
        return ui.small_button(text).on_hover_text(hover_text).clicked();
    }

    let prev_inactive_fill = ui.visuals().widgets.inactive.weak_bg_fill;
    let prev_hovered_fill = ui.visuals().widgets.hovered.weak_bg_fill;
    let prev_inactive_stroke = ui.visuals().widgets.inactive.bg_stroke;
    {
        let widgets = &mut ui.visuals_mut().widgets;
        widgets.inactive.weak_bg_fill = inactive_fill;
        widgets.hovered.weak_bg_fill = hovered_fill;
        widgets.inactive.bg_stroke = egui::Stroke::new(1.0, stroke_color);
    }
    let clicked = ui.small_button(text).on_hover_text(hover_text).clicked();
    {
        let widgets = &mut ui.visuals_mut().widgets;
        widgets.inactive.weak_bg_fill = prev_inactive_fill;
        widgets.hovered.weak_bg_fill = prev_hovered_fill;
        widgets.inactive.bg_stroke = prev_inactive_stroke;
    }
    clicked
}

fn format_gpu_text(stats: &SystemStats) -> String {
    match (stats.gpu_usage, stats.gpu_temp) {
        (Some(usage), Some(temp)) => format!("GPU {:>2}% {}°C", usage, temp),
        (Some(usage), None) => format!("GPU {:>2}%", usage),
        (None, Some(temp)) => format!("GPU N/A {}°C", temp),
        (None, None) => "GPU N/A".to_owned(),
    }
}

fn usage_color(percent: f32) -> egui::Color32 {
    if percent >= 85.0 {
        egui::Color32::from_rgb(255, 105, 97)
    } else if percent >= 60.0 {
        egui::Color32::from_rgb(255, 200, 90)
    } else {
        egui::Color32::from_rgb(130, 230, 150)
    }
}

fn gpu_color(usage: Option<u32>) -> egui::Color32 {
    match usage {
        Some(u) => usage_color(u as f32),
        None => egui::Color32::from_gray(165),
    }
}

/// Attempts to register a Windows font containing Thai glyphs so Thai notes render cleanly.
fn install_thai_fallback_font(ctx: &egui::Context) {
    let candidates = [
        r"C:\Windows\Fonts\tahoma.ttf",
        r"C:\Windows\Fonts\LeelawUI.ttf",
    ];

    for path in candidates {
        if let Ok(bytes) = fs::read(path) {
            let mut fonts = egui::FontDefinitions::default();
            let font_name = "thai_fallback".to_owned();
            fonts
                .font_data
                .insert(font_name.clone(), egui::FontData::from_owned(bytes).into());

            if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
                family.push(font_name.clone());
            }
            if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
                family.push(font_name);
            }
            ctx.set_fonts(fonts);
            break;
        }
    }
}
