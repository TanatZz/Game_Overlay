use std::sync::atomic::{AtomicIsize, AtomicU8, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;

use eframe::egui;

pub const TRAY_FLAG_VISIBLE: u8 = 1 << 0;
pub const TRAY_FLAG_LOCKED: u8 = 1 << 1;
pub const TRAY_FLAG_MINI: u8 = 1 << 2;
pub const TRAY_FLAG_BOOST: u8 = 1 << 3;
pub const TRAY_FLAG_AFK: u8 = 1 << 4;

/// Actions sent from the native system tray thread into the UI thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    ToggleVisible,
    ShowAndUnlock,
    ToggleLock,
    ToggleMini,
    ToggleGameMode,
    ToggleAfkMode,
    Exit,
}

/// Builds a concise tooltip (`<= 127` UTF-16 code units for `NOTIFYICONDATAW.szTip`).
pub fn build_tooltip_text(flags: u8) -> String {
    let mut text = String::from("Game Overlay");
    if (flags & TRAY_FLAG_BOOST) != 0 {
        text.push_str(" [BOOST]");
    } else if (flags & TRAY_FLAG_AFK) != 0 {
        text.push_str(" [AFK]");
    }

    if (flags & TRAY_FLAG_VISIBLE) == 0 {
        text.push_str(" (Hidden)");
    } else if (flags & TRAY_FLAG_LOCKED) != 0 {
        text.push_str(" (Locked)");
    }

    text
}

/// Generates a crisp `32x32` BGRA tray icon (dark rounded square, cyan ring, emerald center dot).
pub fn build_tray_icon_bgra() -> Vec<u8> {
    const SIZE: usize = 32;
    let mut pixels = vec![0u8; SIZE * SIZE * 4];
    let center = 15.5f32;

    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();

            // Rounded-square clip to keep outer corners transparent.
            let ax = dx.abs();
            let ay = dy.abs();
            let corner_x = (ax - 9.0).max(0.0);
            let corner_y = (ay - 9.0).max(0.0);
            let round_dist = (corner_x * corner_x + corner_y * corner_y).sqrt();
            let in_badge = ax <= 15.0 && ay <= 15.0 && round_dist <= 6.0;

            if !in_badge {
                continue;
            }

            let (r, g, b, a) = if dist <= 3.1 {
                // Emerald center dot
                (100, 240, 150, 255)
            } else if (7.2..=10.2).contains(&dist) {
                // Bright cyan crosshair ring
                (80, 210, 255, 255)
            } else if ((ax <= 1.2 && (4.2..=12.0).contains(&ay))
                || (ay <= 1.2 && (4.2..=12.0).contains(&ax)))
                && dist >= 4.4
            {
                // Subtle crosshair ticks
                (80, 210, 255, 220)
            } else {
                // Dark slate background
                (18, 22, 30, 255)
            };

            let idx = (y * SIZE + x) * 4;
            pixels[idx] = b;
            pixels[idx + 1] = g;
            pixels[idx + 2] = r;
            pixels[idx + 3] = a;
        }
    }

    pixels
}

/// Manages a native Windows System Tray icon on a dedicated message-loop thread
/// so popup menus never block the `egui` UI thread.
pub struct TrayController {
    state_flags: Arc<AtomicU8>,
    window_hwnd: Arc<AtomicIsize>,
    join_handle: Option<thread::JoinHandle<()>>,
}

impl TrayController {
    pub fn spawn(
        action_tx: mpsc::Sender<TrayAction>,
        egui_ctx: egui::Context,
        initial_flags: u8,
    ) -> Self {
        let state_flags = Arc::new(AtomicU8::new(initial_flags));
        let window_hwnd = Arc::new(AtomicIsize::new(0));

        let thread_flags = Arc::clone(&state_flags);
        let thread_hwnd = Arc::clone(&window_hwnd);

        let join_handle = thread::Builder::new()
            .name("tray-icon".to_owned())
            .spawn(move || {
                platform::run_tray_loop(action_tx, egui_ctx, thread_flags, thread_hwnd);
            })
            .ok();

        Self {
            state_flags,
            window_hwnd,
            join_handle,
        }
    }

