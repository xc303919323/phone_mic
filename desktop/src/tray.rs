use crate::{lang::Language, Capture};
use anyhow::Result;
use eframe::egui;
use std::sync::Arc;
use tray_icon::{
    menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
    Icon, TrayIcon, TrayIconBuilder,
};

#[derive(Clone, Copy)]
pub enum Action {
    Open,
    ToggleCapture,
    ToggleMonitor,
    Disconnect,
    Quit,
}

impl Action {
    const ALL: [Self; 5] = [
        Self::Open,
        Self::ToggleCapture,
        Self::ToggleMonitor,
        Self::Disconnect,
        Self::Quit,
    ];

    fn id(self) -> &'static str {
        match self {
            Self::Open => "phonemic-open",
            Self::ToggleCapture => "phonemic-capture",
            Self::ToggleMonitor => "phonemic-monitor",
            Self::Disconnect => "phonemic-disconnect",
            Self::Quit => "phonemic-quit",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct State {
    pub language: Language,
    pub capture: Option<Capture>,
    pub monitoring: bool,
    pub can_change_capture: bool,
    pub can_change_monitor: bool,
    pub can_disconnect: bool,
    pub quitting: bool,
}

impl State {
    fn items(self) -> [(&'static str, bool); 5] {
        let capture = if self.capture == Some(Capture::Paused) {
            "恢复麦克风"
        } else {
            "暂停麦克风"
        };
        let monitor = if self.monitoring {
            "停止监听"
        } else {
            "输出调试"
        };
        let disconnect = if self.capture.is_none() && self.can_disconnect {
            "取消连接"
        } else {
            "断开连接"
        };
        [
            ("打开主窗口", true),
            (capture, self.can_change_capture),
            (monitor, self.can_change_monitor),
            (disconnect, self.can_disconnect),
            ("退出 PhoneMic", true),
        ]
        .map(|(label, enabled)| (self.language.text(label), enabled && !self.quitting))
    }
}

pub struct Tray {
    _icon: TrayIcon,
    items: [MenuItem; 5],
    state: Option<State>,
}

impl Tray {
    pub fn new(
        app_icon: &egui::IconData,
        on_action: impl Fn(Action) + Clone + Send + Sync + 'static,
    ) -> Result<Self> {
        let items = Action::ALL.map(|action| MenuItem::with_id(action.id(), "", false, None));
        let [open, capture, monitor, disconnect, quit] = &items;
        let menu = Menu::new();
        menu.append_items(&[
            open,
            &PredefinedMenuItem::separator(),
            capture,
            monitor,
            disconnect,
            &PredefinedMenuItem::separator(),
            quit,
        ])?;
        let builder = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("PhoneMic");
        let icon = build_icon(builder, app_icon)?;

        #[cfg(target_os = "linux")]
        {
            use tray_icon::{MouseButton, MouseButtonState, TrayIconEvent};
            let on_click = on_action.clone();
            let id = icon.id().clone();
            TrayIconEvent::set_event_handler(Some(move |event| {
                if matches!(event, TrayIconEvent::Click { id: clicked, button: MouseButton::Left, button_state: MouseButtonState::Up, .. } if clicked == id)
                {
                    on_click(Action::Open);
                }
            }));
        }
        MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
            if let Some(action) = Action::ALL
                .into_iter()
                .find(|action| event.id.as_ref() == action.id())
            {
                on_action(action);
            }
        })));
        Ok(Self {
            _icon: icon,
            items,
            state: None,
        })
    }

    pub fn update(&mut self, state: State) {
        if self.state == Some(state) {
            return;
        }
        for (item, (label, enabled)) in self.items.iter().zip(state.items()) {
            item.set_text(label);
            item.set_enabled(enabled);
        }
        self.state = Some(state);
    }
}

#[cfg(target_os = "macos")]
fn build_icon(builder: TrayIconBuilder, _: &egui::IconData) -> Result<TrayIcon> {
    let image =
        eframe::icon_data::from_png_bytes(include_bytes!("../../assets/PhoneMic-menu.png"))?;
    let icon = Icon::from_rgba_with_scale(image.rgba, image.width, image.height, 2.0)?;
    Ok(builder.with_icon_templated(icon).build()?)
}

#[cfg(not(target_os = "macos"))]
fn build_icon(builder: TrayIconBuilder, app_icon: &egui::IconData) -> Result<TrayIcon> {
    use anyhow::Context;

    let image = image::RgbaImage::from_raw(app_icon.width, app_icon.height, app_icon.rgba.clone())
        .context("Invalid PhoneMic icon")?;
    let image = image::imageops::resize(&image, 36, 36, image::imageops::FilterType::Lanczos3);
    let icon = Icon::from_rgba(image.into_raw(), 36, 36)?;
    Ok(builder.with_icon(icon).build()?)
}
