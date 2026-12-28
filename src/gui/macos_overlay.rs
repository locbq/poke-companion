//! Cross-platform monitor bounds & native overlay window integration (macOS AppKit + Windows DWM).
//!
//! - On macOS: ensures the Floating Pet, Hover Card, Context Menu, and Evolution Ceremony float
//!   cleanly over ALL Spaces (including native Full-Screen apps), allows Trainer Hub to open over
//!   the active Space, and queries `NSScreen::screens` so multi-monitor setups (including negative
//!   X/Y coordinates on left/top or vertical secondary displays) position popups on the pet's exact screen.
//! - On Windows: queries `MonitorFromPoint` + `GetMonitorInfoW` for exact multi-monitor work areas,
//!   and enables DWM per-pixel alpha compositing on secondary overlay viewports (`Poke Menu`,
//!   `Partner Stats`, `Pet Speech`, `Evolution Ceremony`) where `glutin_winit::finalize_window`
//!   strips `with_transparent(true)` on WGL configs.

use eframe::egui::{Pos2, Rect, Vec2};

/// Visibility signature across all 6 GUI viewports:
/// `(pet_visible, show_hover, show_speech, context_menu_open, has_ceremony, hub_open)`.
pub type OverlayVisibilitySig = (bool, bool, bool, bool, bool, bool);

/// Updates `last_sig` and `countdown` on viewport visibility transitions or Hub-focus requests,
/// returning `true` iff `OverlaySync::sync` should enumerate/restyle OS windows on this frame.
pub fn should_sync_overlay(
    last_sig: &mut OverlayVisibilitySig,
    countdown: &mut u8,
    sig: OverlayVisibilitySig,
    bring_hub: bool,
) -> bool {
    if sig != *last_sig {
        *last_sig = sig;
        *countdown = 2;
    } else if bring_hub {
        *countdown = (*countdown).max(2);
    }
    if *countdown > 0 || bring_hub {
        *countdown = countdown.saturating_sub(1);
        true
    } else {
        false
    }
}

/// Returns `true` for borderless floating overlay viewports that require OS-level
/// per-pixel alpha compositing (excluding the decorated opaque Trainer Hub window).
pub fn is_transparent_overlay_title(title: &str) -> bool {
    matches!(
        title,
        "Poke Companion"
            | "Partner Stats"
            | "Pet Speech"
            | "Poke Menu"
            | "Evolution Ceremony"
    )
}

/// Ensures a newly spawned transparent overlay viewport has OS-level per-pixel alpha
/// compositing enabled before its first frame presents (needed on Windows where
/// `glutin_winit::finalize_window` strips `with_transparent(true)` on secondary WGL viewports).
pub fn ensure_overlay_transparency(title: &str) {
    imp::ensure_overlay_transparency(title);
}

/// Converts a Cocoa bottom-left-origin screen rectangle into top-left-origin `egui`/`winit`
/// global desktop coordinates given the primary screen height `primary_h`.
pub fn cocoa_rect_to_egui_rect(
    primary_h: f32,
    origin_x: f32,
    origin_y: f32,
    width: f32,
    height: f32,
) -> Rect {
    let min_x = origin_x;
    let max_x = origin_x + width;
    let min_y = primary_h - (origin_y + height);
    let max_y = primary_h - origin_y;
    Rect::from_min_max(Pos2::new(min_x, min_y), Pos2::new(max_x, max_y))
}

/// Converts a logical `egui`/`winit` desktop point into physical Windows screen pixels.
pub fn win_logical_point_to_physical(point: Pos2, scale: f32) -> (i32, i32) {
    let s = if scale.is_finite() && scale > 0.0 {
        scale.max(0.5)
    } else {
        1.0
    };
    ((point.x * s).round() as i32, (point.y * s).round() as i32)
}

/// Converts a physical Windows monitor work-area rectangle (`RECT`) into logical `egui`/`winit`
/// desktop coordinates given the monitor's scale factor (`dpi / 96.0`).
pub fn win_physical_rect_to_logical(
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    scale: f32,
) -> Rect {
    let s = if scale.is_finite() && scale > 0.0 {
        scale.max(0.5)
    } else {
        1.0
    };
    Rect::from_min_max(
        Pos2::new(left as f32 / s, top as f32 / s),
        Pos2::new(right as f32 / s, bottom as f32 / s),
    )
}