    /// Updates tray menu checkmarks and tooltip when overlay state changes.
    pub fn update_state(&self, flags: u8) {
        let prev = self.state_flags.swap(flags, Ordering::Relaxed);
        if prev != flags {
            platform::notify_tooltip_update(&self.window_hwnd);
        }
    }

    /// Cleanly destroys the tray icon (`NIM_DELETE`) and joins the background thread.
    pub fn shutdown(&mut self) {
        platform::request_tray_close(&self.window_hwnd);
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for TrayController {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Forces `WS_EX_TOOLWINDOW` and removes `WS_EX_APPWINDOW` on the overlay HWND
/// so it stays hidden from both the Windows Taskbar and `Alt+Tab` across Show/Hide cycles.
pub fn ensure_overlay_hidden_from_taskbar() {
    platform::ensure_overlay_hidden_from_taskbar();
}

#[cfg(windows)]
mod platform {
    use std::mem::size_of;
    use std::ptr;
    use std::sync::atomic::{AtomicIsize, AtomicU8, Ordering};
    use std::sync::{mpsc, Arc};

    use eframe::egui;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject, HBITMAP};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
        NOTIFYICONDATAW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
        DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, EnumWindows, GetCursorPos,
        GetMessageW, GetWindowLongPtrW, GetWindowLongW, GetWindowTextW, GetWindowThreadProcessId,
        PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SetForegroundWindow,
        SetWindowLongPtrW, SetWindowLongW, SetWindowPos, TrackPopupMenu, TranslateMessage,
        GWLP_USERDATA, GWL_EXSTYLE, HICON, HMENU, ICONINFO, MF_CHECKED, MF_SEPARATOR, MF_STRING,
        MF_UNCHECKED, MSG, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
        TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_CLOSE, WM_CONTEXTMENU, WM_DESTROY,
        WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WM_USER, WNDCLASSW, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
    };

    use super::{
        build_tooltip_text, build_tray_icon_bgra, TrayAction, TRAY_FLAG_AFK, TRAY_FLAG_BOOST,
        TRAY_FLAG_LOCKED, TRAY_FLAG_MINI, TRAY_FLAG_VISIBLE,
    };

    const TRAY_ICON_ID: u32 = 1;
    const WM_TRAY_CALLBACK: u32 = WM_USER + 1;
    const WM_TRAY_UPDATE_TIP: u32 = WM_USER + 2;

    const CMD_TOGGLE_VISIBLE: usize = 1001;
    const CMD_SHOW_UNLOCK: usize = 1002;
    const CMD_TOGGLE_LOCK: usize = 1003;
    const CMD_TOGGLE_MINI: usize = 1004;
    const CMD_TOGGLE_BOOST: usize = 1005;
    const CMD_TOGGLE_AFK: usize = 1006;
    const CMD_EXIT: usize = 1099;

    struct TrayWindowData {
        action_tx: mpsc::Sender<TrayAction>,
        egui_ctx: egui::Context,
        state_flags: Arc<AtomicU8>,
        window_hwnd: Arc<AtomicIsize>,
        hicon: HICON,
        taskbar_created_msg: u32,
    }

    fn to_wide_null(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn copy_wide_trunc(dst: &mut [u16], text: &str) {
        dst.fill(0);
        let max_chars = dst.len().saturating_sub(1);
        for (i, ch) in text.encode_utf16().take(max_chars).enumerate() {
            dst[i] = ch;
        }
    }

    fn create_tray_hicon() -> HICON {
        let pixels = build_tray_icon_bgra();
        let mask_bytes = [0u8; 32 * 4];

        let color_bmp: HBITMAP = unsafe { CreateBitmap(32, 32, 1, 32, pixels.as_ptr().cast()) };
        let mask_bmp: HBITMAP = unsafe { CreateBitmap(32, 32, 1, 1, mask_bytes.as_ptr().cast()) };

        let hicon = if !color_bmp.is_null() && !mask_bmp.is_null() {
            let icon_info = ICONINFO {
                fIcon: 1,
                xHotspot: 0,
                yHotspot: 0,
                hbmMask: mask_bmp,
                hbmColor: color_bmp,
            };
            unsafe { CreateIconIndirect(&icon_info) }
        } else {
            ptr::null_mut()
        };

        if !color_bmp.is_null() {
            unsafe {
                DeleteObject(color_bmp);
            }
        }
        if !mask_bmp.is_null() {
            unsafe {
                DeleteObject(mask_bmp);
            }
        }

        hicon
    }

    fn build_nid(hwnd: HWND, hicon: HICON, flags: u8, uflags: u32) -> NOTIFYICONDATAW {
        let mut nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_ID,
            uFlags: uflags,
            uCallbackMessage: WM_TRAY_CALLBACK,
            hIcon: hicon,
            ..Default::default()
        };
        if (uflags & NIF_TIP) != 0 {
            copy_wide_trunc(&mut nid.szTip, &build_tooltip_text(flags));
        }
        nid
    }

    fn append_item(menu: HMENU, id: usize, label: &str, checked: Option<bool>) {
        let wide = to_wide_null(label);
        let mut flags = MF_STRING;
        if let Some(is_checked) = checked {
            flags |= if is_checked { MF_CHECKED } else { MF_UNCHECKED };
        }
        unsafe {
            AppendMenuW(menu, flags, id, wide.as_ptr());
        }
    }

    fn show_context_menu(hwnd: HWND, data: &TrayWindowData) {
        let menu = unsafe { CreatePopupMenu() };
        if menu.is_null() {
            return;
        }

        let flags = data.state_flags.load(Ordering::Relaxed);
        let visible = (flags & TRAY_FLAG_VISIBLE) != 0;
        let locked = (flags & TRAY_FLAG_LOCKED) != 0;
        let mini = (flags & TRAY_FLAG_MINI) != 0;
        let boost = (flags & TRAY_FLAG_BOOST) != 0;
        let afk = (flags & TRAY_FLAG_AFK) != 0;

        let vis_label = if visible {
            "ซ่อนหน้าต่าง Overlay"
        } else {
            "แสดงหน้าต่าง Overlay"
        };
        append_item(menu, CMD_TOGGLE_VISIBLE, vis_label, None);
        append_item(menu, CMD_SHOW_UNLOCK, "เปิดโหมดแก้ไข (Unlock)", None);
        unsafe {
            AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
        }
        append_item(menu, CMD_TOGGLE_LOCK, "ล็อกคลิกทะลุ (Alt+O)", Some(locked));
        append_item(menu, CMD_TOGGLE_MINI, "โหมดย่อ Mini (Alt+M)", Some(mini));
        unsafe {
            AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
        }
        append_item(
            menu,
            CMD_TOGGLE_BOOST,
            "โหมดเล่นเกม Boost (Alt+G)",
            Some(boost),
        );
        append_item(
            menu,
            CMD_TOGGLE_AFK,
            "โหมด AFK ประหยัดไฟ (Alt+A)",
            Some(afk),
        );
        unsafe {
            AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
        }
        append_item(menu, CMD_EXIT, "ออกจากโปรแกรม (Exit)", None);

        let mut pt = POINT { x: 0, y: 0 };
        unsafe {
            GetCursorPos(&mut pt);
            SetForegroundWindow(hwnd);
        }

        let cmd = unsafe {
            TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                pt.x,
                pt.y,
                0,
                hwnd,
                ptr::null(),
            )
        } as usize;

        unsafe {
            PostMessageW(hwnd, WM_NULL, 0, 0);
            DestroyMenu(menu);
        }

        let action = match cmd {
            CMD_TOGGLE_VISIBLE => Some(TrayAction::ToggleVisible),
            CMD_SHOW_UNLOCK => Some(TrayAction::ShowAndUnlock),
            CMD_TOGGLE_LOCK => Some(TrayAction::ToggleLock),
            CMD_TOGGLE_MINI => Some(TrayAction::ToggleMini),
            CMD_TOGGLE_BOOST => Some(TrayAction::ToggleGameMode),
            CMD_TOGGLE_AFK => Some(TrayAction::ToggleAfkMode),
            CMD_EXIT => Some(TrayAction::Exit),
            _ => None,
        };

        if let Some(action) = action {
            let _ = data.action_tx.send(action);
            data.egui_ctx.request_repaint();
        }
    }

