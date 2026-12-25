use crate::gui::textures::build_pokeball_rgba;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    OpenHub,
    TogglePet,
    PetPartner,
    Quit,
}

const ID_OPEN_HUB: &str = "poke_open_hub";
const ID_TOGGLE_PET: &str = "poke_toggle_pet";
const ID_PET_PARTNER: &str = "poke_pet_partner";
const ID_QUIT: &str = "poke_quit";

pub struct AppTray {
    _tray: Option<TrayIcon>,
}

impl AppTray {
    /// Initializes the native macOS Menu Bar / Windows System Tray icon.
    /// Must be called on the main thread inside `eframe`'s creation closure after the OS app loop boots.
    pub fn init() -> Self {
        let menu = Menu::new();
        let item_hub = MenuItem::with_id(ID_OPEN_HUB, "Open Trainer Hub", true, None);
        let item_toggle = MenuItem::with_id(ID_TOGGLE_PET, "Show / Hide Floating Pet", true, None);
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
        if let Some(ic) = icon {
            builder = builder.with_icon(ic);
        }

        let tray = builder.build().ok();
        Self { _tray: tray }
    }

    pub fn poll_actions(&self) -> Vec<TrayAction> {
        let mut actions = Vec::new();
        while let Ok(ev) = MenuEvent::receiver().try_recv() {
            match ev.id.0.as_str() {
                ID_OPEN_HUB => actions.push(TrayAction::OpenHub),
                ID_TOGGLE_PET => actions.push(TrayAction::TogglePet),
                ID_PET_PARTNER => actions.push(TrayAction::PetPartner),
                ID_QUIT => actions.push(TrayAction::Quit),
                _ => {}
            }
        }
        // Drain raw tray click events (on Windows, double-click opens Trainer Hub)
        while let Ok(ev) = TrayIconEvent::receiver().try_recv() {
            if matches!(ev, TrayIconEvent::DoubleClick { .. }) {
                actions.push(TrayAction::OpenHub);
            }
        }
        actions
    }
}
