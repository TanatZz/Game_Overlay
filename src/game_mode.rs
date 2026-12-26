use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::config::{AfkModeSettings, GameModeSettings, SavedCpuPowerState, SavedPowerModeState};
use crate::monitor::{MONITOR_POLL_AFK_SECS, MONITOR_POLL_ECO_SECS, MONITOR_POLL_NORMAL_SECS};

/// Exact process names that must never be opened, throttled, or trimmed —
/// even if explicitly added to `custom_bg_apps`.
const PROTECTED_EXACT: &[&str] = &[
    "csrss.exe",
    "lsass.exe",
    "wininit.exe",
    "winlogon.exe",
    "services.exe",
    "svchost.exe",
    "dwm.exe",
    "explorer.exe",
    "audiodg.exe",
    "smss.exe",
    "system",
    "registry",
    "memory compression",
    "ntoskrnl.exe",
    "taskmgr.exe",
    "game_overlay.exe",
    "vgc.exe",
    "vgtray.exe",
    "beservice.exe",
    "faceitclient.exe",
    "faceitservice.exe",
];

/// Anti-cheat substrings that always force `ProcessPolicy::Ignore`.
const ANTI_CHEAT_SUBSTRINGS: &[&str] = &[
    "anticheat",
    "battleye",
    "bedaisy",
    "vanguard",
    "faceit",
    "gameguard",
    "xigncode",
    "nprotect",
    "ricochet",
    "punkbuster",
];

/// Voice/media apps that only receive `BELOW_NORMAL_PRIORITY_CLASS` (no EcoQoS)
/// to preserve crisp audio and voice chat.
const SOFT_THROTTLE_ALLOWLIST: &[&str] = &["discord.exe", "spotify.exe"];

/// Safe background apps eligible for `BELOW_NORMAL_PRIORITY_CLASS` + EcoQoS.
const FULL_ECO_ALLOWLIST: &[&str] = &[
    "chrome.exe",
    "msedge.exe",
    "firefox.exe",
    "brave.exe",
    "opera.exe",
    "opera_gx.exe",
    "vivaldi.exe",
    "arc.exe",
    "waterfox.exe",
    "msedgewebview2.exe",
    "steamwebhelper.exe",
    "epicwebhelper.exe",
    "onedrive.exe",
    "googledrivefs.exe",
    "dropbox.exe",
    "widgets.exe",
    "widgetservice.exe",
    "searchhost.exe",
    "phoneexperiencehost.exe",
    "teams.exe",
    "ms-teams.exe",
    "slack.exe",
    "notion.exe",
    "code.exe",
    "adobeupdateservice.exe",
    "ccxprocess.exe",
    "creative cloud.exe",
    "updater.exe",
    "googleupdate.exe",
    "microsoftedgeupdate.exe",
];

