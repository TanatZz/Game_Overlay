use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const CONFIG_FILE: &str = "overlay_config.json";
pub const DEFAULT_FULL_SIZE: [f32; 2] = [460.0, 290.0];
pub const MINI_SIZE: [f32; 2] = [500.0, 34.0];
pub const MIN_FULL_WIDTH: f32 = 360.0;
pub const MIN_FULL_HEIGHT: f32 = 160.0;

pub const MIN_OPACITY: f32 = 0.15;
pub const MAX_OPACITY: f32 = 0.98;

pub const MIN_AFK_CPU_MAX_PERCENT: u32 = 30;
pub const MAX_AFK_CPU_MAX_PERCENT: u32 = 95;
pub const DEFAULT_AFK_CPU_MAX_PERCENT: u32 = 60;

/// User-configurable options for Game Mode boosts and background app handling.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GameModeSettings {
    pub power_mode_boost: bool,
    pub throttle_bg_apps: bool,
    pub trim_bg_ram: bool,
    pub high_res_timer_and_awake: bool,
    pub eco_monitor_polling: bool,
    pub link_with_locked_mode: bool,
    pub auto_lock_on_boost: bool,
    pub custom_bg_apps: Vec<String>,
}

impl Default for GameModeSettings {
    fn default() -> Self {
        Self {
            power_mode_boost: true,
            throttle_bg_apps: true,
            trim_bg_ram: true,
            high_res_timer_and_awake: true,
            eco_monitor_polling: true,
            link_with_locked_mode: false,
            auto_lock_on_boost: false,
            custom_bg_apps: Vec::new(),
        }
    }
}

/// User-configurable options for AFK Mode (lower heat/power while keeping games online).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AfkModeSettings {
    pub power_saver_mode: bool,
    pub limit_cpu_max_state: bool,
    pub cpu_max_percent: u32,
    pub minimize_game_window: bool,
    pub throttle_and_trim_bg: bool,
    pub keep_system_online: bool,
    pub turn_off_display: bool,
    pub ultra_eco_monitor: bool,
}

impl Default for AfkModeSettings {
    fn default() -> Self {
        Self {
            power_saver_mode: true,
            limit_cpu_max_state: true,
            cpu_max_percent: DEFAULT_AFK_CPU_MAX_PERCENT,
            minimize_game_window: true,
            throttle_and_trim_bg: true,
            keep_system_online: true,
            turn_off_display: false,
            ultra_eco_monitor: true,
        }
    }
}

/// Crash-recovery snapshot of Windows processor throttle indices modified by AFK Mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedCpuPowerState {
    pub scheme_data1: u32,
    pub scheme_data2: u16,
    pub scheme_data3: u16,
    pub scheme_data4: [u8; 8],
    pub ac_max: Option<u32>,
    pub dc_max: Option<u32>,
    pub ac_min: Option<u32>,
    pub dc_min: Option<u32>,
}

/// Crash-recovery snapshot of the previous Windows Power Overlay or Power Scheme GUID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SavedPowerModeState {
    Overlay {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    },
    Scheme {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    },
}

/// Persistent user settings saved to `overlay_config.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct OverlayConfig {
    pub notes: String,
    pub opacity: f32,
    pub mini_mode: bool,
    pub window_pos: Option<[f32; 2]>,
    pub full_size: [f32; 2],
    pub game_mode: GameModeSettings,
    pub afk_mode: AfkModeSettings,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_cpu_power_restore: Option<SavedCpuPowerState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_power_mode_restore: Option<SavedPowerModeState>,
}

impl Default for OverlayConfig {
    fn default() -> Self {
        Self {
            notes: String::new(),
            opacity: 0.78,
            mini_mode: false,
            window_pos: None,
            full_size: DEFAULT_FULL_SIZE,
            game_mode: GameModeSettings::default(),
            afk_mode: AfkModeSettings::default(),
            pending_cpu_power_restore: None,
            pending_power_mode_restore: None,
        }
    }
}

