//! Cross-platform monitor bounds & macOS AppKit full-screen Space overlay integration.
//!
//! - On macOS: ensures the Floating Pet, Hover Card, Context Menu, and Evolution Ceremony float
//!   cleanly over ALL Spaces (including native Full-Screen apps), allows Trainer Hub to open over
//!   the active Space, and queries `NSScreen::screens` so multi-monitor setups (including negative
//!   X/Y coordinates on left/top or vertical secondary displays) position popups on the pet's exact screen.
//! - On Windows: queries `MonitorFromPoint` + `GetMonitorInfoW` for exact multi-monitor work areas.

use eframe::egui::{Pos2, Rect, Vec2};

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

/// Returns the usable work-area rectangle (in `egui`/`winit` global coordinates) of the monitor
/// currently containing `point`, supporting arbitrary multi-monitor arrangements (including
/// negative X/Y secondary displays and portrait monitors).
pub fn screen_bounds_for_point(point: Pos2, fallback_size: Vec2) -> Rect {
    if let Some(r) = imp::screen_bounds_for_point(point) {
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

    pub fn screen_bounds_for_point(point: Pos2) -> Option<Rect> {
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

    #[derive(Default)]
    pub struct OverlaySync {
        bound_visible: HashSet<usize>,
    }

    impl OverlaySync {
        pub fn sync(&mut self, bring_hub_front: bool) {
            let Some(mtm) = MainThreadMarker::new() else {
                return;
            };
            let app = NSApplication::sharedApplication(mtm);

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
        }
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use eframe::egui::{Pos2, Rect};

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

    unsafe extern "system" {
        fn MonitorFromPoint(pt: Point, dw_flags: u32) -> isize;
        fn GetMonitorInfoW(hmonitor: isize, lpmi: *mut MonitorInfo) -> i32;
    }

    pub fn screen_bounds_for_point(point: Pos2) -> Option<Rect> {
        const MONITOR_DEFAULTTONEAREST: u32 = 2;
        unsafe {
            let hm = MonitorFromPoint(
                Point {
                    x: point.x.round() as i32,
                    y: point.y.round() as i32,
                },
                MONITOR_DEFAULTTONEAREST,
            );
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
            Some(Rect::from_min_max(
                Pos2::new(info.rc_work.left as f32, info.rc_work.top as f32),
                Pos2::new(info.rc_work.right as f32, info.rc_work.bottom as f32),
            ))
        }
    }

    #[derive(Default)]
    pub struct OverlaySync;

    impl OverlaySync {
        pub fn sync(&mut self, _bring_hub_front: bool) {}
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod imp {
    use eframe::egui::{Pos2, Rect};

    pub fn screen_bounds_for_point(_point: Pos2) -> Option<Rect> {
        None
    }

    #[derive(Default)]
    pub struct OverlaySync;

    impl OverlaySync {
        pub fn sync(&mut self, _bring_hub_front: bool) {}
    }
}

pub use imp::OverlaySync;
