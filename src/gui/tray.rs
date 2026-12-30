#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    OpenHub,
    TogglePet,
    PetPartner,
    Quit,
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod imp {
    use super::TrayAction;
    use crate::gui::textures::build_pokeball_rgba;
    use std::sync::Arc;
    use std::sync::mpsc::{self, Receiver};
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};

    const ID_OPEN_HUB: &str = "poke_open_hub";
    const ID_TOGGLE_PET: &str = "poke_toggle_pet";
    const ID_PET_PARTNER: &str = "poke_pet_partner";
    const ID_QUIT: &str = "poke_quit";

    pub struct AppTray {
        _tray: Option<TrayIcon>,
        rx: Receiver<TrayAction>,
    }

    impl AppTray {
        /// Initializes the native macOS Menu Bar / Windows System Tray icon.
        /// Must be called on the main thread inside `eframe`'s creation closure after the OS app loop boots.
        /// When `wakeup` is provided, tray menu selections and double-clicks immediately wake the GUI event loop.
        pub fn init(wakeup: Option<Arc<dyn Fn() + Send + Sync>>) -> Self {
            let (tx, rx) = mpsc::channel();
            let menu_tx = tx.clone();
            let menu_wake = wakeup.clone();
            MenuEvent::set_event_handler(Some(Arc::new(move |ev: MenuEvent| {
                let action = match ev.id.0.as_str() {
                    ID_OPEN_HUB => Some(TrayAction::OpenHub),
                    ID_TOGGLE_PET => Some(TrayAction::TogglePet),
                    ID_PET_PARTNER => Some(TrayAction::PetPartner),
                    ID_QUIT => Some(TrayAction::Quit),
                    _ => None,
                };
                if let Some(act) = action {
                    let _ = menu_tx.send(act);
                    if let Some(ref wake) = menu_wake {
                        wake();
                    }
                }
            })));

            let icon_tx = tx;
            let icon_wake = wakeup;
            TrayIconEvent::set_event_handler(Some(move |ev: TrayIconEvent| {
                if matches!(ev, TrayIconEvent::DoubleClick { .. }) {
                    let _ = icon_tx.send(TrayAction::OpenHub);
                    if let Some(ref wake) = icon_wake {
                        wake();
                    }
                }
            }));

            let menu = Menu::new();
            let item_hub = MenuItem::with_id(ID_OPEN_HUB, "Open Trainer Hub", true, None);
            let item_toggle =
                MenuItem::with_id(ID_TOGGLE_PET, "Show / Hide Floating Pet", true, None);
            let item_pet = MenuItem::with_id(ID_PET_PARTNER, "♥ Pet Partner", true, None);
            let item_quit = MenuItem::with_id(ID_QUIT, "Quit Poke Companion", true, None);

            let _ = menu.append(&item_hub);
            let _ = menu.append(&item_toggle);
            let _ = menu.append(&item_pet);
            let _ = menu.append(&PredefinedMenuItem::separator());
            let _ = menu.append(&item_quit);

            let rgba = build_pokeball_rgba(32);
            let icon = Icon::from_rgba(rgba, 32, 32).ok();

            let mut builder = TrayIconBuilder::new()
                .with_menu(Box::new(menu))
                .with_tooltip("Poke Companion — Floating Pokemon Pet");
            #[cfg(target_os = "windows")]
            {
                // Keep left-click free on Windows so double-clicking the tray icon
                // emits `TrayIconEvent::DoubleClick` -> `OpenHub` while right-click opens the menu.
                builder = builder.with_menu_on_left_click(false);
            }
            if let Some(ic) = icon {
                builder = builder.with_icon(ic);
            }

            let tray = builder.build().ok();
            Self { _tray: tray, rx }
        }

        pub fn poll_actions(&self) -> Vec<TrayAction> {
            let mut actions = Vec::new();
            while let Ok(act) = self.rx.try_recv() {
                actions.push(act);
            }
            actions
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod imp {
    use super::TrayAction;
    use std::sync::Arc;

    /// Safe no-op tray stub on Linux (`tray-icon` requires an initialized GTK3 main loop,
    /// which panics under `eframe`/`winit`).
    pub struct AppTray;

    impl AppTray {
        pub fn init(_wakeup: Option<Arc<dyn Fn() + Send + Sync>>) -> Self {
            Self
        }

        pub fn poll_actions(&self) -> Vec<TrayAction> {
            Vec::new()
        }
    }
}

pub use imp::AppTray;