/// Windows shell window classes that AFK Mode must never minimize.
/// Note: `ApplicationFrameWindow` (UWP/Store games) is intentionally allowed.
const SHELL_WINDOW_CLASSES: &[&str] = &[
    "progman",
    "workerw",
    "shell_traywnd",
    "shell_secondarytraywnd",
    "notifyiconoverflowwindow",
    "dv2controlhost",
    "multitaskingviewframe",
    "xaml_windowedpopupclass",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ActiveMode {
    #[default]
    Normal,
    GameBoost,
    Afk,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProcessPolicy {
    Ignore,
    SoftThrottle,
    FullEcoThrottle,
}

/// Returns `true` if `class_name` belongs to Windows desktop/taskbar/shell UI.
pub(crate) fn is_shell_window_class(class_name: &str) -> bool {
    let lower = class_name.trim().to_ascii_lowercase();
    SHELL_WINDOW_CLASSES.contains(&lower.as_str())
}

/// Formats a duration as `HH:MM:SS` for the Full Mode AFK timer.
pub fn format_elapsed_hms(duration: Duration) -> String {
    let total_secs = duration.as_secs();
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    format!("{hours:02}:{mins:02}:{secs:02}")
}

/// Formats a duration compactly for the Mini Mode AFK badge (e.g. `45s`, `12m`, `1h05m`).
pub fn format_elapsed_compact(duration: Duration) -> String {
    let total_secs = duration.as_secs();
    if total_secs < 60 {
        format!("{total_secs}s")
    } else if total_secs < 3600 {
        format!("{}m", total_secs / 60)
    } else {
        let hours = total_secs / 3600;
        let mins = (total_secs % 3600) / 60;
        format!("{hours}h{mins:02}m")
    }
}

/// Classifies an executable name against the hard denylist, anti-cheat rules,
/// built-in safe allowlists, and user-configured `custom_bg_apps`.
///
/// Unknown processes (including games) always return `ProcessPolicy::Ignore`
/// so we never call `OpenProcess` on them.
pub(crate) fn classify_process(exe_name_lower: &str, custom_bg_apps: &[String]) -> ProcessPolicy {
    let exe = exe_name_lower.trim().to_ascii_lowercase();
    if exe.is_empty() {
        return ProcessPolicy::Ignore;
    }

    if PROTECTED_EXACT.contains(&exe.as_str())
        || ANTI_CHEAT_SUBSTRINGS.iter().any(|s| exe.contains(s))
    {
        return ProcessPolicy::Ignore;
    }

    if SOFT_THROTTLE_ALLOWLIST.contains(&exe.as_str()) {
        return ProcessPolicy::SoftThrottle;
    }

    if FULL_ECO_ALLOWLIST.contains(&exe.as_str()) {
        return ProcessPolicy::FullEcoThrottle;
    }

    if custom_bg_apps
        .iter()
        .any(|app| app.trim().eq_ignore_ascii_case(&exe))
    {
        return ProcessPolicy::FullEcoThrottle;
    }

    ProcessPolicy::Ignore
}

#[derive(Debug, Clone, Default)]
pub struct GameModeStatus {
    pub mode: ActiveMode,
    pub power_label: Option<String>,
    pub cpu_cap_percent: Option<u32>,
    pub game_minimized: bool,
    pub display_off_scheduled: bool,
    pub timer_1ms: bool,
    pub keep_awake: bool,
    pub keep_online_only: bool,
    pub self_eco: bool,
    pub throttled_count: usize,
    pub trimmed_count: usize,
    pub poll_interval_secs: u64,
}

impl GameModeStatus {
    /// Formats a concise ` | `-separated summary of active mode optimizations.
    pub fn summary_line(&self) -> String {
        match self.mode {
            ActiveMode::Normal => String::new(),
            ActiveMode::GameBoost => {
                let mut parts = Vec::new();

                if let Some(ref label) = self.power_label {
                    parts.push(format!("Power: {label}"));
                }
                if self.timer_1ms && self.keep_awake {
                    parts.push("1ms Timer + Awake".to_string());
                } else if self.timer_1ms {
                    parts.push("1ms Timer".to_string());
                } else if self.keep_awake {
                    parts.push("Keep Awake".to_string());
                }
                if self.throttled_count > 0 {
                    parts.push(format!("BG Throttled: {}", self.throttled_count));
                }
                if self.trimmed_count > 0 {
                    parts.push(format!("RAM Trimmed: {}", self.trimmed_count));
                }
                if self.poll_interval_secs >= MONITOR_POLL_ECO_SECS {
                    parts.push(format!("Eco {}s", self.poll_interval_secs));
                }

                if parts.is_empty() {
                    "Boost active".to_string()
                } else {
                    parts.join(" | ")
                }
            }
            ActiveMode::Afk => {
                let mut parts = Vec::new();

                if let Some(ref label) = self.power_label {
                    parts.push(format!("Power: {label}"));
                }
                if let Some(pct) = self.cpu_cap_percent {
                    parts.push(format!("CPU Cap: {pct}%"));
                }
                if self.game_minimized {
                    parts.push("Game Minimized".to_string());
                }
                if self.throttled_count > 0 {
                    parts.push(format!("BG Throttled: {}", self.throttled_count));
                }
                if self.trimmed_count > 0 {
                    parts.push(format!("RAM Trimmed: {}", self.trimmed_count));
                }
                if self.keep_online_only {
                    parts.push("Online".to_string());
                }
                if self.display_off_scheduled {
                    parts.push("Screen Off".to_string());
                }
                if self.poll_interval_secs >= MONITOR_POLL_AFK_SECS {
                    parts.push(format!("Ultra Eco {}s", self.poll_interval_secs));
                }

                if parts.is_empty() {
                    "AFK active".to_string()
                } else {
                    parts.join(" | ")
                }
            }
        }
    }
}

pub struct GameModeController {
    poll_interval_secs: Arc<AtomicU64>,
    afk_token: Arc<AtomicU64>,
    afk_started_at: Option<Instant>,
    last_external_hwnd: Option<isize>,
    status: GameModeStatus,
    restore: platform::RestoreState,
}

impl GameModeController {
    pub fn new(poll_interval_secs: Arc<AtomicU64>) -> Self {
        Self {
            poll_interval_secs,
            afk_token: Arc::new(AtomicU64::new(0)),
            afk_started_at: None,
            last_external_hwnd: None,
            status: GameModeStatus::default(),
            restore: platform::RestoreState::default(),
        }
    }

    /// Tracks the last valid foreground external window so clicking the overlay's AFK
    /// button still minimizes the game instead of another topmost overlay or popup.
    pub fn track_foreground_window(&mut self) {
        if let Some(hwnd) = platform::current_valid_external_hwnd() {
            self.last_external_hwnd = Some(hwnd);
        }
    }

    pub fn is_active(&self) -> bool {
        self.status.mode != ActiveMode::Normal
    }

    pub fn is_boost_active(&self) -> bool {
        self.status.mode == ActiveMode::GameBoost
    }

    pub fn is_afk_active(&self) -> bool {
        self.status.mode == ActiveMode::Afk
    }

    pub fn afk_elapsed(&self) -> Option<Duration> {
        self.afk_started_at.map(|started| started.elapsed())
    }

    pub fn status(&self) -> &GameModeStatus {
        &self.status
    }

    /// Returns the currently overridden Windows CPU throttle state (for crash recovery on disk).
    pub fn pending_cpu_power_restore(&self) -> Option<SavedCpuPowerState> {
        platform::get_saved_cpu_power(&self.restore)
    }

    /// Returns the currently overridden Windows Power Overlay/Scheme state (for crash recovery).
    pub fn pending_power_mode_restore(&self) -> Option<SavedPowerModeState> {
        platform::get_saved_power_mode(&self.restore)
    }

    /// Restores an orphaned CPU throttle state left behind after an abnormal exit.
    pub fn recover_orphaned_cpu_power(saved: &SavedCpuPowerState) {
        platform::restore_cpu_power(saved);
    }

    /// Restores an orphaned Power Overlay/Scheme left behind after an abnormal exit.
    pub fn recover_orphaned_power_mode(saved: &SavedPowerModeState) {
        platform::restore_power_mode_state(saved);
    }

    pub fn activate(&mut self, settings: &GameModeSettings) {
        if self.is_active() {
            self.deactivate();
        }

        let interval = if settings.eco_monitor_polling {
            MONITOR_POLL_ECO_SECS
        } else {
            MONITOR_POLL_NORMAL_SECS
        };

        let mut status = GameModeStatus {
            mode: ActiveMode::GameBoost,
            poll_interval_secs: interval,
            ..Default::default()
        };

        self.poll_interval_secs.store(interval, Ordering::Relaxed);
        self.restore = platform::apply_boost(settings, &mut status);
        self.status = status;
    }

    pub fn activate_afk(&mut self, afk: &AfkModeSettings, custom_bg_apps: &[String]) {
        self.activate_afk_internal(afk, custom_bg_apps, None, None, true);
    }

    /// Re-applies AFK options while preserving the session elapsed timer, keeping an already
    /// minimized game window minimized (avoiding async restore/minimize races), and avoiding
    /// re-blanking the monitor while the user is editing settings.
    pub fn reapply_afk(&mut self, afk: &AfkModeSettings, custom_bg_apps: &[String]) {
        if !self.is_afk_active() {
            return;
        }
        let started_at = self.afk_started_at;
        let prev_minimized = platform::take_minimized_hwnd(&mut self.restore);
        let kept_minimized = if afk.minimize_game_window {
            prev_minimized
        } else {
            if let Some(hwnd) = prev_minimized {
                platform::restore_minimized_window_public(hwnd);
            }
            None
        };
        self.activate_afk_internal(afk, custom_bg_apps, started_at, kept_minimized, false);
    }

    fn activate_afk_internal(
        &mut self,
        afk: &AfkModeSettings,
        custom_bg_apps: &[String],
        preserve_started_at: Option<Instant>,
        existing_minimized_hwnd: Option<isize>,
        trigger_display_off: bool,
    ) {
        if self.is_active() {
            self.deactivate();
        }

        let token = self.afk_token.fetch_add(1, Ordering::Relaxed) + 1;
        let interval = if afk.ultra_eco_monitor {
            MONITOR_POLL_AFK_SECS
        } else {
            MONITOR_POLL_NORMAL_SECS
        };

        let mut status = GameModeStatus {
            mode: ActiveMode::Afk,
            poll_interval_secs: interval,
            ..Default::default()
        };

        self.afk_started_at = Some(preserve_started_at.unwrap_or_else(Instant::now));
        self.poll_interval_secs.store(interval, Ordering::Relaxed);

        self.restore = platform::apply_afk(
            afk,
            custom_bg_apps,
            Arc::clone(&self.afk_token),
            token,
            existing_minimized_hwnd,
            self.last_external_hwnd,
            trigger_display_off,
            &mut status,
        );
        self.status = status;
    }

    pub fn deactivate(&mut self) {
        self.poll_interval_secs
            .store(MONITOR_POLL_NORMAL_SECS, Ordering::Relaxed);
        // Cancel any pending delayed display-off action.
        self.afk_token.fetch_add(1, Ordering::Relaxed);
        self.afk_started_at = None;

        if !self.is_active() {
            return;
        }

        platform::restore_all(&mut self.restore);
        self.status = GameModeStatus::default();
    }

    /// Toggles Game Boost Mode. If AFK Mode was active, switches to Game Boost.
    pub fn toggle(&mut self, settings: &GameModeSettings) -> bool {
        if self.is_boost_active() {
            self.deactivate();
            false
        } else {
            self.activate(settings);
            true
        }
    }

    /// Toggles AFK Mode. If Game Boost Mode was active, switches to AFK Mode.
    pub fn toggle_afk(&mut self, afk: &AfkModeSettings, custom_bg_apps: &[String]) -> bool {
        if self.is_afk_active() {
            self.deactivate();
            false
        } else {
            self.activate_afk(afk, custom_bg_apps);
            true
        }
    }
}

impl Drop for GameModeController {
    fn drop(&mut self) {
        self.deactivate();
    }
}

#[cfg(windows)]
mod platform {
    use std::mem::{size_of, transmute};
    use std::ptr;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    use std::thread;
    use std::time::Duration;

    use windows_sys::core::GUID;
    use windows_sys::Win32::Foundation::{
        CloseHandle, FreeLibrary, LocalFree, FILETIME, HANDLE, HMODULE, HWND, INVALID_HANDLE_VALUE,
        RECT,
    };
    use windows_sys::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
    use windows_sys::Win32::Media::{timeBeginPeriod, timeEndPeriod};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows_sys::Win32::System::Power::{
        PowerGetActiveScheme, PowerReadACValueIndex, PowerReadDCValueIndex, PowerSetActiveScheme,
        PowerWriteACValueIndex, PowerWriteDCValueIndex, SetThreadExecutionState, ES_CONTINUOUS,
        ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
    };
    use windows_sys::Win32::System::ProcessStatus::K32EmptyWorkingSet;
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentProcessId, GetPriorityClass, GetProcessTimes, OpenProcess,
        ProcessPowerThrottling, SetPriorityClass, SetProcessInformation,
        ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS,
        PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        PROCESS_POWER_THROTTLING_STATE, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION,
        PROCESS_SET_QUOTA,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetClassNameW, GetForegroundWindow, GetWindow, GetWindowLongW, GetWindowRect,
        GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, PostMessageW,
        ShowWindowAsync, GWL_EXSTYLE, GW_HWNDNEXT, GW_OWNER, HWND_BROADCAST, SC_MONITORPOWER,
        SW_MINIMIZE, SW_RESTORE, WM_SYSCOMMAND, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    };

    use super::{classify_process, is_shell_window_class, GameModeStatus, ProcessPolicy};
    use crate::config::{
        AfkModeSettings, GameModeSettings, SavedCpuPowerState, SavedPowerModeState,
        MAX_AFK_CPU_MAX_PERCENT, MIN_AFK_CPU_MAX_PERCENT,
    };

    // Windows 10/11 Power Mode Overlay GUID for "Best Performance".
    const GUID_BEST_PERFORMANCE: GUID = GUID {
        data1: 0xded5_74b5,
        data2: 0x45a0,
        data3: 0x4f42,
        data4: [0x87, 0x37, 0x46, 0x34, 0x5c, 0x09, 0xc2, 0x38],
    };

    // Windows 10/11 Power Mode Overlay GUID for "Best Power Efficiency".
    const GUID_POWER_SAVER_OVERLAY: GUID = GUID {
        data1: 0x961c_c777,
        data2: 0x2547,
        data3: 0x4f9d,
        data4: [0x81, 0x74, 0x7d, 0x86, 0x18, 0x1b, 0x8a, 0x7a],
    };

    // Classic power scheme GUID: Ultimate Performance (e9a42b02-d5df-448d-aa00-03f14749eb61).
    const GUID_ULTIMATE_PERFORMANCE: GUID = GUID {
        data1: 0xe9a4_2b02,
        data2: 0xd5df,
        data3: 0x448d,
        data4: [0xaa, 0x00, 0x03, 0xf1, 0x47, 0x49, 0xeb, 0x61],
    };

    // Classic power scheme GUID: High Performance (8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c).
    const GUID_HIGH_PERFORMANCE: GUID = GUID {
        data1: 0x8c5e_7fda,
        data2: 0xe8bf,
        data3: 0x4a96,
        data4: [0x9a, 0x85, 0xa6, 0xe2, 0x3a, 0x8c, 0x63, 0x5c],
    };

    // Classic power scheme GUID: Power Saver (a1841308-3541-4fab-bc81-f71556f20b4a).
    const GUID_POWER_SAVER_SCHEME: GUID = GUID {
        data1: 0xa184_1308,
        data2: 0x3541,
        data3: 0x4fab,
        data4: [0xbc, 0x81, 0xf7, 0x15, 0x56, 0xf2, 0x0b, 0x4a],
    };

    // Processor power subgroup & throttle setting GUIDs.
    const GUID_SUB_PROCESSOR: GUID = GUID {
        data1: 0x5453_3251,
        data2: 0x82be,
        data3: 0x4824,
        data4: [0x96, 0xc1, 0x47, 0xb6, 0x0b, 0x74, 0x0d, 0x00],
    };

    const GUID_PROCTHROTTLEMAX: GUID = GUID {
        data1: 0xbc50_38f7,
        data2: 0x23e0,
        data3: 0x4960,
        data4: [0x96, 0xda, 0x33, 0xab, 0xaf, 0x59, 0x35, 0xec],
    };

    const GUID_PROCTHROTTLEMIN: GUID = GUID {
        data1: 0x893d_ee8e,
        data2: 0x2bef,
        data3: 0x41e0,
        data4: [0x89, 0xc6, 0xb5, 0x5d, 0x09, 0x29, 0x96, 0x4c],
    };

    const DISPLAY_OFF_DELAY: Duration = Duration::from_millis(1500);
    const MAX_Z_ORDER_WALK: usize = 64;

    type PowerGetOverlayFn = unsafe extern "system" fn(*mut GUID) -> u32;
    type PowerSetOverlayFn = unsafe extern "system" fn(*const GUID) -> u32;

    struct OwnedHandle(HANDLE);

    impl OwnedHandle {
        fn new(handle: HANDLE) -> Option<Self> {
            if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                None
            } else {
                Some(Self(handle))
            }
        }
    }

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    struct OwnedModule(HMODULE);

    impl OwnedModule {
        fn load_wide(name: &str) -> Option<Self> {
            let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
            let handle = unsafe { LoadLibraryW(wide.as_ptr()) };
            if handle.is_null() {
                None
            } else {
                Some(Self(handle))
            }
        }
    }

    impl Drop for OwnedModule {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    FreeLibrary(self.0);
                }
            }
        }
    }

    enum PowerRestore {
        Overlay(GUID),
        Scheme(GUID),
    }

    struct ThrottledProcess {
        pid: u32,
        creation_time: (u32, u32),
        original_priority: Option<u32>,
        eco_applied: bool,
    }

    #[derive(Default)]
    pub(super) struct RestoreState {
        power: Option<PowerRestore>,
        cpu_power: Option<SavedCpuPowerState>,
        minimized_hwnd: Option<isize>,
        timer_active: bool,
        keep_awake_active: bool,
        self_original_priority: Option<u32>,
        self_eco_applied: bool,
        throttled_procs: Vec<ThrottledProcess>,
    }

    pub(super) fn get_saved_cpu_power(restore: &RestoreState) -> Option<SavedCpuPowerState> {
        restore.cpu_power.clone()
    }

    pub(super) fn get_saved_power_mode(restore: &RestoreState) -> Option<SavedPowerModeState> {
        restore.power.as_ref().map(|p| match *p {
            PowerRestore::Overlay(g) => SavedPowerModeState::Overlay {
                data1: g.data1,
                data2: g.data2,
                data3: g.data3,
                data4: g.data4,
            },
            PowerRestore::Scheme(g) => SavedPowerModeState::Scheme {
                data1: g.data1,
                data2: g.data2,
                data3: g.data3,
                data4: g.data4,
            },
        })
    }

    pub(super) fn restore_power_mode_state(saved: &SavedPowerModeState) {
        let power = match *saved {
            SavedPowerModeState::Overlay {
                data1,
                data2,
                data3,
                data4,
            } => PowerRestore::Overlay(GUID {
                data1,
                data2,
                data3,
                data4,
            }),
            SavedPowerModeState::Scheme {
                data1,
                data2,
                data3,
                data4,
            } => PowerRestore::Scheme(GUID {
                data1,
                data2,
                data3,
                data4,
            }),
        };
        restore_power(power);
    }

    pub(super) fn take_minimized_hwnd(restore: &mut RestoreState) -> Option<isize> {
        restore.minimized_hwnd.take()
    }

    pub(super) fn restore_minimized_window_public(raw_hwnd: isize) {
        restore_minimized_window(raw_hwnd);
    }

    pub(super) fn current_valid_external_hwnd() -> Option<isize> {
        let current_pid = unsafe { GetCurrentProcessId() };
        let fg = unsafe { GetForegroundWindow() };
        if is_minimizable_external_window(fg, current_pid, true) {
            Some(fg as isize)
        } else {
            None
        }
    }

    fn is_window_still_valid(raw_hwnd: isize) -> bool {
        let hwnd = raw_hwnd as HWND;
        !hwnd.is_null() && unsafe { IsWindow(hwnd) } != 0
    }

    fn guid_eq(a: &GUID, b: &GUID) -> bool {
        a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
    }

    fn get_active_scheme_guid() -> Option<GUID> {
        let mut active_ptr: *mut GUID = ptr::null_mut();
        if unsafe { PowerGetActiveScheme(ptr::null_mut(), &mut active_ptr) } == 0
            && !active_ptr.is_null()
        {
            let guid = unsafe { *active_ptr };
            unsafe {
                LocalFree(active_ptr.cast());
            }
            Some(guid)
        } else {
            None
        }
    }

    fn apply_power_boost() -> (Option<String>, Option<PowerRestore>) {
        // Prefer the modern Windows 10/11 Power Mode Overlay API when available.
        if let Some(module) = OwnedModule::load_wide("powrprof.dll") {
            let get_proc = unsafe {
                GetProcAddress(module.0, c"PowerGetActualOverlayScheme".as_ptr().cast()).or_else(
                    || GetProcAddress(module.0, c"PowerGetEffectiveOverlayScheme".as_ptr().cast()),
                )
            };
            let set_proc =
                unsafe { GetProcAddress(module.0, c"PowerSetActiveOverlayScheme".as_ptr().cast()) };

            if let (Some(get_raw), Some(set_raw)) = (get_proc, set_proc) {
                let get_fn: PowerGetOverlayFn = unsafe { transmute(get_raw) };
                let set_fn: PowerSetOverlayFn = unsafe { transmute(set_raw) };

                let mut current = GUID::default();
                if unsafe { get_fn(&mut current) } == 0 {
                    if guid_eq(&current, &GUID_BEST_PERFORMANCE) {
                        return (Some("Best Perf".to_string()), None);
                    }
                    if unsafe { set_fn(&GUID_BEST_PERFORMANCE) } == 0 {
                        return (
                            Some("Best Perf".to_string()),
                            Some(PowerRestore::Overlay(current)),
                        );
                    }
                }
            }
        }

        // Fallback to classic power scheme API.
        if let Some(prev) = get_active_scheme_guid() {
            if guid_eq(&prev, &GUID_ULTIMATE_PERFORMANCE) {
                return (Some("Ultimate Perf".to_string()), None);
            }
            if guid_eq(&prev, &GUID_HIGH_PERFORMANCE) {
                return (Some("High Perf".to_string()), None);
            }

            if unsafe { PowerSetActiveScheme(ptr::null_mut(), &GUID_ULTIMATE_PERFORMANCE) } == 0 {
                return (
                    Some("Ultimate Perf".to_string()),
                    Some(PowerRestore::Scheme(prev)),
                );
            }
            if unsafe { PowerSetActiveScheme(ptr::null_mut(), &GUID_HIGH_PERFORMANCE) } == 0 {
                return (
                    Some("High Perf".to_string()),
                    Some(PowerRestore::Scheme(prev)),
                );
            }
        }

        (None, None)
    }

    fn apply_power_saver() -> (Option<String>, Option<PowerRestore>) {
        // Prefer the modern Windows 10/11 Power Mode Overlay API when available.
        if let Some(module) = OwnedModule::load_wide("powrprof.dll") {
            let get_proc = unsafe {
                GetProcAddress(module.0, c"PowerGetActualOverlayScheme".as_ptr().cast()).or_else(
                    || GetProcAddress(module.0, c"PowerGetEffectiveOverlayScheme".as_ptr().cast()),
                )
            };
            let set_proc =
                unsafe { GetProcAddress(module.0, c"PowerSetActiveOverlayScheme".as_ptr().cast()) };

            if let (Some(get_raw), Some(set_raw)) = (get_proc, set_proc) {
                let get_fn: PowerGetOverlayFn = unsafe { transmute(get_raw) };
                let set_fn: PowerSetOverlayFn = unsafe { transmute(set_raw) };

                let mut current = GUID::default();
                if unsafe { get_fn(&mut current) } == 0 {
                    if guid_eq(&current, &GUID_POWER_SAVER_OVERLAY) {
                        return (Some("Efficiency".to_string()), None);
                    }
                    if unsafe { set_fn(&GUID_POWER_SAVER_OVERLAY) } == 0 {
                        return (
                            Some("Efficiency".to_string()),
                            Some(PowerRestore::Overlay(current)),
                        );
                    }
                }
            }
        }

        // Fallback to classic Power Saver scheme.
        if let Some(prev) = get_active_scheme_guid() {
            if guid_eq(&prev, &GUID_POWER_SAVER_SCHEME) {
                return (Some("Power Saver".to_string()), None);
            }
            if unsafe { PowerSetActiveScheme(ptr::null_mut(), &GUID_POWER_SAVER_SCHEME) } == 0 {
                return (
                    Some("Power Saver".to_string()),
                    Some(PowerRestore::Scheme(prev)),
                );
            }
        }

        (None, None)
    }

    fn restore_power(power: PowerRestore) {
        match power {
            PowerRestore::Overlay(prev) => {
                if let Some(module) = OwnedModule::load_wide("powrprof.dll") {
                    if let Some(set_raw) = unsafe {
                        GetProcAddress(module.0, c"PowerSetActiveOverlayScheme".as_ptr().cast())
                    } {
                        let set_fn: PowerSetOverlayFn = unsafe { transmute(set_raw) };
                        unsafe {
                            set_fn(&prev);
                        }
                    }
                }
            }
            PowerRestore::Scheme(prev) => unsafe {
                PowerSetActiveScheme(ptr::null_mut(), &prev);
            },
        }
    }

    fn read_ac_index(scheme: &GUID, setting: &GUID) -> Option<u32> {
        let mut val = 0u32;
        if unsafe {
            PowerReadACValueIndex(
                ptr::null_mut(),
                scheme,
                &GUID_SUB_PROCESSOR,
                setting,
                &mut val,
            )
        } == 0
        {
            Some(val)
        } else {
            None
        }
    }

    fn read_dc_index(scheme: &GUID, setting: &GUID) -> Option<u32> {
        let mut val = 0u32;
        if unsafe {
            PowerReadDCValueIndex(
                ptr::null_mut(),
                scheme,
                &GUID_SUB_PROCESSOR,
                setting,
                &mut val,
            )
        } == 0
        {
            Some(val)
        } else {
            None
        }
    }

    fn apply_cpu_cap(max_percent: u32) -> Option<SavedCpuPowerState> {
        let scheme = get_active_scheme_guid()?;
        let target_max = max_percent.clamp(MIN_AFK_CPU_MAX_PERCENT, MAX_AFK_CPU_MAX_PERCENT);
        let target_min = 5u32.min(target_max);

        let orig_ac_max = read_ac_index(&scheme, &GUID_PROCTHROTTLEMAX);
        let orig_dc_max = read_dc_index(&scheme, &GUID_PROCTHROTTLEMAX);
        let orig_ac_min = read_ac_index(&scheme, &GUID_PROCTHROTTLEMIN);
        let orig_dc_min = read_dc_index(&scheme, &GUID_PROCTHROTTLEMIN);

        let mut saved_ac_max = None;
        let mut saved_dc_max = None;
        let mut saved_ac_min = None;
        let mut saved_dc_min = None;

        // Lower PROCTHROTTLEMIN before lowering PROCTHROTTLEMAX so min <= max always holds.
        if let Some(prev) = orig_ac_min {
            if prev > target_min
                && unsafe {
                    PowerWriteACValueIndex(
                        ptr::null_mut(),
                        &scheme,
                        &GUID_SUB_PROCESSOR,
                        &GUID_PROCTHROTTLEMIN,
                        target_min,
                    )
                } == 0
            {
                saved_ac_min = Some(prev);
            }
        }
        if let Some(prev) = orig_dc_min {
            if prev > target_min
                && unsafe {
                    PowerWriteDCValueIndex(
                        ptr::null_mut(),
                        &scheme,
                        &GUID_SUB_PROCESSOR,
                        &GUID_PROCTHROTTLEMIN,
                        target_min,
                    )
                } == 0
            {
                saved_dc_min = Some(prev);
            }
        }

        if let Some(prev) = orig_ac_max {
            if unsafe {
                PowerWriteACValueIndex(
                    ptr::null_mut(),
                    &scheme,
                    &GUID_SUB_PROCESSOR,
                    &GUID_PROCTHROTTLEMAX,
                    target_max,
                )
            } == 0
            {
                saved_ac_max = Some(prev);
            }
        }
        if let Some(prev) = orig_dc_max {
            if unsafe {
                PowerWriteDCValueIndex(
                    ptr::null_mut(),
                    &scheme,
                    &GUID_SUB_PROCESSOR,
                    &GUID_PROCTHROTTLEMAX,
                    target_max,
                )
            } == 0
            {
                saved_dc_max = Some(prev);
            }
        }

        if saved_ac_max.is_none()
            && saved_dc_max.is_none()
            && saved_ac_min.is_none()
            && saved_dc_min.is_none()
        {
            return None;
        }

        unsafe {
            PowerSetActiveScheme(ptr::null_mut(), &scheme);
        }

        Some(SavedCpuPowerState {
            scheme_data1: scheme.data1,
            scheme_data2: scheme.data2,
            scheme_data3: scheme.data3,
            scheme_data4: scheme.data4,
            ac_max: saved_ac_max,
            dc_max: saved_dc_max,
            ac_min: saved_ac_min,
            dc_min: saved_dc_min,
        })
    }

    pub(super) fn restore_cpu_power(saved: &SavedCpuPowerState) {
        let scheme = GUID {
            data1: saved.scheme_data1,
            data2: saved.scheme_data2,
            data3: saved.scheme_data3,
            data4: saved.scheme_data4,
        };

        if let Some(val) = saved.ac_max {
            unsafe {
                PowerWriteACValueIndex(
                    ptr::null_mut(),
                    &scheme,
                    &GUID_SUB_PROCESSOR,
                    &GUID_PROCTHROTTLEMAX,
                    val,
                );
            }
        }
        if let Some(val) = saved.dc_max {
            unsafe {
                PowerWriteDCValueIndex(
                    ptr::null_mut(),
                    &scheme,
                    &GUID_SUB_PROCESSOR,
                    &GUID_PROCTHROTTLEMAX,
                    val,
                );
            }
        }
        if let Some(val) = saved.ac_min {
            unsafe {
                PowerWriteACValueIndex(
                    ptr::null_mut(),
                    &scheme,
                    &GUID_SUB_PROCESSOR,
                    &GUID_PROCTHROTTLEMIN,
                    val,
                );
            }
        }
        if let Some(val) = saved.dc_min {
            unsafe {
                PowerWriteDCValueIndex(
                    ptr::null_mut(),
                    &scheme,
                    &GUID_SUB_PROCESSOR,
                    &GUID_PROCTHROTTLEMIN,
                    val,
                );
            }
        }

        unsafe {
            PowerSetActiveScheme(ptr::null_mut(), &scheme);
        }
    }

    fn set_process_eco_qos(handle: HANDLE, enable: bool) -> bool {
        let state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: if enable {
                PROCESS_POWER_THROTTLING_EXECUTION_SPEED
            } else {
                0
            },
        };

        unsafe {
            SetProcessInformation(
                handle,
                ProcessPowerThrottling,
                (&state as *const PROCESS_POWER_THROTTLING_STATE).cast(),
                size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
            ) != 0
        }
    }

    fn get_process_creation_time(handle: HANDLE) -> Option<(u32, u32)> {
        let mut creation = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut exit = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut kernel = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut user = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };

        let ok = unsafe {
            GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) != 0
        };
        if ok {
            Some((creation.dwLowDateTime, creation.dwHighDateTime))
        } else {
            None
        }
    }

    fn get_window_pid(hwnd: HWND) -> u32 {
        if hwnd.is_null() {
            return 0;
        }
        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
        }
        pid
    }

    fn get_foreground_pid() -> u32 {
        get_window_pid(unsafe { GetForegroundWindow() })
    }

    fn window_class_name(hwnd: HWND) -> String {
        let mut buf = [0u16; 128];
        let len = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        if len <= 0 {
            String::new()
        } else {
            String::from_utf16_lossy(&buf[..len as usize])
        }
    }

    fn is_minimizable_external_window(hwnd: HWND, current_pid: u32, allow_topmost: bool) -> bool {
        if hwnd.is_null() {
            return false;
        }
        if unsafe { IsWindow(hwnd) } == 0
            || unsafe { IsWindowVisible(hwnd) } == 0
            || unsafe { IsIconic(hwnd) } != 0
        {
            return false;
        }
        let pid = get_window_pid(hwnd);
        if pid == 0 || pid == current_pid {
            return false;
        }
        if !unsafe { GetWindow(hwnd, GW_OWNER) }.is_null() {
            return false;
        }
        let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
        if (ex_style & WS_EX_TOOLWINDOW) != 0
            || (ex_style & WS_EX_NOACTIVATE) != 0
            || (!allow_topmost && (ex_style & WS_EX_TOPMOST) != 0)
        {
            return false;
        }
        let mut cloaked: u32 = 0;
        let dwm_hr = unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED as u32,
                (&mut cloaked as *mut u32).cast(),
                size_of::<u32>() as u32,
            )
        };
        if dwm_hr == 0 && cloaked != 0 {
            return false;
        }
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        if unsafe { GetWindowRect(hwnd, &mut rect) } == 0
            || (rect.right - rect.left) < 100
            || (rect.bottom - rect.top) < 100
        {
            return false;
        }
        let class_name = window_class_name(hwnd);
        !(class_name.is_empty() || is_shell_window_class(&class_name))
    }

    /// Minimizes the foreground game window (or the previously focused external window when
    /// the user clicked the overlay's UI button) using only window messages — zero
    /// `OpenProcess` calls on games.
    fn minimize_active_game_window(last_external_hwnd: Option<isize>) -> Option<isize> {
        let current_pid = unsafe { GetCurrentProcessId() };
        let fg = unsafe { GetForegroundWindow() };

        if is_minimizable_external_window(fg, current_pid, true) {
            if unsafe { ShowWindowAsync(fg, SW_MINIMIZE) } != 0 {
                return Some(fg as isize);
            }
            return None;
        }

        if let Some(raw) = last_external_hwnd {
            let last_hwnd = raw as HWND;
            if is_minimizable_external_window(last_hwnd, current_pid, true) {
                if unsafe { ShowWindowAsync(last_hwnd, SW_MINIMIZE) } != 0 {
                    return Some(raw);
                }
                return None;
            }
        }

        // Fallback: walk Z-order behind the overlay, skipping other topmost overlays.
        let mut candidate = fg;
        for _ in 0..MAX_Z_ORDER_WALK {
            if candidate.is_null() {
                break;
            }
            candidate = unsafe { GetWindow(candidate, GW_HWNDNEXT) };
            if is_minimizable_external_window(candidate, current_pid, false) {
                if unsafe { ShowWindowAsync(candidate, SW_MINIMIZE) } != 0 {
                    return Some(candidate as isize);
                }
                return None;
            }
        }

        None
    }

    fn restore_minimized_window(raw_hwnd: isize) {
        let hwnd = raw_hwnd as HWND;
        if unsafe { IsWindow(hwnd) } != 0 && unsafe { IsIconic(hwnd) } != 0 {
            unsafe {
                ShowWindowAsync(hwnd, SW_RESTORE);
            }
        }
    }

    fn schedule_display_off(afk_token: Arc<AtomicU64>, expected_token: u64) {
        let _ = thread::Builder::new()
            .name("afk-display-off".to_owned())
            .spawn(move || {
                thread::sleep(DISPLAY_OFF_DELAY);
                if afk_token.load(Ordering::Relaxed) == expected_token {
                    unsafe {
                        PostMessageW(HWND_BROADCAST, WM_SYSCOMMAND, SC_MONITORPOWER as usize, 2);
                    }
                }
            });
    }

    fn exe_name_from_entry(entry: &PROCESSENTRY32W) -> String {
        let len = entry
            .szExeFile
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.szExeFile.len());
        String::from_utf16_lossy(&entry.szExeFile[..len])
    }

    fn lower_priority_if_normal(handle: HANDLE) -> Option<u32> {
        let current = unsafe { GetPriorityClass(handle) };
        if (current == NORMAL_PRIORITY_CLASS || current == ABOVE_NORMAL_PRIORITY_CLASS)
            && unsafe { SetPriorityClass(handle, BELOW_NORMAL_PRIORITY_CLASS) } != 0
        {
            return Some(current);
        }
        None
    }

    fn apply_self_eco(trim_ram: bool, status: &mut GameModeStatus, restore: &mut RestoreState) {
        if cfg!(test) {
            return;
        }
        let self_handle = unsafe { GetCurrentProcess() };
        restore.self_original_priority = lower_priority_if_normal(self_handle);
        if set_process_eco_qos(self_handle, true) {
            restore.self_eco_applied = true;
            status.self_eco = true;
        }
        if trim_ram && unsafe { K32EmptyWorkingSet(self_handle) } != 0 {
            status.trimmed_count += 1;
        }
    }

    fn apply_background_throttling(
        throttle: bool,
        trim: bool,
        custom_bg_apps: &[String],
        status: &mut GameModeStatus,
        restore: &mut RestoreState,
    ) {
        if !throttle && !trim {
            return;
        }

        let Some(snapshot) =
            OwnedHandle::new(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) })
        else {
            return;
        };

        let current_pid = unsafe { GetCurrentProcessId() };
        let foreground_pid = get_foreground_pid();

        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };

        let mut has_entry = unsafe { Process32FirstW(snapshot.0, &mut entry) != 0 };
        while has_entry {
            let pid = entry.th32ProcessID;
            if pid != 0
                && pid != 4
                && pid != current_pid
                && (foreground_pid == 0 || pid != foreground_pid)
            {
                let exe_name = exe_name_from_entry(&entry);
                let policy = classify_process(&exe_name, custom_bg_apps);
                if policy != ProcessPolicy::Ignore {
                    let base_access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_INFORMATION;
                    let mut can_trim = false;
                    let proc_handle = if trim {
                        if let Some(h) = OwnedHandle::new(unsafe {
                            OpenProcess(base_access | PROCESS_SET_QUOTA, 0, pid)
                        }) {
                            can_trim = true;
                            Some(h)
                        } else {
                            OwnedHandle::new(unsafe { OpenProcess(base_access, 0, pid) })
                        }
                    } else {
                        OwnedHandle::new(unsafe { OpenProcess(base_access, 0, pid) })
                    };

                    if let Some(handle) = proc_handle {
                        let creation_time = get_process_creation_time(handle.0);

                        if throttle {
                            // Require creation_time before mutating so every change can be safely restored.
                            if let Some(ct) = creation_time {
                                let modified_priority = lower_priority_if_normal(handle.0);
                                let modified_eco = if policy == ProcessPolicy::FullEcoThrottle {
                                    set_process_eco_qos(handle.0, true)
                                } else {
                                    false
                                };

                                if modified_priority.is_some() || modified_eco {
                                    status.throttled_count += 1;
                                    restore.throttled_procs.push(ThrottledProcess {
                                        pid,
                                        creation_time: ct,
                                        original_priority: modified_priority,
                                        eco_applied: modified_eco,
                                    });
                                }
                            }
                        }

                        if trim && can_trim && unsafe { K32EmptyWorkingSet(handle.0) } != 0 {
                            status.trimmed_count += 1;
                        }
                    }
                }
            }

            has_entry = unsafe { Process32NextW(snapshot.0, &mut entry) != 0 };
        }
    }

    pub(super) fn apply_boost(
        settings: &GameModeSettings,
        status: &mut GameModeStatus,
    ) -> RestoreState {
        let mut restore = RestoreState::default();

        // 1. Power Mode Boost
        if settings.power_mode_boost {
            let (label, power_restore) = apply_power_boost();
            status.power_label = label;
            restore.power = power_restore;
        }

        // 2. High-Resolution Timer & Keep Awake
        if settings.high_res_timer_and_awake {
            if unsafe { timeBeginPeriod(1) } == 0 {
                restore.timer_active = true;
                status.timer_1ms = true;
            }
            if unsafe {
                SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED)
            } != 0
            {
                restore.keep_awake_active = true;
                status.keep_awake = true;
            }
        }

        // 3. Overlay Self-Optimization
        apply_self_eco(settings.trim_bg_ram, status, &mut restore);

        // 4. Anti-Cheat-Safe Background Process Throttling & RAM Trim
        apply_background_throttling(
            settings.throttle_bg_apps,
            settings.trim_bg_ram,
            &settings.custom_bg_apps,
            status,
            &mut restore,
        );

        restore
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_afk(
        afk: &AfkModeSettings,
        custom_bg_apps: &[String],
        afk_token: Arc<AtomicU64>,
        expected_token: u64,
        existing_minimized_hwnd: Option<isize>,
        last_external_hwnd: Option<isize>,
        trigger_display_off: bool,
        status: &mut GameModeStatus,
    ) -> RestoreState {
        let mut restore = RestoreState::default();

        // 1. Power Saver / Best Power Efficiency overlay
        if afk.power_saver_mode {
            let (label, power_restore) = apply_power_saver();
            status.power_label = label;
            restore.power = power_restore;
        }

        // 2. Cap maximum CPU processor state (reduces heat, boost spikes, and fan noise)
        if afk.limit_cpu_max_state {
            if let Some(saved_cpu) = apply_cpu_cap(afk.cpu_max_percent) {
                status.cpu_cap_percent = Some(
                    afk.cpu_max_percent
                        .clamp(MIN_AFK_CPU_MAX_PERCENT, MAX_AFK_CPU_MAX_PERCENT),
                );
                restore.cpu_power = Some(saved_cpu);
            }
        }

        // 3. Keep system/network online while allowing the monitor to sleep
        if afk.keep_system_online
            && unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) } != 0
        {
            restore.keep_awake_active = true;
            status.keep_online_only = true;
        }

        // 4. Minimize active game window (safe window message only — dramatically drops GPU load)
        if afk.minimize_game_window {
            if let Some(hwnd) = existing_minimized_hwnd.filter(|&h| is_window_still_valid(h)) {
                restore.minimized_hwnd = Some(hwnd);
                status.game_minimized = true;
            } else if let Some(hwnd) = minimize_active_game_window(last_external_hwnd) {
                restore.minimized_hwnd = Some(hwnd);
                status.game_minimized = true;
            }
        }

        // 5. Overlay Self-Optimization + Allowlisted Background Throttling & RAM Trim
        apply_self_eco(afk.throttle_and_trim_bg, status, &mut restore);
        apply_background_throttling(
            afk.throttle_and_trim_bg,
            afk.throttle_and_trim_bg,
            custom_bg_apps,
            status,
            &mut restore,
        );

        // 6. Optional delayed monitor power-off
        if afk.turn_off_display && trigger_display_off {
            status.display_off_scheduled = true;
            schedule_display_off(afk_token, expected_token);
        }

        restore
    }

    pub(super) fn restore_all(restore: &mut RestoreState) {
        // 1. Restore background processes (verify creation time to guard against PID reuse).
        for proc_rec in restore.throttled_procs.drain(..) {
            let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_INFORMATION;
            let Some(handle) = OwnedHandle::new(unsafe { OpenProcess(access, 0, proc_rec.pid) })
            else {
                continue;
            };

            if get_process_creation_time(handle.0) != Some(proc_rec.creation_time) {
                continue;
            }

            if let Some(orig_priority) = proc_rec.original_priority {
                unsafe {
                    SetPriorityClass(handle.0, orig_priority);
                }
            }
            if proc_rec.eco_applied {
                set_process_eco_qos(handle.0, false);
            }
        }

        // 2. Restore overlay's own priority and EcoQoS state.
        let self_handle = unsafe { GetCurrentProcess() };
        if let Some(orig_priority) = restore.self_original_priority.take() {
            unsafe {
                SetPriorityClass(self_handle, orig_priority);
            }
        }
        if restore.self_eco_applied {
            set_process_eco_qos(self_handle, false);
            restore.self_eco_applied = false;
        }

        // 3. Restore processor throttle indices before restoring the power scheme.
        if let Some(cpu_power) = restore.cpu_power.take() {
            restore_cpu_power(&cpu_power);
        }

        // 4. Restore previous power overlay or power scheme.
        if let Some(power) = restore.power.take() {
            restore_power(power);
        }

        // 5. Restore keep-awake execution state.
        if restore.keep_awake_active {
            unsafe {
                SetThreadExecutionState(ES_CONTINUOUS);
            }
            restore.keep_awake_active = false;
        }

        // 6. Restore high-resolution timer period.
        if restore.timer_active {
            unsafe {
                timeEndPeriod(1);
            }
            restore.timer_active = false;
        }

        // 7. Restore minimized game window if it still exists and is iconic.
        if let Some(hwnd) = restore.minimized_hwnd.take() {
            restore_minimized_window(hwnd);
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use std::sync::atomic::AtomicU64;
    use std::sync::Arc;

    use super::GameModeStatus;
    use crate::config::{
        AfkModeSettings, GameModeSettings, SavedCpuPowerState, SavedPowerModeState,
    };

    #[derive(Default)]
    pub(super) struct RestoreState;

    pub(super) fn get_saved_cpu_power(_restore: &RestoreState) -> Option<SavedCpuPowerState> {
        None
    }

    pub(super) fn get_saved_power_mode(_restore: &RestoreState) -> Option<SavedPowerModeState> {
        None
    }

    pub(super) fn restore_cpu_power(_saved: &SavedCpuPowerState) {}

    pub(super) fn restore_power_mode_state(_saved: &SavedPowerModeState) {}

    pub(super) fn take_minimized_hwnd(_restore: &mut RestoreState) -> Option<isize> {
        None
    }

    pub(super) fn restore_minimized_window_public(_raw_hwnd: isize) {}

    pub(super) fn current_valid_external_hwnd() -> Option<isize> {
        None
    }

    pub(super) fn apply_boost(
        _settings: &GameModeSettings,
        _status: &mut GameModeStatus,
    ) -> RestoreState {
        RestoreState
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_afk(
        _afk: &AfkModeSettings,
        _custom_bg_apps: &[String],
        _afk_token: Arc<AtomicU64>,
        _expected_token: u64,
        _existing_minimized_hwnd: Option<isize>,
        _last_external_hwnd: Option<isize>,
        _trigger_display_off: bool,
        _status: &mut GameModeStatus,
    ) -> RestoreState {
        RestoreState
    }

    pub(super) fn restore_all(_restore: &mut RestoreState) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_off_boost_settings() -> GameModeSettings {
        GameModeSettings {
            power_mode_boost: false,
            throttle_bg_apps: false,
            trim_bg_ram: false,
            high_res_timer_and_awake: false,
            eco_monitor_polling: true,
            link_with_locked_mode: false,
            auto_lock_on_boost: false,
            custom_bg_apps: Vec::new(),
        }
    }

    fn all_off_afk_settings() -> AfkModeSettings {
        AfkModeSettings {
            power_saver_mode: false,
            limit_cpu_max_state: false,
            cpu_max_percent: 60,
            minimize_game_window: false,
            throttle_and_trim_bg: false,
            keep_system_online: false,
            turn_off_display: false,
            ultra_eco_monitor: true,
        }
    }

    #[test]
    fn classify_process_allowlists_and_case_insensitivity() {
        let custom = vec!["MyLauncher.exe".to_string()];

        assert_eq!(
            classify_process("CHROME.EXE", &custom),
            ProcessPolicy::FullEcoThrottle
        );
        assert_eq!(
            classify_process("SteamWebHelper.exe", &custom),
            ProcessPolicy::FullEcoThrottle
        );
        assert_eq!(
            classify_process("mylauncher.exe", &custom),
            ProcessPolicy::FullEcoThrottle
        );
        assert_eq!(
            classify_process("Discord.EXE", &custom),
            ProcessPolicy::SoftThrottle
        );
        assert_eq!(
            classify_process("spotify.exe", &custom),
            ProcessPolicy::SoftThrottle
        );
    }

    #[test]
    fn classify_process_ignores_unknown_games() {
        let custom = vec!["chrome.exe".to_string()];

        assert_eq!(classify_process("cs2.exe", &custom), ProcessPolicy::Ignore);
        assert_eq!(
            classify_process("VALORANT-Win64-Shipping.exe", &custom),
            ProcessPolicy::Ignore
        );
        assert_eq!(
            classify_process("eldenring.exe", &custom),
            ProcessPolicy::Ignore
        );
        assert_eq!(classify_process("   ", &custom), ProcessPolicy::Ignore);
    }

    #[test]
    fn classify_process_denylist_overrides_custom_bg_apps() {
        let custom = vec![
            "csrss.exe".to_string(),
            "audiodg.exe".to_string(),
            "game_overlay.exe".to_string(),
            "vgc.exe".to_string(),
            "MyEasyAntiCheat.exe".to_string(),
            "battleye_launcher.exe".to_string(),
            "faceit_ac.exe".to_string(),
        ];

        for app in &custom {
            assert_eq!(
                classify_process(app, &custom),
                ProcessPolicy::Ignore,
                "expected {app} to remain protected"
            );
        }
    }

    #[test]
    fn shell_window_class_filter_blocks_shell_but_allows_uwp_games() {
        assert!(is_shell_window_class("Progman"));
        assert!(is_shell_window_class("WORKERW"));
        assert!(is_shell_window_class("Shell_TrayWnd"));
        assert!(is_shell_window_class("Shell_SecondaryTrayWnd"));
        assert!(is_shell_window_class("NotifyIconOverflowWindow"));
        assert!(!is_shell_window_class("ApplicationFrameWindow"));
        assert!(!is_shell_window_class("UnrealWindow"));
        assert!(!is_shell_window_class("UnityWndClass"));
    }

    #[test]
    fn elapsed_formatting_helpers() {
        assert_eq!(format_elapsed_hms(Duration::from_secs(0)), "00:00:00");
        assert_eq!(format_elapsed_hms(Duration::from_secs(65)), "00:01:05");
        assert_eq!(format_elapsed_hms(Duration::from_secs(3661)), "01:01:01");

        assert_eq!(format_elapsed_compact(Duration::from_secs(45)), "45s");
        assert_eq!(format_elapsed_compact(Duration::from_secs(720)), "12m");
        assert_eq!(format_elapsed_compact(Duration::from_secs(3900)), "1h05m");
    }

    #[test]
    fn summary_line_formats_boost_and_afk_options_and_fallbacks() {
        let boost = GameModeStatus {
            mode: ActiveMode::GameBoost,
            power_label: Some("Best Perf".to_string()),
            timer_1ms: true,
            keep_awake: true,
            self_eco: true,
            throttled_count: 6,
            trimmed_count: 7,
            poll_interval_secs: MONITOR_POLL_ECO_SECS,
            ..Default::default()
        };
        assert_eq!(
            boost.summary_line(),
            "Power: Best Perf | 1ms Timer + Awake | BG Throttled: 6 | RAM Trimmed: 7 | Eco 3s"
        );

        let boost_timer_only = GameModeStatus {
            mode: ActiveMode::GameBoost,
            timer_1ms: true,
            ..Default::default()
        };
        assert_eq!(boost_timer_only.summary_line(), "1ms Timer");

        let boost_awake_only = GameModeStatus {
            mode: ActiveMode::GameBoost,
            keep_awake: true,
            ..Default::default()
        };
        assert_eq!(boost_awake_only.summary_line(), "Keep Awake");

        let boost_minimal = GameModeStatus {
            mode: ActiveMode::GameBoost,
            ..Default::default()
        };
        assert_eq!(boost_minimal.summary_line(), "Boost active");

        let afk = GameModeStatus {
            mode: ActiveMode::Afk,
            power_label: Some("Efficiency".to_string()),
            cpu_cap_percent: Some(60),
            game_minimized: true,
            throttled_count: 4,
            trimmed_count: 5,
            keep_online_only: true,
            display_off_scheduled: true,
            poll_interval_secs: MONITOR_POLL_AFK_SECS,
            ..Default::default()
        };
        assert_eq!(
            afk.summary_line(),
            "Power: Efficiency | CPU Cap: 60% | Game Minimized | BG Throttled: 4 | RAM Trimmed: 5 | Online | Screen Off | Ultra Eco 5s"
        );

        let afk_minimal = GameModeStatus {
            mode: ActiveMode::Afk,
            ..Default::default()
        };
        assert_eq!(afk_minimal.summary_line(), "AFK active");
    }

    #[test]
    fn controller_mutual_exclusion_poll_interval_and_drop_restore() {
        let poll_secs = Arc::new(AtomicU64::new(MONITOR_POLL_NORMAL_SECS));
        let boost_settings = all_off_boost_settings();
        let afk_settings = all_off_afk_settings();

        {
            let mut controller = GameModeController::new(Arc::clone(&poll_secs));
            assert!(!controller.is_active());
            assert_eq!(poll_secs.load(Ordering::Relaxed), MONITOR_POLL_NORMAL_SECS);

            // Normal -> GameBoost
            assert!(controller.toggle(&boost_settings));
            assert!(controller.is_boost_active());
            assert!(!controller.is_afk_active());
            assert_eq!(poll_secs.load(Ordering::Relaxed), MONITOR_POLL_ECO_SECS);

            // GameBoost -> AFK (mutual exclusion)
            assert!(controller.toggle_afk(&afk_settings, &[]));
            assert!(controller.is_afk_active());
            assert!(!controller.is_boost_active());
            assert!(controller.afk_elapsed().is_some());
            assert_eq!(poll_secs.load(Ordering::Relaxed), MONITOR_POLL_AFK_SECS);

            // AFK -> GameBoost (mutual exclusion)
            assert!(controller.toggle(&boost_settings));
            assert!(controller.is_boost_active());
            assert!(controller.afk_elapsed().is_none());
            assert_eq!(poll_secs.load(Ordering::Relaxed), MONITOR_POLL_ECO_SECS);

            // GameBoost -> AFK -> Drop must restore to 1s normal polling.
            assert!(controller.toggle_afk(&afk_settings, &[]));
            assert_eq!(poll_secs.load(Ordering::Relaxed), MONITOR_POLL_AFK_SECS);
        }

        assert_eq!(poll_secs.load(Ordering::Relaxed), MONITOR_POLL_NORMAL_SECS);
    }

    #[test]
    fn reapply_afk_preserves_elapsed_timer_and_updates_poll_interval() {
        let poll_secs = Arc::new(AtomicU64::new(MONITOR_POLL_NORMAL_SECS));
        let mut afk = all_off_afk_settings();
        let mut controller = GameModeController::new(Arc::clone(&poll_secs));

        controller.activate_afk(&afk, &[]);
        let original_started = controller.afk_started_at.expect("AFK start time set");
        assert_eq!(poll_secs.load(Ordering::Relaxed), MONITOR_POLL_AFK_SECS);

        afk.ultra_eco_monitor = false;
        controller.reapply_afk(&afk, &[]);
        assert_eq!(controller.afk_started_at, Some(original_started));
        assert_eq!(poll_secs.load(Ordering::Relaxed), MONITOR_POLL_NORMAL_SECS);
    }
}