/// Returns the usable work-area rectangle (in `egui`/`winit` logical global coordinates) of the
/// monitor currently containing `point`, supporting arbitrary multi-monitor arrangements (including
/// negative X/Y secondary displays, portrait monitors, and Windows HiDPI scaling).
pub fn screen_bounds_for_point(
    point: Pos2,
    pixels_per_point: f32,
    fallback_size: Vec2,
) -> Rect {
    if let Some(r) = imp::screen_bounds_for_point(point, pixels_per_point) {
        return r;
    }
    Rect::from_min_size(Pos2::ZERO, fallback_size)
}

#[cfg(target_os = "macos")]
mod imp {
    use super::cocoa_rect_to_egui_rect;
    use eframe::egui::{Pos2, Rect};
    use objc2::MainThreadMarker;
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSPopUpMenuWindowLevel, NSScreen, NSWindow,
        NSWindowCollectionBehavior,
    };
    use std::collections::HashSet;

    pub fn screen_bounds_for_point(point: Pos2, _pixels_per_point: f32) -> Option<Rect> {
        let mtm = MainThreadMarker::new()?;
        let screens = NSScreen::screens(mtm);
        if screens.is_empty() {
            return None;
        }
        let primary_h = screens.objectAtIndex(0).frame().size.height as f32;
        let mut best: Option<(f32, Rect)> = None;

        for i in 0..screens.len() {
            let screen = screens.objectAtIndex(i);
            let f = screen.frame();
            let full = cocoa_rect_to_egui_rect(
                primary_h,
                f.origin.x as f32,
                f.origin.y as f32,
                f.size.width as f32,
                f.size.height as f32,
            );
            let vf = screen.visibleFrame();
            let visible = cocoa_rect_to_egui_rect(
                primary_h,
                vf.origin.x as f32,
                vf.origin.y as f32,
                vf.size.width as f32,
                vf.size.height as f32,
            );
            if full.contains(point) {
                return Some(visible);
            }
            // Fallback: pick nearest monitor by squared distance if point is slightly across seam
            let clamped = full.clamp(point);
            let dist2 = (clamped - point).length_sq();
            if best.is_none_or(|(bd, _)| dist2 < bd) {
                best = Some((dist2, visible));
            }
        }
        best.map(|(_, r)| r)
    }

    pub fn ensure_overlay_transparency(_title: &str) {}

    #[derive(Default)]
    pub struct OverlaySync {
        bound_visible: HashSet<usize>,
    }

    impl OverlaySync {
        pub fn new() -> Self {
            Self::default()
        }

        pub fn sync(&mut self, bring_hub_front: bool) -> bool {
            let Some(mtm) = MainThreadMarker::new() else {
                return !bring_hub_front;
            };
            let app = NSApplication::sharedApplication(mtm);
            let mut focused_hub = !bring_hub_front;

            if app.activationPolicy() != NSApplicationActivationPolicy::Accessory {
                app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
            }

            let windows = app.windows();
            let mut live_visible_ptrs = HashSet::with_capacity(windows.len());

            for i in 0..windows.len() {
                let win = windows.objectAtIndex(i);
                let title = win.title().to_string();

                let is_hub = title == "Poke Companion — Trainer Hub";
                let overlay_level = match title.as_str() {
                    "Poke Companion" => Some(NSPopUpMenuWindowLevel - 2),
                    "Partner Stats" | "Pet Speech" => Some(NSPopUpMenuWindowLevel - 1),
                    "Poke Menu" | "Evolution Ceremony" => Some(NSPopUpMenuWindowLevel),
                    _ => None,
                };

                if !is_hub && overlay_level.is_none() {
                    continue;
                }

                let ptr = (&*win as *const NSWindow) as usize;
                let is_visible = win.isVisible();
                if is_visible {
                    live_visible_ptrs.insert(ptr);
                }

                if is_hub {
                    let desired_hub = NSWindowCollectionBehavior::MoveToActiveSpace
                        | NSWindowCollectionBehavior::FullScreenAuxiliary;
                    let cur = win.collectionBehavior();
                    if !cur.contains(desired_hub)
                        || cur.contains(NSWindowCollectionBehavior::FullScreenPrimary)
                        || win.hidesOnDeactivate()
                    {
                        win.setHidesOnDeactivate(false);
                        win.setCollectionBehavior(desired_hub);
                    }
                    if bring_hub_front && is_visible {
                        #[allow(deprecated)]
                        app.activateIgnoringOtherApps(true);
                        win.makeKeyAndOrderFront(None);
                        focused_hub = true;
                    }
                    continue;
                }

                let desired_level = overlay_level.unwrap();
                let desired_behavior = NSWindowCollectionBehavior::CanJoinAllSpaces
                    | NSWindowCollectionBehavior::FullScreenAuxiliary
                    | NSWindowCollectionBehavior::Stationary
                    | NSWindowCollectionBehavior::IgnoresCycle;

                let is_borderless_no_shadow =
                    title == "Poke Companion" || title == "Pet Speech";
                let is_click_through = title == "Pet Speech";
                let cur_behavior = win.collectionBehavior();
                let needs_flags = !cur_behavior.contains(desired_behavior)
                    || cur_behavior.contains(NSWindowCollectionBehavior::FullScreenPrimary)
                    || win.level() != desired_level
                    || win.hidesOnDeactivate()
                    || (is_borderless_no_shadow && win.hasShadow())
                    || (is_click_through && !win.ignoresMouseEvents());
                let first_time_visible = is_visible && !self.bound_visible.contains(&ptr);

                if needs_flags || first_time_visible {
                    if is_visible {
                        win.orderOut(None);
                    }
                    win.setCanHide(false);
                    win.setHidesOnDeactivate(false);
                    win.setCollectionBehavior(desired_behavior);
                    win.setLevel(desired_level);
                    if is_borderless_no_shadow {
                        win.setHasShadow(false);
                    }
                    if is_click_through {
                        win.setIgnoresMouseEvents(true);
                    }
                    if is_visible {
                        win.orderFrontRegardless();
                        self.bound_visible.insert(ptr);
                    }
                }
            }

            self.bound_visible.retain(|p| live_visible_ptrs.contains(p));
            focused_hub
        }
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use super::{
        is_transparent_overlay_title, win_logical_point_to_physical, win_physical_rect_to_logical,
    };
    use eframe::egui::{Pos2, Rect};
    use std::cell::RefCell;
    use std::collections::HashSet;
    use std::ffi::c_void;

    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct WinRect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    struct MonitorInfo {
        cb_size: u32,
        rc_monitor: WinRect,
        rc_work: WinRect,
        dw_flags: u32,
    }

    #[repr(C)]
    struct DwmBlurBehind {
        dw_flags: u32,
        f_enable: i32,
        h_rgn_blur: isize,
        f_transition_on_maximized: i32,
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn MonitorFromPoint(pt: Point, dw_flags: u32) -> isize;
        fn GetMonitorInfoW(hmonitor: isize, lpmi: *mut MonitorInfo) -> i32;
        fn EnumWindows(
            lp_enum_func: unsafe extern "system" fn(isize, isize) -> i32,
            lparam: isize,
        ) -> i32;
        fn FindWindowExW(
            hwnd_parent: isize,
            hwnd_child_after: isize,
            lpsz_class: *const u16,
            lpsz_window: *const u16,
        ) -> isize;
        fn GetWindowThreadProcessId(hwnd: isize, lpdw_process_id: *mut u32) -> u32;
        fn GetWindowTextW(hwnd: isize, lp_string: *mut u16, n_max_count: i32) -> i32;
        fn IsWindowVisible(hwnd: isize) -> i32;
        fn IsWindow(hwnd: isize) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcessId() -> u32;
    }

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn CreateRectRgn(x1: i32, y1: i32, x2: i32, y2: i32) -> isize;
        fn DeleteObject(ho: isize) -> i32;
    }

    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmEnableBlurBehindWindow(hwnd: isize, p_blur_behind: *const DwmBlurBehind) -> i32;
        fn DwmSetWindowAttribute(
            hwnd: isize,
            dw_attribute: u32,
            pv_attribute: *const c_void,
            cb_attribute: u32,
        ) -> i32;
    }

    #[link(name = "shcore")]
    unsafe extern "system" {
        fn GetDpiForMonitor(
            hmonitor: isize,
            dpi_type: u32,
            dpi_x: *mut u32,
            dpi_y: *mut u32,
        ) -> i32;
    }

    /// Enables DWM per-pixel alpha compositing on an OpenGL/WGL window without blurring behind it
    /// (identical to `winit`'s root-window `with_transparent(true)` setup, restoring transparency
    /// that `glutin_winit::finalize_window` strips on Windows secondary viewports).
    fn enable_dwm_transparency(hwnd: isize) {
        const DWM_BB_ENABLE: u32 = 0x0000_0001;
        const DWM_BB_BLURREGION: u32 = 0x0000_0002;
        const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
        const DWMWCP_DONOTROUND: u32 = 1;
        const DWMWA_BORDER_COLOR: u32 = 34;
        const DWMWA_COLOR_NONE: u32 = 0xFFFF_FFFE;

        unsafe {
            let rgn = CreateRectRgn(0, 0, -1, -1);
            if rgn != 0 {
                let bb = DwmBlurBehind {
                    dw_flags: DWM_BB_ENABLE | DWM_BB_BLURREGION,
                    f_enable: 1,
                    h_rgn_blur: rgn,
                    f_transition_on_maximized: 0,
                };
                let _ = DwmEnableBlurBehindWindow(hwnd, &bb);
                let _ = DeleteObject(rgn);
            }

            // Suppress Windows 11 OS corner clipping / 1px border around custom-drawn rounded popups
            let corner_pref = DWMWCP_DONOTROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&raw const corner_pref).cast::<c_void>(),
                std::mem::size_of::<u32>() as u32,
            );
            let border_none = DWMWA_COLOR_NONE;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                (&raw const border_none).cast::<c_void>(),
                std::mem::size_of::<u32>() as u32,
            );
        }
    }

    thread_local! {
        static PRE_STYLED_HWNDS: RefCell<HashSet<isize>> = RefCell::new(HashSet::new());
    }

    pub fn ensure_overlay_transparency(title: &str) {
        if !is_transparent_overlay_title(title) {
            return;
        }
        let wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
        let my_pid = unsafe { GetCurrentProcessId() };
        PRE_STYLED_HWNDS.with(|cell| {
            let mut styled = cell.borrow_mut();
            styled.retain(|&h| unsafe { IsWindow(h) != 0 });

            let mut hwnd = 0isize;
            loop {
                hwnd = unsafe { FindWindowExW(0, hwnd, std::ptr::null(), wide.as_ptr()) };
                if hwnd == 0 {
                    break;
                }
                let mut pid = 0u32;
                unsafe {
                    GetWindowThreadProcessId(hwnd, &mut pid);
                }
                if pid == my_pid && styled.insert(hwnd) {
                    enable_dwm_transparency(hwnd);
                }
            }
        });
    }

    pub fn screen_bounds_for_point(point: Pos2, pixels_per_point: f32) -> Option<Rect> {
        const MONITOR_DEFAULTTONEAREST: u32 = 2;
        const MDT_EFFECTIVE_DPI: u32 = 0;
        let fallback_scale = if pixels_per_point.is_finite() && pixels_per_point > 0.0 {
            pixels_per_point.max(0.5)
        } else {
            1.0
        };
        let (px, py) = win_logical_point_to_physical(point, fallback_scale);
        unsafe {
            let hm = MonitorFromPoint(Point { x: px, y: py }, MONITOR_DEFAULTTONEAREST);
            if hm == 0 {
                return None;
            }
            let mut info = MonitorInfo {
                cb_size: std::mem::size_of::<MonitorInfo>() as u32,
                rc_monitor: WinRect {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                },
                rc_work: WinRect {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                },
                dw_flags: 0,
            };
            if GetMonitorInfoW(hm, &mut info) == 0 {
                return None;
            }
            let mut dpi_x: u32 = 0;
            let mut dpi_y: u32 = 0;
            let mon_scale = if GetDpiForMonitor(hm, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) == 0
                && dpi_x >= 48
            {
                (dpi_x as f32 / 96.0).max(0.5)
            } else {
                fallback_scale
            };
            Some(win_physical_rect_to_logical(
                info.rc_work.left,
                info.rc_work.top,
                info.rc_work.right,
                info.rc_work.bottom,
                mon_scale,
            ))
        }
    }

    #[derive(Default)]
    pub struct OverlaySync {
        styled_visible: HashSet<isize>,
    }

    impl OverlaySync {
        pub fn new() -> Self {
            Self::default()
        }

        pub fn sync(&mut self, _bring_hub_front: bool) -> bool {
            struct EnumState {
                my_pid: u32,
                live_visible: Vec<isize>,
            }

            unsafe extern "system" fn enum_proc(hwnd: isize, lparam: isize) -> i32 {
                let state = unsafe { &mut *(lparam as *mut EnumState) };
                let mut pid = 0u32;
                unsafe {
                    GetWindowThreadProcessId(hwnd, &mut pid);
                }
                if pid != state.my_pid {
                    return 1;
                }
                if unsafe { IsWindowVisible(hwnd) } == 0 {
                    return 1;
                }
                let mut buf = [0u16; 128];
                let len = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
                if len > 0 {
                    let title = String::from_utf16_lossy(&buf[..len as usize]);
                    if is_transparent_overlay_title(&title) {
                        state.live_visible.push(hwnd);
                    }
                }
                1
            }

            let mut state = EnumState {
                my_pid: unsafe { GetCurrentProcessId() },
                live_visible: Vec::new(),
            };
            unsafe {
                EnumWindows(enum_proc, (&raw mut state) as isize);
            }

            let mut live_set = HashSet::with_capacity(state.live_visible.len());
            for hwnd in state.live_visible {
                live_set.insert(hwnd);
                if self.styled_visible.insert(hwnd) {
                    enable_dwm_transparency(hwnd);
                }
            }
            self.styled_visible.retain(|h| live_set.contains(h));
            true
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod imp {
    use eframe::egui::{Pos2, Rect};

    pub fn ensure_overlay_transparency(_title: &str) {}

    pub fn screen_bounds_for_point(_point: Pos2, _pixels_per_point: f32) -> Option<Rect> {
        None
    }

    #[derive(Default)]
    pub struct OverlaySync;

    impl OverlaySync {
        pub fn new() -> Self {
            Self
        }

        pub fn sync(&mut self, _bring_hub_front: bool) -> bool {
            true
        }
    }
}

pub use imp::OverlaySync;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn win_hidpi_logical_to_physical_and_rect_roundtrip() {
        // 150% DPI scaling on a 3840x2160 monitor (work area minus 60px taskbar -> 2100px)
        assert_eq!(
            win_logical_point_to_physical(Pos2::new(1280.0, 720.0), 1.5),
            (1920, 1080)
        );
        let logical_150 = win_physical_rect_to_logical(0, 0, 3840, 2100, 1.5);
        assert_eq!(logical_150.min, Pos2::new(0.0, 0.0));
        assert_eq!(logical_150.max, Pos2::new(2560.0, 1400.0));

        // 200% DPI scaling on a secondary monitor positioned to the left (negative X)
        assert_eq!(
            win_logical_point_to_physical(Pos2::new(-500.0, 250.0), 2.0),
            (-1000, 500)
        );
        let logical_left = win_physical_rect_to_logical(-3840, 0, 0, 2160, 2.0);
        assert_eq!(logical_left.min, Pos2::new(-1920.0, 0.0));
        assert_eq!(logical_left.max, Pos2::new(0.0, 1080.0));

        // 125% DPI scaling
        assert_eq!(
            win_logical_point_to_physical(Pos2::new(800.0, 400.0), 1.25),
            (1000, 500)
        );
        let logical_125 = win_physical_rect_to_logical(0, 0, 2500, 1500, 1.25);
        assert_eq!(logical_125.max, Pos2::new(2000.0, 1200.0));

        // Non-finite or <= 0 scale safely falls back to 1.0 (no NaN / Inf / div-by-zero)
        assert_eq!(
            win_logical_point_to_physical(Pos2::new(100.0, 200.0), 0.0),
            (100, 200)
        );
        assert_eq!(
            win_logical_point_to_physical(Pos2::new(100.0, 200.0), f32::NAN),
            (100, 200)
        );
        let fallback_rect = win_physical_rect_to_logical(0, 0, 1920, 1080, f32::INFINITY);
        assert_eq!(fallback_rect.max, Pos2::new(1920.0, 1080.0));
    }

    #[test]
    fn should_sync_overlay_gates_steady_state_and_rearms_on_transitions_or_hub_focus() {
        let initial: OverlayVisibilitySig = (true, false, false, false, false, false);
        let mut last_sig = initial;
        let mut countdown: u8 = 2;

        // Initial 2 frames sync newly created root window
        assert!(should_sync_overlay(&mut last_sig, &mut countdown, initial, false));
        assert_eq!(countdown, 1);
        assert!(should_sync_overlay(&mut last_sig, &mut countdown, initial, false));
        assert_eq!(countdown, 0);

        // Steady-state frames skip OS window enumeration completely
        assert!(!should_sync_overlay(&mut last_sig, &mut countdown, initial, false));
        assert!(!should_sync_overlay(&mut last_sig, &mut countdown, initial, false));

        // Transition (e.g. speech bubble appears) re-arms for 2 frames then goes quiet
        let with_speech: OverlayVisibilitySig = (true, false, true, false, false, false);
        assert!(should_sync_overlay(&mut last_sig, &mut countdown, with_speech, false));
        assert_eq!(countdown, 1);
        assert!(should_sync_overlay(&mut last_sig, &mut countdown, with_speech, false));
        assert_eq!(countdown, 0);
        assert!(!should_sync_overlay(&mut last_sig, &mut countdown, with_speech, false));

        // Explicit bring_hub request triggers sync even when visibility signature is unchanged
        assert!(should_sync_overlay(&mut last_sig, &mut countdown, with_speech, true));
        assert_eq!(countdown, 1);
        assert!(should_sync_overlay(&mut last_sig, &mut countdown, with_speech, false));
        assert_eq!(countdown, 0);
        assert!(!should_sync_overlay(&mut last_sig, &mut countdown, with_speech, false));
    }
}
