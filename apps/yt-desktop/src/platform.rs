use std::path::Path;
use std::process::Command;

use eframe::egui;
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem};
use tray_icon::{Icon as TrayIconImage, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

#[cfg(target_os = "windows")]
mod win32_titlebar {
    use std::ffi::c_void;

    const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
    const DWMWA_USE_IMMERSIVE_DARK_MODE_BEFORE_20H1: u32 = 19;

    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: isize,
            dw_attribute: u32,
            pv_attribute: *const c_void,
            cb_attribute: u32,
        ) -> i32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn ShowWindow(hwnd: isize, n_cmd_show: i32) -> i32;
        fn BringWindowToTop(hwnd: isize) -> i32;
        fn SetForegroundWindow(hwnd: isize) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn GetProcessHeap() -> isize;
        fn HeapCompact(h_heap: isize, dw_flags: u32) -> usize;
        fn SetProcessWorkingSetSize(
            h_process: isize,
            dw_minimum_working_set_size: usize,
            dw_maximum_working_set_size: usize,
        ) -> i32;
    }

    pub fn compact_heap() {
        unsafe {
            let heap = GetProcessHeap();
            if heap != 0 {
                let _ = HeapCompact(heap, 0);
            }
        }
    }

    pub fn trim_working_set() {
        unsafe {
            let proc = GetCurrentProcess();
            if proc != 0 {
                let _ = SetProcessWorkingSetSize(proc, usize::MAX, usize::MAX);
            }
        }
    }

    pub fn bring_to_front(hwnd: isize) {
        if hwnd == 0 {
            return;
        }
        unsafe {
            let _ = ShowWindow(hwnd, 5);
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
        }
    }

    pub fn apply(hwnd: isize, is_light: bool) {
        if hwnd == 0 {
            return;
        }
        let dark_mode: i32 = i32::from(!is_light);
        let size = size_of::<i32>() as u32;
        unsafe {
            let hr = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&raw const dark_mode).cast::<c_void>(),
                size,
            );
            if hr != 0 {
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_USE_IMMERSIVE_DARK_MODE_BEFORE_20H1,
                    (&raw const dark_mode).cast::<c_void>(),
                    size,
                );
            }
        }
    }
}

pub fn extract_win32_hwnd(cc: &eframe::CreationContext<'_>) -> Option<isize> {
    #[cfg(target_os = "windows")]
    {
        let raw: u64 = cc.winit_window()?.id().into();
        let hwnd = raw as isize;
        (hwnd != 0).then_some(hwnd)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = cc;
        None
    }
}

pub fn apply_win32_titlebar_theme(hwnd: isize, is_light: bool) {
    #[cfg(target_os = "windows")]
    {
        win32_titlebar::apply(hwnd, is_light);
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (hwnd, is_light);
    }
}

pub fn trim_heap_memory() {
    #[cfg(target_os = "windows")]
    {
        win32_titlebar::compact_heap();
    }
}

pub fn trim_process_memory() {
    trim_heap_memory();
    #[cfg(target_os = "windows")]
    {
        win32_titlebar::trim_working_set();
    }
}

pub fn apply_window_theme(cc: &eframe::CreationContext<'_>, is_light: bool) {
    let sys_theme = if is_light {
        egui::SystemTheme::Light
    } else {
        egui::SystemTheme::Dark
    };
    cc.egui_ctx
        .send_viewport_cmd(egui::ViewportCommand::SetTheme(sys_theme));

    if let Some(hwnd) = extract_win32_hwnd(cc) {
        apply_win32_titlebar_theme(hwnd, is_light);
        #[cfg(target_os = "windows")]
        win32_titlebar::bring_to_front(hwnd);
    }
}

pub fn open_external_url(url: &str) {
    let trimmed = url.trim();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        tracing::warn!(url = %trimmed, "refused to open non-http(s) external URL");
        return;
    }
    if let Err(err) = open::that_detached(trimmed) {
        tracing::warn!(url = %trimmed, error = %err, "failed to open external URL");
    }
}

pub fn open_path_in_file_manager(path: &Path) {
    let spawned = {
        #[cfg(target_os = "windows")]
        {
            Command::new("explorer").arg(path).spawn()
        }
        #[cfg(target_os = "macos")]
        {
            Command::new("open").arg(path).spawn()
        }
        #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
        {
            Command::new("xdg-open").arg(path).spawn()
        }
    };

    if let Err(err) = spawned {
        tracing::debug!(
            path = %path.display(),
            error = %err,
            "platform file manager command failed; falling back to default opener"
        );
        if let Err(fallback_err) = open::that_detached(path) {
            tracing::warn!(
                path = %path.display(),
                error = %fallback_err,
                "failed to open path in file manager"
            );
        }
    }
}

pub fn persist_window_geometry(
    store: &yt_store::Store,
    maximized: bool,
    size: Option<(u32, u32)>,
    pos: Option<(i32, i32)>,
) {
    let _ = store.update_settings(|st| {
        st.window_maximized = maximized;
        if !maximized {
            if let Some((w, h)) = size
                && w > 0
                && h > 0
            {
                st.window_width = w.clamp(640, 7680);
                st.window_height = h.clamp(480, 4320);
            }
            if let Some((x, y)) = pos
                && (-2000..=10000).contains(&x)
                && (-2000..=10000).contains(&y)
            {
                st.window_x = Some(x);
                st.window_y = Some(y);
            }
        }
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    Show,
    Quit,
}

pub struct DesktopTray {
    _tray: TrayIcon,
    show_id: MenuId,
    quit_id: MenuId,
}

impl DesktopTray {
    pub fn create(
        icon_rgba: Vec<u8>,
        size: u32,
        show_label: &str,
        quit_label: &str,
    ) -> Option<Self> {
        let icon = match TrayIconImage::from_rgba(icon_rgba, size, size) {
            Ok(icon) => icon,
            Err(err) => {
                tracing::warn!(error = %err, "failed to create system tray icon image");
                return None;
            }
        };

        let menu = Menu::new();
        let show_item = MenuItem::new(show_label, true, None);
        let quit_item = MenuItem::new(quit_label, true, None);
        if let Err(err) = menu.append_items(&[&show_item, &quit_item]) {
            tracing::warn!(error = %err, "failed to build system tray menu");
            return None;
        }

        let show_id = show_item.id().clone();
        let quit_id = quit_item.id().clone();

        let tray = match TrayIconBuilder::new()
            .with_tooltip("YouTubeRust")
            .with_icon(icon)
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .build()
        {
            Ok(tray) => tray,
            Err(err) => {
                tracing::warn!(error = %err, "failed to initialize system tray icon");
                return None;
            }
        };

        Some(Self {
            _tray: tray,
            show_id,
            quit_id,
        })
    }

    pub fn poll_action(&self) -> Option<TrayAction> {
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            if event.id() == &self.show_id {
                return Some(TrayAction::Show);
            }
            if event.id() == &self.quit_id {
                return Some(TrayAction::Quit);
            }
        }

        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            if matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } | TrayIconEvent::DoubleClick {
                    button: MouseButton::Left,
                    ..
                }
            ) {
                return Some(TrayAction::Show);
            }
        }

        None
    }
}