    unsafe extern "system" fn tray_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const TrayWindowData;
        if !ptr.is_null() {
            let data = &*ptr;

            if data.taskbar_created_msg != 0 && msg == data.taskbar_created_msg {
                let flags = data.state_flags.load(Ordering::Relaxed);
                let nid = build_nid(hwnd, data.hicon, flags, NIF_MESSAGE | NIF_ICON | NIF_TIP);
                Shell_NotifyIconW(NIM_ADD, &nid);
                return 0;
            }

            match msg {
                WM_TRAY_UPDATE_TIP => {
                    let flags = data.state_flags.load(Ordering::Relaxed);
                    let nid = build_nid(hwnd, data.hicon, flags, NIF_TIP);
                    Shell_NotifyIconW(NIM_MODIFY, &nid);
                    return 0;
                }
                WM_TRAY_CALLBACK => {
                    let event = (lparam as u32) & 0xFFFF;
                    if event == WM_LBUTTONUP {
                        let _ = data.action_tx.send(TrayAction::ToggleVisible);
                        data.egui_ctx.request_repaint();
                    } else if event == WM_RBUTTONUP || event == WM_CONTEXTMENU {
                        show_context_menu(hwnd, data);
                    }
                    return 0;
                }
                WM_CLOSE => {
                    DestroyWindow(hwnd);
                    return 0;
                }
                WM_DESTROY => {
                    let nid = build_nid(hwnd, data.hicon, 0, 0);
                    Shell_NotifyIconW(NIM_DELETE, &nid);
                    if !data.hicon.is_null() {
                        DestroyIcon(data.hicon);
                    }
                    data.window_hwnd.store(0, Ordering::Relaxed);
                    PostQuitMessage(0);
                    return 0;
                }
                _ => {}
            }
        }

        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    pub(super) fn run_tray_loop(
        action_tx: mpsc::Sender<TrayAction>,
        egui_ctx: egui::Context,
        state_flags: Arc<AtomicU8>,
        window_hwnd: Arc<AtomicIsize>,
    ) {
        let class_name = to_wide_null("GameOverlayTrayWindowClass");
        let window_name = to_wide_null("GameOverlayTrayHiddenWindow");
        let hinstance = unsafe { GetModuleHandleW(ptr::null()) };

        let wc = WNDCLASSW {
            lpfnWndProc: Some(tray_wnd_proc),
            hInstance: hinstance,
            lpszClassName: class_name.as_ptr(),
            ..Default::default()
        };
        unsafe {
            RegisterClassW(&wc);
        }

        // Top-level hidden window (not HWND_MESSAGE) so we receive `TaskbarCreated` broadcasts.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class_name.as_ptr(),
                window_name.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                hinstance,
                ptr::null(),
            )
        };

        if hwnd.is_null() {
            return;
        }

        let hicon = create_tray_hicon();
        let taskbar_created_name = to_wide_null("TaskbarCreated");
        let taskbar_created_msg = unsafe { RegisterWindowMessageW(taskbar_created_name.as_ptr()) };

        let boxed = Box::new(TrayWindowData {
            action_tx,
            egui_ctx,
            state_flags: Arc::clone(&state_flags),
            window_hwnd: Arc::clone(&window_hwnd),
            hicon,
            taskbar_created_msg,
        });
        let raw_data = Box::into_raw(boxed);

        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw_data as isize);
        }
        window_hwnd.store(hwnd as isize, Ordering::Relaxed);

        let initial_flags = state_flags.load(Ordering::Relaxed);
        let nid = build_nid(hwnd, hicon, initial_flags, NIF_MESSAGE | NIF_ICON | NIF_TIP);
        unsafe {
            Shell_NotifyIconW(NIM_ADD, &nid);
        }

        let mut msg = MSG::default();
        while unsafe { GetMessageW(&mut msg, ptr::null_mut(), 0, 0) } > 0 {
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(raw_data));
        }
    }

    pub(super) fn notify_tooltip_update(window_hwnd: &AtomicIsize) {
        let raw = window_hwnd.load(Ordering::Relaxed);
        if raw != 0 {
            unsafe {
                PostMessageW(raw as HWND, WM_TRAY_UPDATE_TIP, 0, 0);
            }
        }
    }

    pub(super) fn request_tray_close(window_hwnd: &AtomicIsize) {
        let raw = window_hwnd.load(Ordering::Relaxed);
        if raw != 0 {
            unsafe {
                PostMessageW(raw as HWND, WM_CLOSE, 0, 0);
            }
        }
    }

    struct FindOverlayCtx {
        target_pid: u32,
        found_hwnd: HWND,
    }

    static CACHED_OVERLAY_HWND: AtomicIsize = AtomicIsize::new(0);

    unsafe extern "system" fn enum_find_overlay(hwnd: HWND, lparam: LPARAM) -> i32 {
        let ctx = &mut *(lparam as *mut FindOverlayCtx);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid != ctx.target_pid {
            return 1;
        }
        let mut buf = [0u16; 64];
        let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        if len > 0 && String::from_utf16_lossy(&buf[..len as usize]) == "Game Overlay" {
            ctx.found_hwnd = hwnd;
            return 0;
        }
        1
    }

    fn find_overlay_hwnd() -> HWND {
        let current_pid = unsafe { GetCurrentProcessId() };
        let cached = CACHED_OVERLAY_HWND.load(Ordering::Relaxed) as HWND;
        if !cached.is_null() {
            let mut pid = 0u32;
            unsafe {
                GetWindowThreadProcessId(cached, &mut pid);
            }
            if pid == current_pid {
                return cached;
            }
        }

        // Use EnumWindows instead of FindWindowW because FindWindowW skips winit windows
        // with custom extended styles on Windows 11.
        let mut ctx = FindOverlayCtx {
            target_pid: current_pid,
            found_hwnd: ptr::null_mut(),
        };
        unsafe {
            EnumWindows(
                Some(enum_find_overlay),
                (&mut ctx as *mut FindOverlayCtx) as LPARAM,
            );
        }
        if !ctx.found_hwnd.is_null() {
            CACHED_OVERLAY_HWND.store(ctx.found_hwnd as isize, Ordering::Relaxed);
        }
        ctx.found_hwnd
    }

    pub(super) fn ensure_overlay_hidden_from_taskbar() {
        let hwnd = find_overlay_hwnd();
        if hwnd.is_null() {
            return;
        }

        let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
        let updated = (ex_style | WS_EX_TOOLWINDOW) & !WS_EX_APPWINDOW;
        if updated != ex_style {
            unsafe {
                SetWindowLongW(hwnd, GWL_EXSTYLE, updated as i32);
                SetWindowPos(
                    hwnd,
                    ptr::null_mut(),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );
            }
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use std::sync::atomic::{AtomicIsize, AtomicU8};
    use std::sync::{mpsc, Arc};

    use eframe::egui;

    use super::TrayAction;

    pub(super) fn run_tray_loop(
        _action_tx: mpsc::Sender<TrayAction>,
        _egui_ctx: egui::Context,
        _state_flags: Arc<AtomicU8>,
        _window_hwnd: Arc<AtomicIsize>,
    ) {
    }

    pub(super) fn notify_tooltip_update(_window_hwnd: &AtomicIsize) {}

    pub(super) fn request_tray_close(_window_hwnd: &AtomicIsize) {}

    pub(super) fn ensure_overlay_hidden_from_taskbar() {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tooltip_reflects_visibility_lock_and_modes() {
        assert_eq!(build_tooltip_text(TRAY_FLAG_VISIBLE), "Game Overlay");
        assert_eq!(
            build_tooltip_text(TRAY_FLAG_VISIBLE | TRAY_FLAG_LOCKED),
            "Game Overlay (Locked)"
        );
        assert_eq!(
            build_tooltip_text(TRAY_FLAG_VISIBLE | TRAY_FLAG_BOOST | TRAY_FLAG_LOCKED),
            "Game Overlay [BOOST] (Locked)"
        );
        assert_eq!(
            build_tooltip_text(TRAY_FLAG_AFK),
            "Game Overlay [AFK] (Hidden)"
        );
        assert!(build_tooltip_text(0xFF).encode_utf16().count() <= 127);
    }

    #[test]
    fn tray_icon_bgra_has_valid_size_and_alpha() {
        let pixels = build_tray_icon_bgra();
        assert_eq!(pixels.len(), 32 * 32 * 4);
        // Outer corner (0, 0) must be transparent.
        assert_eq!(pixels[3], 0);
        // Center pixel (16, 16) must be opaque emerald.
        let center_idx = (16 * 32 + 16) * 4;
        assert_eq!(pixels[center_idx + 3], 255);
    }
}