/// Resolves `overlay_config.json` next to the executable so shortcuts/startup launch
/// always share the same config and crash-recovery state.
pub fn config_file_path() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|dir| dir.join(CONFIG_FILE)))
        .unwrap_or_else(|| PathBuf::from(CONFIG_FILE))
}

/// Returns `true` for finite, non-minimized window coordinates (filtering Windows `[-32000, -32000]`).
pub fn is_plausible_window_pos(pos: [f32; 2]) -> bool {
    pos[0].is_finite()
        && pos[1].is_finite()
        && (-10_000.0..20_000.0).contains(&pos[0])
        && (-10_000.0..20_000.0).contains(&pos[1])
}

/// Validates a saved window coordinate against optional virtual desktop bounds `[x, y, w, h]`.
pub fn validate_window_pos(pos: [f32; 2], virtual_bounds: Option<[f32; 4]>) -> Option<[f32; 2]> {
    if !is_plausible_window_pos(pos) {
        return None;
    }

    if let Some([vx, vy, vw, vh]) = virtual_bounds {
        if vw > 0.0 && vh > 0.0 {
            let in_x = pos[0] >= vx - 100.0 && pos[0] <= vx + vw - 60.0;
            let in_y = pos[1] >= vy - 40.0 && pos[1] <= vy + vh - 40.0;
            if !in_x || !in_y {
                return None;
            }
        }
    }

    Some(pos)
}

#[cfg(windows)]
fn virtual_screen_bounds() -> Option<[f32; 4]> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
    };

    let (vx, vy, vw, vh) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };

    if vw > 0 && vh > 0 {
        Some([vx as f32, vy as f32, vw as f32, vh as f32])
    } else {
        None
    }
}

#[cfg(not(windows))]
fn virtual_screen_bounds() -> Option<[f32; 4]> {
    None
}

impl OverlayConfig {
    /// Loads configuration next to the executable, falling back to legacy CWD path if missing.
    pub fn load() -> Self {
        let exe_path = config_file_path();
        let raw = fs::read_to_string(&exe_path).or_else(|_| fs::read_to_string(Path::new(CONFIG_FILE)));
        let Ok(raw) = raw else {
            return Self::default();
        };

        let mut cfg: Self = serde_json::from_str(&raw).unwrap_or_default();
        cfg.sanitize();
        cfg
    }

    /// Saves the current configuration next to the executable as pretty-printed JSON.
    pub fn save(&self) {
        let path = config_file_path();
        if let Ok(json) = serde_json::to_string_pretty(self) {
            if let Err(err) = fs::write(&path, json) {
                eprintln!("Failed to save {}: {err}", path.display());
            }
        }
    }

    fn sanitize(&mut self) {
        self.opacity = self.opacity.clamp(MIN_OPACITY, MAX_OPACITY);
        self.full_size[0] = self.full_size[0].max(MIN_FULL_WIDTH);
        self.full_size[1] = self.full_size[1].max(MIN_FULL_HEIGHT);
        self.window_pos = self
            .window_pos
            .and_then(|pos| validate_window_pos(pos, virtual_screen_bounds()));
        self.afk_mode.cpu_max_percent = self
            .afk_mode
            .cpu_max_percent
            .clamp(MIN_AFK_CPU_MAX_PERCENT, MAX_AFK_CPU_MAX_PERCENT);

        let mut seen = HashSet::new();
        self.game_mode.custom_bg_apps = self
            .game_mode
            .custom_bg_apps
            .iter()
            .map(|app| app.trim().to_lowercase())
            .filter(|app| !app.is_empty() && seen.insert(app.clone()))
            .collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deserialize_legacy_config_without_game_mode() {
        let legacy_json = r#"{
            "notes": "Boss fight reminder",
            "opacity": 0.65,
            "mini_mode": true,
            "window_pos": [120.0, 48.0],
            "full_size": [420.0, 260.0]
        }"#;

        let mut cfg: OverlayConfig =
            serde_json::from_str(legacy_json).expect("legacy JSON should deserialize");
        cfg.sanitize();

        assert_eq!(cfg.notes, "Boss fight reminder");
        assert!((cfg.opacity - 0.65).abs() < f32::EPSILON);
        assert!(cfg.mini_mode);
        assert_eq!(cfg.window_pos, Some([120.0, 48.0]));
        assert_eq!(cfg.full_size, [420.0, 260.0]);
        assert_eq!(cfg.game_mode, GameModeSettings::default());
        assert!(cfg.game_mode.power_mode_boost);
        assert!(cfg.game_mode.throttle_bg_apps);
        assert!(cfg.game_mode.trim_bg_ram);
        assert!(cfg.game_mode.high_res_timer_and_awake);
        assert!(cfg.game_mode.eco_monitor_polling);
        assert!(!cfg.game_mode.link_with_locked_mode);
        assert!(!cfg.game_mode.auto_lock_on_boost);
        assert!(cfg.game_mode.custom_bg_apps.is_empty());
        assert_eq!(cfg.afk_mode, AfkModeSettings::default());
        assert!(cfg.pending_cpu_power_restore.is_none());
        assert!(cfg.pending_power_mode_restore.is_none());
    }

    #[test]
    fn validate_window_pos_rejects_minimized_nan_and_offscreen() {
        let dual_bounds = Some([-1920.0, 0.0, 3840.0, 1080.0]);
        let single_bounds = Some([0.0, 0.0, 1920.0, 1080.0]);

        assert_eq!(validate_window_pos([-32000.0, -32000.0], dual_bounds), None);
        assert_eq!(validate_window_pos([f32::NAN, 100.0], dual_bounds), None);
        assert_eq!(validate_window_pos([2500.0, 100.0], single_bounds), None);
        assert_eq!(
            validate_window_pos([100.0, 100.0], single_bounds),
            Some([100.0, 100.0])
        );
        assert_eq!(
            validate_window_pos([-800.0, 100.0], dual_bounds),
            Some([-800.0, 100.0])
        );
        assert_eq!(
            validate_window_pos([-800.0, 100.0], single_bounds),
            None
        );
    }

    #[test]
    fn pending_power_mode_restore_round_trips() {
        let cfg = OverlayConfig {
            pending_power_mode_restore: Some(SavedPowerModeState::Overlay {
                data1: 0x1234_5678,
                data2: 0x9abc,
                data3: 0xdef0,
                data4: [1, 2, 3, 4, 5, 6, 7, 8],
            }),
            ..Default::default()
        };

        let json = serde_json::to_string(&cfg).expect("config should serialize");
        let parsed: OverlayConfig = serde_json::from_str(&json).expect("config should deserialize");
        assert_eq!(parsed.pending_power_mode_restore, cfg.pending_power_mode_restore);
    }

    #[test]
    fn sanitize_clamps_afk_cpu_max_percent() {
        let mut cfg = OverlayConfig::default();
        cfg.afk_mode.cpu_max_percent = 10;
        cfg.sanitize();
        assert_eq!(cfg.afk_mode.cpu_max_percent, MIN_AFK_CPU_MAX_PERCENT);

        cfg.afk_mode.cpu_max_percent = 120;
        cfg.sanitize();
        assert_eq!(cfg.afk_mode.cpu_max_percent, MAX_AFK_CPU_MAX_PERCENT);
    }

    #[test]
    fn sanitize_normalizes_custom_bg_apps_preserving_order() {
        let mut cfg = OverlayConfig::default();
        cfg.game_mode.custom_bg_apps = vec![
            "  Chrome.EXE ".to_owned(),
            "".to_owned(),
            "   ".to_owned(),
            "Discord.exe".to_owned(),
            "chrome.exe".to_owned(),
            "SPOTIFY.exe\t".to_owned(),
            "DISCORD.EXE".to_owned(),
        ];

        cfg.sanitize();

        assert_eq!(
            cfg.game_mode.custom_bg_apps,
            vec!["chrome.exe", "discord.exe", "spotify.exe"]
        );
    }
}
