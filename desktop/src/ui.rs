use super::{
    ble, camera, gain, lang, recording, sink, tray, Capture, Command, ConnectionTarget, Feedback,
    Levels, Peaks,
};
use anyhow::Result;
use btleplug::api::Peripheral as _;
use btleplug::platform::{Adapter, Peripheral};
use eframe::egui::{self, Color32, FontId, RichText, Stroke, ViewportCommand};
use futures::FutureExt;
use std::{
    sync::{mpsc, Arc},
    thread,
    time::{Duration, Instant},
};
use tokio::sync::{mpsc as async_mpsc, oneshot, watch, OnceCell};

const BLUE: Color32 = Color32::from_rgb(44, 83, 206);

enum OutputTest {
    Playing,
    Complete(u64, f32),
    Failed(String),
}

enum Notice {
    Tray(tray::Action),
    PhoneFound(String, Peripheral),
    ScanFinished(Result<()>),
    Connection(Feedback),
    Closed(Result<()>),
    TestPeak(f32),
    OutputTest(Result<(u64, f32)>),
}

struct Scan {
    stop: Option<oneshot::Sender<()>>,
    done: watch::Receiver<bool>,
}

struct PhoneMic {
    icon: egui::TextureHandle,
    tray: Option<tray::Tray>,
    wayland: bool,
    quitting: bool,
    language_preference: lang::Preference,
    language: lang::Language,
    runtime: Arc<tokio::runtime::Runtime>,
    adapter: Arc<OnceCell<Adapter>>,
    sender: mpsc::Sender<Notice>,
    messages: mpsc::Receiver<Notice>,
    phones: Vec<(String, Peripheral)>,
    scan: Option<Scan>,
    preparation: Option<ble::Preparation>,
    selected: usize,
    code: String,
    status: String,
    route: sink::AudioRoute,
    levels: Levels,
    peaks: Peaks,
    gain: Arc<gain::Gain>,
    gain_db: f32,
    camera: Arc<camera::Inbox>,
    video_source: camera::Preference,
    preview: Option<egui::TextureHandle>,
    pending_lens: Option<(camera::Lens, Instant)>,
    camera_note: Option<&'static str>,
    refreshing: Option<Instant>,
    capture: Option<Capture>,
    changing_capture: bool,
    monitoring: bool,
    changing_monitor: bool,
    monitor_error: Option<&'static str>,
    test_result: Option<OutputTest>,
    recording_tasks: [Option<recording::Task>; 2],
    last_recording: Option<std::result::Result<recording::Saved, String>>,
    busy: bool,
    stop: Option<oneshot::Sender<()>>,
    commands: Option<async_mpsc::Sender<Command>>,
}

pub fn run() -> Result<()> {
    let runtime = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?,
    );
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../../assets/PhoneMic-icon.png"))?;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([860.0, 570.0])
            .with_min_inner_size([410.0, 460.0])
            .with_icon(icon.clone()),
        ..Default::default()
    };
    eframe::run_native(
        "PhoneMic",
        options,
        Box::new(move |context| {
            configure(&context.egui_ctx);
            let texture = context.egui_ctx.load_texture(
                "PhoneMic",
                egui::ColorImage::from_rgba_unmultiplied(
                    [icon.width as usize, icon.height as usize],
                    &icon.rgba,
                ),
                egui::TextureOptions::LINEAR,
            );
            let (sender, messages) = mpsc::channel();
            let tray_sender = sender.clone();
            let repaint = context.egui_ctx.clone();
            let tray = match tray::Tray::new(&icon, move |action| {
                let _ = tray_sender.send(Notice::Tray(action));
                repaint.request_repaint();
            }) {
                Ok(tray) => Some(tray),
                Err(error) => {
                    eprintln!("PhoneMic tray: {error:#}");
                    None
                }
            };
            #[cfg(target_os = "linux")]
            let wayland =
                raw_window_handle::HasWindowHandle::window_handle(context).is_ok_and(|handle| {
                    matches!(
                        handle.as_raw(),
                        raw_window_handle::RawWindowHandle::Wayland(_)
                    )
                });
            #[cfg(not(target_os = "linux"))]
            let wayland = false;
            let language_preference = lang::Preference::load();
            Ok(Box::new(PhoneMic {
                icon: texture,
                tray,
                wayland,
                quitting: false,
                language_preference,
                language: language_preference.language(),
                runtime,
                adapter: Arc::new(OnceCell::new()),
                sender,
                messages,
                phones: Vec::new(),
                scan: None,
                preparation: None,
                selected: 0,
                code: String::new(),
                status: "在手机上打开 PhoneMic，点击「开始广播」。".into(),
                route: sink::probe(),
                levels: Levels::default(),
                peaks: Peaks::default(),
                gain: Arc::new(gain::Gain::default()),
                gain_db: gain::DEFAULT_DB,
                camera: Arc::new(camera::Inbox::default()),
                video_source: camera::Preference::Auto,
                preview: None,
                pending_lens: None,
                camera_note: None,
                refreshing: None,
                capture: None,
                changing_capture: false,
                monitoring: false,
                changing_monitor: false,
                monitor_error: None,
                test_result: None,
                recording_tasks: [None, None],
                last_recording: None,
                busy: false,
                stop: None,
                commands: None,
            }))
        }),
    )
    .map_err(|error| anyhow::anyhow!("{error}"))
}

fn configure(context: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let name = "Noto Sans CJK SC".to_owned();
    fonts.font_data.insert(
        name.clone(),
        egui::FontData::from_static(include_bytes!(
            "../../assets/fonts/NotoSansCJKsc-Regular.otf"
        ))
        .into(),
    );
    fonts
        .families
        .entry(egui::FontFamily::Proportional)
        .or_default()
        .insert(0, name);
    context.set_fonts(fonts);

    for (theme, dark) in [(egui::Theme::Light, false), (egui::Theme::Dark, true)] {
        let colors = Palette::for_mode(dark);
        let mut visuals = if dark {
            egui::Visuals::dark()
        } else {
            egui::Visuals::light()
        };
        visuals.panel_fill = colors.background;
        visuals.window_fill = colors.surface;
        visuals.faint_bg_color = colors.inset;
        visuals.extreme_bg_color = colors.inset;
        visuals.override_text_color = Some(colors.text);
        visuals.selection.bg_fill = colors.blue_soft;
        visuals.selection.stroke.color = colors.blue_text;
        visuals.hyperlink_color = colors.blue_text;
        visuals.widgets.noninteractive.fg_stroke.color = colors.muted;
        for widget in [
            &mut visuals.widgets.inactive,
            &mut visuals.widgets.hovered,
            &mut visuals.widgets.active,
            &mut visuals.widgets.open,
        ] {
            widget.bg_fill = colors.inset;
            widget.weak_bg_fill = colors.inset;
            widget.bg_stroke = Stroke::new(1.0_f32, colors.line);
            widget.fg_stroke.color = colors.text;
            widget.corner_radius = 9.into();
            widget.expansion = 0.0;
        }
        visuals.widgets.hovered.weak_bg_fill = colors.hover;
        visuals.widgets.hovered.bg_stroke.color = colors.edge;
        visuals.widgets.active.bg_stroke.color = colors.blue_text;
        context.set_visuals_of(theme, visuals);
        context.style_mut_of(theme, |style| {
            style
                .text_styles
                .insert(egui::TextStyle::Body, FontId::proportional(14.0));
            style
                .text_styles
                .insert(egui::TextStyle::Button, FontId::proportional(14.0));
            style.spacing.item_spacing = egui::vec2(10.0, 7.0);
            style.spacing.button_padding = egui::vec2(13.0, 7.0);
            style.spacing.interact_size.y = 36.0;
        });
    }
}

impl eframe::App for PhoneMic {
    fn logic(&mut self, context: &egui::Context, _frame: &mut eframe::Frame) {
        if context.input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, egui::Key::Q)) {
            self.begin_quit();
        }
        while let Ok(notice) = self.messages.try_recv() {
            match notice {
                Notice::Tray(action) => self.tray_action(context, action),
                Notice::PhoneFound(name, phone) => {
                    self.phones.push((name, phone));
                    if !self.busy && self.phones.len() == 1 {
                        self.status = "输入手机上显示的六位配对码。".into();
                    }
                }
                Notice::ScanFinished(result) => {
                    self.scan = None;
                    if !self.busy && self.phones.is_empty() {
                        self.status = result.map_or_else(
                            |error| format!("{error:#}"),
                            |_| "没有发现正在广播的手机。".into(),
                        );
                    }
                }
                Notice::Connection(Feedback::Stage(status)) => self.status = status.into(),
                Notice::Connection(Feedback::Reconnecting) => {
                    self.capture = None;
                    self.changing_capture = false;
                    self.monitoring = false;
                    self.changing_monitor = false;
                    self.monitor_error = None;
                    self.preview = None;
                    self.pending_lens = None;
                    self.peaks = Peaks::default();
                    self.status = "蓝牙连接已中断，正在重连原手机…".into();
                }
                Notice::Connection(Feedback::Audio(levels)) => self.levels = levels,
                Notice::Connection(Feedback::Meter(peaks)) => self.update_peaks(peaks),
                Notice::Connection(Feedback::Capture(capture)) => {
                    self.changing_capture = false;
                    if self.capture != Some(capture) {
                        self.status = match capture {
                            Capture::Live => "手机正在发送声音。".into(),
                            Capture::Paused => "麦克风已暂停，连接保持。".into(),
                        };
                        if capture == Capture::Paused {
                            self.peaks = Peaks::default();
                        }
                        self.capture = Some(capture);
                    }
                }
                Notice::Connection(Feedback::ControlError(message)) => {
                    self.status = message.into();
                    self.changing_capture = false;
                }
                Notice::Connection(Feedback::Monitor(result)) => {
                    self.changing_monitor = false;
                    self.monitoring = result.unwrap_or(false);
                    self.monitor_error = result.err();
                }
                Notice::Connection(Feedback::CameraError(message)) => {
                    self.pending_lens = None;
                    self.camera_note = Some(message);
                }
                Notice::Closed(result) => {
                    let refresh = result.is_ok();
                    self.busy = false;
                    self.stop = None;
                    self.capture = None;
                    self.commands = None;
                    self.changing_capture = false;
                    self.monitoring = false;
                    self.changing_monitor = false;
                    self.monitor_error = None;
                    self.peaks = Peaks::default();
                    self.camera.recordings.stop_all();
                    self.camera.clear();
                    self.preview = None;
                    self.pending_lens = None;
                    self.camera_note = None;
                    self.refreshing = None;
                    self.status =
                        result.map_or_else(|e| format!("{e:#}"), |_| "连接已结束。".into());
                    if refresh && self.scan.is_none() && !self.quitting {
                        self.scan(context);
                    }
                }
                Notice::TestPeak(virtual_mic) => {
                    self.update_peaks(Peaks {
                        phone: 0.0,
                        virtual_mic,
                    });
                }
                Notice::OutputTest(result) => {
                    self.peaks = Peaks::default();
                    self.test_result = Some(match result {
                        Ok((frames, peak)) => OutputTest::Complete(frames, peak),
                        Err(error) => OutputTest::Failed(format!("{error:#}")),
                    });
                }
            }
        }

        for kind in [recording::Kind::Audio, recording::Kind::Video] {
            let slot = &mut self.recording_tasks[kind.index()];
            if slot.as_ref().is_some_and(|task| task.is_finished()) {
                self.camera.recordings.stop(kind);
                let result = slot
                    .take()
                    .unwrap()
                    .join()
                    .map_err(|_| "录制意外中止。".to_owned())
                    .and_then(|result| result.map_err(|error| format!("{error:#}")));
                self.last_recording = Some(result);
            }
        }
        if self.recording_tasks.iter().any(Option::is_some) {
            context.request_repaint_after(Duration::from_millis(100));
        }

        self.update_tray();
        let close_requested = context.input(|input| input.viewport().close_requested());
        if self.quitting && !self.busy && self.recording_tasks.iter().all(Option::is_none) {
            if !close_requested {
                context.send_viewport_cmd(ViewportCommand::Close);
            }
        } else if close_requested {
            context.send_viewport_cmd(ViewportCommand::CancelClose);
            if !self.quitting {
                if cfg!(target_os = "linux") || self.tray.is_none() {
                    context.send_viewport_cmd(ViewportCommand::Minimized(true));
                } else {
                    context.send_viewport_cmd(ViewportCommand::Visible(false));
                }
            }
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.begin_quit();
        for task in self.recording_tasks.iter_mut().filter_map(Option::take) {
            let _ = task.join();
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if self.quitting {
            ui.centered_and_justified(|ui| ui.label(self.language.text("正在退出…")));
            return;
        }
        let context = ui.ctx().clone();
        let video = self.camera.status();
        if self.capture.is_some() {
            if let Some((target, requested)) = self.pending_lens {
                if video.lens == Some(target) {
                    self.pending_lens = None;
                } else if requested.elapsed() > Duration::from_secs(8) {
                    self.pending_lens = None;
                    self.camera_note = Some("手机未切换镜头。请查看手机端的摄像头状态。");
                }
            }
            self.update_preview(&context, video);
            context.request_repaint_after(Duration::from_millis(if video.lens.is_some() {
                32
            } else {
                100
            }));
        }

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(ui.visuals().panel_fill))
            .show_inside(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let width = (ui.available_width() - 52.0).clamp(320.0, 1040.0);
                        ui.horizontal_top(|ui| {
                            ui.add_space(
                                (ui.available_width() - width - ui.spacing().item_spacing.x * 2.0)
                                    .max(0.0)
                                    / 2.0,
                            );
                            ui.allocate_ui_with_layout(
                                egui::vec2(width, 0.0),
                                egui::Layout::top_down(egui::Align::Min),
                                |ui| {
                                    ui.set_width(width);
                                    ui.add_space(22.0);
                                    self.header(ui);
                                    ui.add_space(16.0);
                                    if self.stop.is_some() || self.capture.is_some() {
                                        self.connected_strip(ui);
                                        ui.add_space(7.0);
                                    }
                                    if width >= 680.0 {
                                        let left = (width * 0.61).min(width - 265.0);
                                        ui.horizontal_top(|ui| {
                                            ui.spacing_mut().item_spacing.x = 14.0;
                                            ui.allocate_ui_with_layout(
                                                egui::vec2(left, 0.0),
                                                egui::Layout::top_down(egui::Align::Min),
                                                |ui| {
                                                    ui.set_width(left);
                                                    self.media_card(ui, &context, video);
                                                },
                                            );
                                            let right = width - left - 14.0;
                                            ui.allocate_ui_with_layout(
                                                egui::vec2(right, 0.0),
                                                egui::Layout::top_down(egui::Align::Min),
                                                |ui| {
                                                    ui.set_width(right);
                                                    self.audio_card(ui);
                                                },
                                            );
                                        });
                                    } else {
                                        self.media_card(ui, &context, video);
                                        ui.add_space(7.0);
                                        self.audio_card(ui);
                                    }
                                    ui.add_space(7.0);
                                    if self.last_recording.is_some() {
                                        self.recording_result(ui);
                                        ui.add_space(7.0);
                                    }
                                    self.details_card(ui, &context, video);
                                    ui.add_space(24.0);
                                },
                            );
                        });
                    });
            });
    }
}

impl PhoneMic {
    fn tray_action(&mut self, context: &egui::Context, action: tray::Action) {
        if self.quitting {
            return;
        }
        match action {
            tray::Action::Open if self.wayland => {
                context.send_viewport_cmd(ViewportCommand::RequestUserAttention(
                    egui::UserAttentionType::Informational,
                ));
            }
            tray::Action::Open => {
                context.send_viewport_cmd(ViewportCommand::Visible(true));
                context.send_viewport_cmd(ViewportCommand::Minimized(false));
                context.send_viewport_cmd(ViewportCommand::Focus);
            }
            tray::Action::ToggleCapture => self.toggle_capture(),
            tray::Action::ToggleMonitor => self.toggle_monitor(),
            tray::Action::Disconnect => self.disconnect(),
            tray::Action::Quit => self.begin_quit(),
        }
    }

    fn update_tray(&mut self) {
        let state = tray::State {
            language: self.language,
            capture: self.capture,
            monitoring: self.monitoring,
            can_change_capture: self.can_toggle_capture(),
            can_change_monitor: self.can_toggle_monitor(),
            can_disconnect: self.stop.is_some(),
            quitting: self.quitting,
        };
        if let Some(tray) = &mut self.tray {
            tray.update(state);
        }
    }

    fn begin_quit(&mut self) {
        if !self.quitting {
            self.quitting = true;
            self.stop_scan();
            self.preparation = None;
            self.disconnect();
            self.camera.recordings.stop_all();
        }
    }

    fn disconnect(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
            self.status = "正在断开…".into();
        }
    }

    fn can_toggle_capture(&self) -> bool {
        self.stop.is_some() && self.capture.is_some() && !self.changing_capture
    }

    fn toggle_capture(&mut self) {
        if !self.can_toggle_capture() {
            return;
        }
        if let (Some(commands), Some(capture)) = (&self.commands, self.capture) {
            let target = match capture {
                Capture::Live => Capture::Paused,
                Capture::Paused => Capture::Live,
            };
            self.changing_capture = commands.try_send(Command::Capture(target)).is_ok();
        }
    }

    fn can_toggle_monitor(&self) -> bool {
        self.stop.is_some() && self.capture == Some(Capture::Live) && !self.changing_monitor
    }

    fn toggle_monitor(&mut self) {
        if !self.can_toggle_monitor() {
            return;
        }
        if let Some(commands) = &self.commands {
            self.changing_monitor = commands
                .try_send(Command::Monitor(!self.monitoring))
                .is_ok();
            self.monitor_error = None;
        }
    }

    fn header(&mut self, ui: &mut egui::Ui) {
        let language = self.language;
        let colors = palette(ui);
        ui.horizontal(|ui| {
            ui.image((self.icon.id(), egui::vec2(52.0, 52.0)));
            ui.add_space(2.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.label(RichText::new("PhoneMic").size(27.0).strong());
                ui.label(
                    RichText::new(language.text("手机麦克风与摄像头"))
                        .size(13.0)
                        .color(colors.muted),
                );
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (label, color, tint) = match (self.capture, self.stop.is_some()) {
                    (Some(Capture::Live), _) => (
                        language.text("正在收音"),
                        colors.green_text,
                        colors.green_soft,
                    ),
                    (Some(Capture::Paused), _) => (
                        language.text("已暂停"),
                        colors.amber_text,
                        colors.amber_soft,
                    ),
                    (None, true) => (language.text("连接中"), colors.blue_text, colors.blue_soft),
                    (None, false) => (language.text("未连接"), colors.muted, colors.inset),
                };
                egui::Frame::new()
                    .fill(tint)
                    .stroke(Stroke::new(1.0_f32, tint.lerp_to_gamma(color, 0.12)))
                    .inner_margin(egui::Margin::symmetric(11, 5))
                    .corner_radius(16)
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            let (dot, _) =
                                ui.allocate_exact_size(egui::vec2(6.0, 6.0), egui::Sense::hover());
                            ui.painter().circle_filled(dot.center(), 3.0, color);
                            ui.label(RichText::new(label).size(12.0).color(color).strong());
                        });
                    });
                egui::ComboBox::from_id_salt("language")
                    .width(86.0)
                    .selected_text(match self.language_preference {
                        lang::Preference::System => language.text("跟随系统"),
                        lang::Preference::Chinese => "简体中文",
                        lang::Preference::English => "English",
                    })
                    .show_ui(ui, |ui| {
                        let previous = self.language_preference;
                        ui.selectable_value(
                            &mut self.language_preference,
                            lang::Preference::System,
                            language.text("跟随系统"),
                        );
                        ui.selectable_value(
                            &mut self.language_preference,
                            lang::Preference::Chinese,
                            "简体中文",
                        );
                        ui.selectable_value(
                            &mut self.language_preference,
                            lang::Preference::English,
                            "English",
                        );
                        if previous != self.language_preference {
                            self.language_preference.save();
                            self.language = self.language_preference.language();
                        }
                    });
            });
        });
    }

    fn media_card(&mut self, ui: &mut egui::Ui, context: &egui::Context, video: camera::Status) {
        if self.capture.is_some() {
            self.camera_card(ui, video);
        } else if self.stop.is_none() {
            self.pairing_card(ui, context);
        }
    }

    fn connected_strip(&mut self, ui: &mut egui::Ui) {
        let colors = palette(ui);
        card(ui, |ui| {
            let wide = ui.available_width() > 530.0;
            if wide {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.set_max_width((ui.available_width() - 240.0).max(250.0));
                        ui.label(RichText::new(self.selected_phone()).size(18.0).strong());
                        ui.label(
                            RichText::new(self.language.message(&self.status))
                                .color(colors.muted)
                                .size(13.0),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        self.session_actions(ui, true);
                    });
                });
            } else {
                ui.label(RichText::new(self.selected_phone()).size(18.0).strong());
                ui.label(
                    RichText::new(self.language.message(&self.status))
                        .color(colors.muted)
                        .size(13.0),
                );
                ui.add_space(3.0);
                ui.horizontal(|ui| self.session_actions(ui, false));
            }
        });
    }

    fn session_actions(&mut self, ui: &mut egui::Ui, reverse: bool) {
        let language = self.language;
        let disconnect = |this: &mut Self, ui: &mut egui::Ui| {
            let label = if this.capture.is_some() {
                language.text("断开连接")
            } else {
                language.text("取消连接")
            };
            if action(ui, label, ButtonStyle::Secondary, this.stop.is_some()).clicked() {
                this.disconnect();
            }
        };
        if reverse {
            disconnect(self, ui);
        }
        if let Some(capture) = self.capture {
            let (label, style) = if capture == Capture::Live {
                (language.text("暂停麦克风"), ButtonStyle::Soft)
            } else {
                (language.text("恢复麦克风"), ButtonStyle::Primary)
            };
            if action(ui, label, style, self.can_toggle_capture()).clicked() {
                self.toggle_capture();
            }
        }
        if !reverse {
            disconnect(self, ui);
        }
    }

    fn pairing_card(&mut self, ui: &mut egui::Ui, context: &egui::Context) {
        let language = self.language;
        let colors = palette(ui);
        card(ui, |ui| {
            ui.label(RichText::new(language.text("连接手机")).size(23.0).strong());
            ui.label(
                RichText::new(self.language.message(&self.status))
                    .size(13.0)
                    .color(colors.muted),
            );
            ui.add_space(9.0);
            ui.label(RichText::new(language.text("附近设备")).strong());
            let previous_selection = self.selected;
            ui.horizontal(|ui| {
                let available = (ui.available_width() - 98.0).max(120.0);
                ui.add_enabled_ui(!self.busy && !self.phones.is_empty(), |ui| {
                    egui::ComboBox::from_id_salt("phone")
                        .width(available - 18.0)
                        .selected_text(self.selected_phone())
                        .show_ui(ui, |ui| {
                            for (i, (name, _)) in self.phones.iter().enumerate() {
                                ui.selectable_value(&mut self.selected, i, name);
                            }
                        });
                });
                if action(
                    ui,
                    language.text("搜索手机"),
                    ButtonStyle::Secondary,
                    !self.busy && self.scan.is_none(),
                )
                .clicked()
                {
                    self.scan(context);
                }
            });
            ui.add_space(4.0);
            ui.label(RichText::new(language.text("六位配对码")).strong());
            let mut layout_code = |ui: &egui::Ui, value: &dyn egui::TextBuffer, _: f32| {
                let mut job = egui::text::LayoutJob::default();
                job.append(
                    &"•".repeat(value.as_str().chars().count()),
                    0.0,
                    egui::TextFormat {
                        font_id: FontId::proportional(22.0),
                        color: colors.text,
                        extra_letter_spacing: 8.0,
                        ..Default::default()
                    },
                );
                ui.fonts_mut(|fonts| fonts.layout_job(job))
            };
            let input = egui::TextEdit::singleline(&mut self.code)
                .id_salt("pairing_code")
                .desired_width(ui.available_width())
                .min_size(egui::vec2(0.0, 46.0))
                .margin(egui::Margin::symmetric(14, 10))
                .vertical_align(egui::Align::Center)
                .password(true)
                .char_limit(6)
                .hint_text(
                    RichText::new(language.text("输入手机上的数字"))
                        .size(14.0)
                        .color(colors.muted),
                )
                .layouter(&mut layout_code);
            let response = ui.add_enabled(!self.busy, input);
            if response.changed() {
                self.code.retain(|digit| digit.is_ascii_digit());
            }
            if response.changed() || self.selected != previous_selection || self.scan.is_none() {
                self.prepare_phone();
            }
            let can_connect = !self.busy
                && !matches!(self.test_result, Some(OutputTest::Playing))
                && !self.phones.is_empty()
                && self.code.len() == 6
                && self.route.state.available();
            let enter = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            ui.add_space(3.0);
            let width = ui.available_width();
            let button = ui
                .with_layout(egui::Layout::top_down(egui::Align::Center), |ui| {
                    action_with_width(
                        ui,
                        language.text("连接手机"),
                        ButtonStyle::Primary,
                        can_connect,
                        width,
                    )
                })
                .inner;
            if button.clicked() || (enter && can_connect) {
                self.connect(context);
                self.code.clear();
            }
            if !self.route.state.available() {
                ui.label(
                    RichText::new(language.text(self.route.state.label()))
                        .size(13.0)
                        .color(colors.amber_text),
                );
            }
        });
    }

    fn audio_card(&mut self, ui: &mut egui::Ui) {
        let language = self.language;
        let colors = palette(ui);
        card(ui, |ui| {
            ui.label(
                RichText::new(language.text("麦克风电平"))
                    .size(19.0)
                    .strong(),
            );
            ui.add_space(7.0);
            level_bar(ui, language, language.text("手机输入"), self.peaks.phone);
            ui.add_space(7.0);
            level_bar(
                ui,
                language,
                language.text("电脑输出"),
                self.peaks.virtual_mic,
            );
            ui.add_space(10.0);
            ui.separator();
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new(language.text("输出增益")).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    badge(
                        ui,
                        &format!("+{:.0} dB", self.gain_db),
                        colors.blue_text,
                        colors.blue_soft,
                    );
                });
            });
            ui.scope(|ui| {
                ui.spacing_mut().slider_width = ui.available_width();
                ui.spacing_mut().interact_size.y = 20.0;
                let style = ui.visuals_mut();
                style.widgets.inactive.bg_fill = colors.track;
                style.widgets.inactive.fg_stroke.color = colors.blue_text;
                style.widgets.hovered.bg_fill = colors.hover;
                style.widgets.hovered.fg_stroke.color = colors.blue_text;
                style.selection.bg_fill = BLUE;
                if ui
                    .add(
                        egui::Slider::new(&mut self.gain_db, 0.0..=gain::MAX_DB)
                            .step_by(1.0)
                            .show_value(false)
                            .trailing_fill(true),
                    )
                    .changed()
                {
                    self.gain.set_decibels(self.gain_db);
                }
            });
            if self.capture.is_some() {
                ui.add_space(6.0);
                let live = self.capture == Some(Capture::Live);
                ui.horizontal_wrapped(|ui| {
                    self.recording_button(ui, recording::Kind::Audio, live);
                    let (label, style) = if self.monitoring {
                        ("停止监听", ButtonStyle::Soft)
                    } else {
                        ("输出调试", ButtonStyle::Secondary)
                    };
                    if action(ui, language.text(label), style, self.can_toggle_monitor())
                        .on_hover_text(language.text("在电脑扬声器或耳机中监听手机麦克风"))
                        .clicked()
                    {
                        self.toggle_monitor();
                    }
                });
                if let Some(message) = self.monitor_error {
                    ui.label(
                        RichText::new(language.text(message))
                            .color(colors.amber_text)
                            .size(13.0),
                    );
                }
            }
        });
    }

    fn details_card(&mut self, ui: &mut egui::Ui, context: &egui::Context, video: camera::Status) {
        let language = self.language;
        let colors = palette(ui);
        card(ui, |ui| {
            egui::CollapsingHeader::new(RichText::new(language.text("连接详情")).size(15.0).strong())
                .id_salt("connection_details")
                .show_background(false)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.add_space(5.0);
                    if self.capture.is_some() {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(language.text("摄像头信号源")).strong());
                            indicator(ui, if video.wifi { language.text("Wi‑Fi 可用") } else { language.text("Wi‑Fi 未连通") }, video.wifi);
                            if video.wifi_direct {
                                indicator(ui, language.text("点对点 Wi‑Fi 可用"), true);
                            }
                        });
                        ui.horizontal_wrapped(|ui| {
                            let sources = [
                                (camera::Preference::Auto, language.text("自动"), true),
                                (camera::Preference::Wifi, "Wi‑Fi", video.wifi),
                                (camera::Preference::DirectWifi, language.text("点对点 Wi‑Fi"), video.direct.can_select()),
                            ];
                            if let Some(source) = segmented(ui, Some(self.video_source), &sources) {
                                if let Some(commands) = &self.commands {
                                    if commands.try_send(Command::CameraSource(source)).is_ok() {
                                        self.video_source = source;
                                        self.camera_note = None;
                                    }
                                }
                            }
                            let refreshing = self.refreshing.is_some_and(|start| start.elapsed() < Duration::from_secs(2));
                            let label = if refreshing { language.text("正在检测…") } else { language.text("刷新信号源") };
                            if action(ui, label, ButtonStyle::Secondary, !refreshing).clicked() {
                                if let Some(commands) = &self.commands {
                                    if commands.try_send(Command::RefreshSources).is_ok() {
                                        self.refreshing = Some(Instant::now());
                                        self.camera_note = None;
                                    }
                                }
                            }
                        });
                        if let Some(source) = video.live {
                            ui.label(RichText::new(language.text(source.name())).size(13.0).color(colors.muted));
                        }
                        if !video.wifi_direct {
                            ui.label(RichText::new(language.text(video.direct.label())).size(13.0).color(colors.muted));
                        }
                        ui.add_space(5.0);
                        ui.separator();
                    }
                    ui.label(RichText::new(language.text(self.route.state.label())).strong());
                    if let Some(default) = &self.route.default_input {
                        ui.label(RichText::new(if language == lang::Language::Chinese { format!("系统默认输入　{default}") } else { format!("System default input · {default}") }).color(colors.muted));
                    }
                    if self.levels.source_rate > 0 {
                        let status = if language == lang::Language::Chinese {
                            format!("蓝牙麦克风 · 发送采样率 {} Hz · 实收 {} 样本/秒 · 丢包 {}",
                                self.levels.source_rate, self.levels.samples_per_second, self.levels.dropped)
                        } else {
                            format!("Bluetooth mic · {} Hz send rate · {} samples/s received · {} dropped",
                                self.levels.source_rate, self.levels.samples_per_second, self.levels.dropped)
                        };
                        ui.label(RichText::new(status).color(colors.muted));
                        if self.capture == Some(Capture::Live) && self.levels.samples_per_second == 0 {
                            ui.label(RichText::new(language.text("暂未收到手机音频包")).color(colors.amber_text));
                        }
                    }
                    if let Some(test) = self.test_result_text() { ui.label(test); }
                    ui.horizontal_wrapped(|ui| {
                        if action(ui, language.text("重新检测音频设备"), ButtonStyle::Secondary, true).clicked() {
                            self.route = sink::probe();
                        }
                        if action(ui, language.text("测试虚拟输入"), ButtonStyle::Secondary, !self.busy
                            && !matches!(self.test_result, Some(OutputTest::Playing))
                            && self.route.state.available()).clicked() {
                            self.test_output(context);
                        }
                        if action(ui, language.text("复制诊断"), ButtonStyle::Secondary, true).clicked() {
                            context.copy_text(format!(
                                "PhoneMic {} ({}/{})\n{}\n{}\n系统默认输入：{}\n{}\n{}\n输出增益：+{:.0} dB\n摄像头：{}\n{}",
                                super::release_version(),
                                std::env::consts::OS,
                                std::env::consts::ARCH,
                                self.status,
                                self.route.state.label(),
                                self.route.default_input.as_deref().unwrap_or(language.text("未知")),
                                self.levels.input_text(),
                                self.levels.output_text(),
                                self.gain_db,
                                video.live.map_or(language.text("等待画面"), camera::Source::name),
                                self.test_result_text().unwrap_or_default(),
                            ));
                        }
                    });
                });
        });
    }

    fn selected_phone(&self) -> &str {
        self.phones
            .get(self.selected)
            .map_or(self.language.text("请选择手机"), |phone| {
                phone.0.as_str()
            })
    }

    fn update_preview(&mut self, context: &egui::Context, video: camera::Status) {
        if video.live.is_none() {
            self.preview = None;
            return;
        }
        let Some(frame) = self.camera.take_frame() else {
            return;
        };
        let Some(pixels) = camera::decode(frame) else {
            return;
        };
        let size = [pixels.width() as usize, pixels.height() as usize];
        let image = egui::ColorImage::from_rgba_unmultiplied(size, pixels.as_raw());
        if let Some(texture) = &mut self.preview {
            texture.set(image, egui::TextureOptions::LINEAR);
        } else {
            self.preview =
                Some(context.load_texture("PhoneMicCamera", image, egui::TextureOptions::LINEAR));
        }
    }

    fn camera_card(&mut self, ui: &mut egui::Ui, video: camera::Status) {
        let language = self.language;
        let colors = palette(ui);
        let wifi_ready = video.wifi_ready(self.video_source);
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(language.text("摄像头")).size(19.0).strong());
                if let Some(source) = video.live {
                    let mut label = language.text(source.name()).to_owned();
                    if let Some(texture) = &self.preview {
                        let [width, height] = texture.size();
                        label.push_str(&format!(" · {width}×{height}"));
                    }
                    if let Some(fps) = video.fps {
                        label.push_str(&if fps < 2.0 {
                            format!(" · {fps:.1} fps")
                        } else {
                            format!(" · {fps:.0} fps")
                        });
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        badge(ui, &label, colors.green_text, colors.green_soft);
                    });
                }
            });
            ui.add_space(5.0);
            let width = ui.available_width();
            let (stage, _) =
                ui.allocate_exact_size(egui::vec2(width, width * 9.0 / 16.0), egui::Sense::hover());
            let paint = ui.painter();
            paint.rect_filled(stage, 14.0, colors.video);
            if let Some(texture) = self
                .preview
                .as_ref()
                .filter(|_| wifi_ready && self.pending_lens.is_none())
            {
                let size = texture.size_vec2();
                let width = (size.y * 16.0 / (size.x * 9.0)).min(1.0);
                let height = (size.x * 9.0 / (size.y * 16.0)).min(1.0);
                let crop =
                    egui::Rect::from_center_size(egui::pos2(0.5, 0.5), egui::vec2(width, height));
                ui.put(
                    stage,
                    egui::Image::new((texture.id(), stage.size()))
                        .uv(crop)
                        .corner_radius(14),
                );
            } else {
                let label = if !wifi_ready {
                    language.text("摄像头需要 Wi‑Fi 连接")
                } else if self.pending_lens.is_some() {
                    language.text("正在切换镜头…")
                } else if video.lens.is_some() {
                    language.text("正在接收画面…")
                } else {
                    language.text("请在手机端开启摄像头")
                };
                video_glyph(
                    paint,
                    stage.center() - egui::vec2(0.0, 15.0),
                    colors.video_text,
                );
                paint.text(
                    stage.center() + egui::vec2(0.0, 17.0),
                    egui::Align2::CENTER_CENTER,
                    label,
                    FontId::proportional(14.0),
                    colors.video_text,
                );
            }
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                let enabled = wifi_ready && video.lens.is_some() && self.pending_lens.is_none();
                let lenses = [
                    (
                        camera::Lens::Front,
                        language.text("前置"),
                        enabled && video.lenses & camera::Lens::Front.bit() != 0,
                    ),
                    (
                        camera::Lens::Rear,
                        language.text("后置"),
                        enabled && video.lenses & camera::Lens::Rear.bit() != 0,
                    ),
                ];
                let current = self.pending_lens.map(|(lens, _)| lens).or(video.lens);
                if let Some(lens) = segmented(ui, current, &lenses) {
                    if let Some(commands) = &self.commands {
                        if commands.try_send(Command::CameraLens(lens)).is_ok() {
                            self.pending_lens = Some((lens, Instant::now()));
                            self.camera_note = None;
                        }
                    }
                }
                self.recording_button(
                    ui,
                    recording::Kind::Video,
                    wifi_ready && video.live.is_some() && self.preview.is_some(),
                );
            });
            if let Some(message) = self.camera_note {
                ui.label(
                    RichText::new(language.text(message))
                        .color(colors.amber_text)
                        .size(13.0),
                );
            }
        });
    }

    fn recording_button(&mut self, ui: &mut egui::Ui, kind: recording::Kind, available: bool) {
        let active = self.camera.recordings.active(kind);
        let saving = !active && self.recording_tasks[kind.index()].is_some();
        let label = if saving {
            "正在保存…"
        } else {
            match (kind, active) {
                (recording::Kind::Audio, false) => "录制音频",
                (recording::Kind::Audio, true) => "停止录音",
                (recording::Kind::Video, false) => "录制视频",
                (recording::Kind::Video, true) => "停止录像",
            }
        };
        let style = if active {
            ButtonStyle::Primary
        } else {
            ButtonStyle::Secondary
        };
        if action(
            ui,
            self.language.text(label),
            style,
            !saving && (active || available),
        )
        .clicked()
        {
            if active {
                self.camera.recordings.stop(kind);
            } else {
                match self.camera.recordings.start(kind) {
                    Ok(task) => {
                        self.last_recording = None;
                        self.recording_tasks[kind.index()] = Some(task);
                    }
                    Err(error) => self.last_recording = Some(Err(format!("{error:#}"))),
                }
            }
        }
    }

    fn recording_result(&self, ui: &mut egui::Ui) {
        let Some(result) = &self.last_recording else {
            return;
        };
        card(ui, |ui| match result {
            Ok(saved) => {
                ui.horizontal_wrapped(|ui| {
                    ui.label(self.language.text("录制已保存"));
                    if let Some(name) = saved.path.file_name() {
                        ui.label(name.to_string_lossy());
                    }
                    if action(
                        ui,
                        self.language.text("打开文件夹"),
                        ButtonStyle::Secondary,
                        true,
                    )
                    .clicked()
                    {
                        recording::show_folder(&saved.path);
                    }
                });
                if saved.skipped > 0 {
                    ui.label(
                        self.language
                            .text("磁盘写入跟不上，录制缺少部分画面或声音。"),
                    );
                }
            }
            Err(error) => {
                ui.label(self.language.message(error));
            }
        });
    }

    fn update_peaks(&mut self, peaks: Peaks) {
        self.peaks.phone = peaks.phone.max(self.peaks.phone * 0.65);
        self.peaks.virtual_mic = peaks.virtual_mic.max(self.peaks.virtual_mic * 0.65);
    }

    fn scan(&mut self, context: &egui::Context) {
        self.preparation = None;
        self.phones.clear();
        self.selected = 0;
        self.status = "正在搜索附近的 PhoneMic 手机…".into();
        let sender = self.sender.clone();
        let repaint = context.clone();
        let adapter = self.adapter.clone();
        let (stop, cancelled) = oneshot::channel();
        let (finished, done) = watch::channel(false);
        self.scan = Some(Scan {
            stop: Some(stop),
            done,
        });
        self.runtime.spawn(async move {
            let mut cancel = cancelled.map(|_| ());
            let result = async {
                let adapter = tokio::time::timeout(
                    Duration::from_secs(5),
                    adapter.get_or_try_init(super::system_adapter),
                )
                .await
                .map_err(|_| anyhow::anyhow!("系统蓝牙未响应，请重新搜索。"))??;
                ble::discover(
                    adapter,
                    |name, phone| {
                        let _ = sender.send(Notice::PhoneFound(name, phone));
                        repaint.request_repaint();
                    },
                    &mut cancel,
                )
                .await
            }
            .await;
            let _ = finished.send(true);
            let _ = sender.send(Notice::ScanFinished(result));
            repaint.request_repaint();
        });
    }

    fn stop_scan(&mut self) -> Option<watch::Receiver<bool>> {
        let scan = self.scan.as_mut()?;
        if let Some(stop) = scan.stop.take() {
            let _ = stop.send(());
        }
        Some(scan.done.clone())
    }

    fn prepare_phone(&mut self) {
        let Some((_, phone)) = self
            .phones
            .get(self.selected)
            .filter(|_| !self.code.is_empty())
        else {
            self.preparation = None;
            return;
        };
        if !self.route.state.available()
            || self.busy
            || self
                .preparation
                .as_ref()
                .is_some_and(|setup| setup.id == phone.id())
        {
            return;
        }
        let phone = phone.clone();
        let scan = self.stop_scan();
        self.preparation = Some(ble::Preparation::start(&self.runtime, phone, scan));
    }

    fn connect(&mut self, context: &egui::Context) {
        let Some(adapter) = self.adapter.get().cloned() else {
            return;
        };
        let phone = self.phones[self.selected].1.clone();
        let target = ConnectionTarget {
            preparation: self
                .preparation
                .take()
                .filter(|setup| setup.id == phone.id()),
            scan: self.stop_scan(),
            adapter,
            phone,
        };
        let code = self.code.clone();
        let gain = self.gain.clone();
        let camera = Arc::clone(&self.camera);
        camera.clear();
        self.video_source = camera::Preference::Auto;
        self.preview = None;
        let sender = self.sender.clone();
        let repaint = context.clone();
        let runtime = self.runtime.clone();
        let (stop, cancel) = oneshot::channel();
        let (commands, receiver) = async_mpsc::channel(2);
        self.stop = Some(stop);
        self.commands = Some(commands);
        self.busy = true;
        self.status = "正在连接…".into();
        self.levels = Levels::default();
        self.peaks = Peaks::default();
        thread::spawn(move || {
            let mut cancel = cancel.map(|_| ());
            let result = runtime.block_on(super::connect(
                target,
                &code,
                &gain,
                camera,
                receiver,
                |message| {
                    let _ = sender.send(Notice::Connection(message));
                    repaint.request_repaint();
                },
                &mut cancel,
            ));
            let _ = sender.send(Notice::Closed(result));
            repaint.request_repaint();
        });
    }

    fn test_result_text(&self) -> Option<String> {
        match self.test_result.as_ref()? {
            OutputTest::Playing => Some(
                self.language
                    .text("正在发送 3 秒测试音。请观察电脑输出电平。")
                    .to_owned(),
            ),
            OutputTest::Complete(frames, peak) => {
                let peak = super::dbfs(*peak);
                let text = if self.language == lang::Language::Chinese {
                    format!("已向 PhoneMic 送出 {frames} 帧测试音，峰值 {peak}。")
                } else {
                    format!(
                        "Played {frames} test frames through PhoneMic. Peak {}.",
                        self.language.text(&peak)
                    )
                };
                Some(text)
            }
            OutputTest::Failed(error) => Some(self.language.message(error)),
        }
    }

    fn test_output(&mut self, context: &egui::Context) {
        self.test_result = Some(OutputTest::Playing);
        let runtime = self.runtime.clone();
        let sender = self.sender.clone();
        let repaint = context.clone();
        thread::spawn(move || {
            let result = runtime.block_on(super::test_output(|peak| {
                let _ = sender.send(Notice::TestPeak(peak));
                repaint.request_repaint();
            }));
            let _ = sender.send(Notice::OutputTest(result));
            repaint.request_repaint();
        });
    }
}

impl Drop for PhoneMic {
    fn drop(&mut self) {
        self.camera.recordings.stop_all();
        for task in self.recording_tasks.iter_mut().filter_map(Option::take) {
            let _ = task.join();
        }
    }
}

#[derive(Clone, Copy)]
struct Palette {
    background: Color32,
    surface: Color32,
    text: Color32,
    muted: Color32,
    line: Color32,
    edge: Color32,
    inset: Color32,
    hover: Color32,
    track: Color32,
    blue_text: Color32,
    blue_soft: Color32,
    green_text: Color32,
    green_soft: Color32,
    amber_text: Color32,
    amber_soft: Color32,
    video: Color32,
    video_text: Color32,
}

impl Palette {
    fn for_mode(dark: bool) -> Self {
        let rgb = Color32::from_rgb;
        if dark {
            Self {
                background: rgb(21, 24, 32),
                surface: rgb(29, 33, 42),
                text: rgb(235, 238, 244),
                muted: rgb(166, 177, 197),
                line: rgb(51, 58, 73),
                edge: rgb(76, 88, 115),
                inset: rgb(39, 44, 56),
                hover: rgb(47, 55, 73),
                track: rgb(50, 58, 74),
                blue_text: rgb(158, 184, 255),
                blue_soft: rgb(44, 60, 106),
                green_text: rgb(112, 230, 175),
                green_soft: rgb(32, 71, 61),
                amber_text: rgb(253, 204, 137),
                amber_soft: rgb(72, 55, 40),
                video: rgb(17, 20, 29),
                video_text: rgb(172, 183, 203),
            }
        } else {
            Self {
                background: rgb(245, 247, 251),
                surface: Color32::WHITE,
                text: rgb(24, 33, 52),
                muted: rgb(84, 99, 122),
                line: rgb(226, 232, 242),
                edge: rgb(194, 207, 230),
                inset: rgb(246, 248, 252),
                hover: rgb(236, 241, 250),
                track: rgb(231, 237, 247),
                blue_text: rgb(43, 78, 180),
                blue_soft: rgb(235, 241, 255),
                green_text: rgb(26, 114, 78),
                green_soft: rgb(229, 246, 237),
                amber_text: rgb(133, 82, 13),
                amber_soft: rgb(255, 242, 221),
                video: rgb(28, 35, 51),
                video_text: rgb(202, 212, 231),
            }
        }
    }
}

fn palette(ui: &egui::Ui) -> Palette {
    Palette::for_mode(ui.visuals().dark_mode)
}

fn card(ui: &mut egui::Ui, content: impl FnOnce(&mut egui::Ui)) {
    let colors = palette(ui);
    let frame = egui::Frame::new()
        .fill(colors.surface)
        .stroke(Stroke::new(1.0_f32, colors.line))
        .corner_radius(20)
        .shadow(egui::epaint::Shadow {
            offset: [0, 2],
            blur: 12,
            spread: 0,
            color: Color32::from_black_alpha(if ui.visuals().dark_mode { 35 } else { 9 }),
        })
        .inner_margin(egui::Margin::symmetric(18, 16));
    let width = ui.available_width() - frame.total_margin().sum().x;
    frame.show(ui, |ui| {
        ui.set_width(width);
        content(ui);
    });
}

#[derive(Clone, Copy)]
enum ButtonStyle {
    Primary,
    Secondary,
    Soft,
    Bare,
}

fn action(ui: &mut egui::Ui, label: &str, style: ButtonStyle, enabled: bool) -> egui::Response {
    action_with_width(ui, label, style, enabled, 0.0)
}

fn action_with_width(
    ui: &mut egui::Ui,
    label: &str,
    style: ButtonStyle,
    enabled: bool,
    width: f32,
) -> egui::Response {
    let colors = palette(ui);
    let (foreground, normal, hover, edge, height) = match style {
        ButtonStyle::Primary => (
            Color32::WHITE,
            BLUE,
            Color32::from_rgb(34, 68, 181),
            BLUE,
            40.0,
        ),
        ButtonStyle::Secondary => (colors.text, colors.inset, colors.hover, colors.line, 36.0),
        ButtonStyle::Soft => (
            colors.blue_text,
            colors.blue_soft,
            colors.hover,
            colors.blue_soft,
            36.0,
        ),
        ButtonStyle::Bare => (
            colors.muted,
            Color32::TRANSPARENT,
            colors.hover,
            Color32::TRANSPARENT,
            30.0,
        ),
    };
    let (foreground, normal, edge) = if enabled {
        (foreground, normal, edge)
    } else {
        (colors.muted, colors.inset, colors.line)
    };
    ui.scope(|ui| {
        let visuals = ui.visuals_mut();
        visuals.widgets.inactive.weak_bg_fill = normal;
        visuals.widgets.inactive.bg_stroke.color = edge;
        visuals.widgets.hovered.weak_bg_fill = hover;
        visuals.widgets.hovered.bg_stroke.color = edge;
        visuals.widgets.active.weak_bg_fill = hover;
        visuals.widgets.active.bg_stroke.color = colors.blue_text;
        ui.add_enabled(
            enabled,
            egui::Button::new(RichText::new(label).color(foreground).size(13.0).strong())
                .corner_radius(10)
                .min_size(egui::vec2(width, height)),
        )
    })
    .inner
}

fn badge(ui: &mut egui::Ui, label: &str, ink: Color32, fill: Color32) {
    egui::Frame::new()
        .fill(fill)
        .inner_margin(egui::Margin::symmetric(10, 4))
        .corner_radius(20)
        .show(ui, |ui| {
            ui.label(RichText::new(label).size(12.0).color(ink).strong());
        });
}

fn indicator(ui: &mut egui::Ui, label: &str, ready: bool) {
    let colors = palette(ui);
    let (ink, fill) = if ready {
        (colors.green_text, colors.green_soft)
    } else {
        (colors.muted, colors.inset)
    };
    badge(ui, label, ink, fill);
}

fn segmented<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    selected: Option<T>,
    items: &[(T, &str, bool)],
) -> Option<T> {
    let colors = palette(ui);
    egui::Frame::new()
        .fill(colors.inset)
        .stroke(Stroke::new(1.0_f32, colors.line))
        .inner_margin(egui::Margin::same(3))
        .corner_radius(13)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                ui.spacing_mut().interact_size.y = 28.0;
                let mut changed = None;
                for (value, label, enabled) in items {
                    let style = if selected == Some(*value) {
                        ButtonStyle::Soft
                    } else {
                        ButtonStyle::Bare
                    };
                    if action_with_width(ui, label, style, *enabled, 50.0).clicked()
                        && selected != Some(*value)
                    {
                        changed = Some(*value);
                    }
                }
                changed
            })
            .inner
        })
        .inner
}

fn video_glyph(paint: &egui::Painter, center: egui::Pos2, color: Color32) {
    let body = egui::Rect::from_center_size(center - egui::vec2(3.0, 0.0), egui::vec2(20.0, 15.0));
    let stroke = Stroke::new(1.5_f32, color);
    paint.rect_stroke(body, 4.0, stroke, egui::StrokeKind::Inside);
    paint.add(egui::Shape::line(
        vec![
            egui::pos2(body.right(), center.y - 2.0),
            center + egui::vec2(14.0, -6.0),
            center + egui::vec2(14.0, 6.0),
            egui::pos2(body.right(), center.y + 2.0),
        ],
        stroke,
    ));
}

fn level_bar(ui: &mut egui::Ui, language: lang::Language, title: &str, peak: f32) {
    let colors = palette(ui);
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).size(13.0).strong());
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                RichText::new(language.text(&super::dbfs(peak)))
                    .size(12.0)
                    .color(colors.muted),
            );
        });
    });
    let (track, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 10.0), egui::Sense::hover());
    let fraction = (1.0 + peak.max(0.001).log10() / 3.0).clamp(0.0, 1.0);
    let bars = 26;
    let step = track.width() / bars as f32;
    let base = Color32::from_rgb(93, 139, 240);
    let strong = Color32::from_rgb(64, 106, 226);
    for index in 0..bars {
        let pos = index as f32 / bars as f32;
        let strength = ((fraction - pos) * bars as f32).clamp(0.0, 1.0);
        let color = if index >= bars - 3 {
            Color32::from_rgb(214, 143, 57)
        } else {
            base.lerp_to_gamma(strong, pos)
        };
        let bar = egui::Rect::from_min_size(
            egui::pos2(track.left() + index as f32 * step, track.top()),
            egui::vec2((step - 2.0).max(1.0), track.height()),
        );
        ui.painter()
            .rect_filled(bar, 2.0, colors.track.lerp_to_gamma(color, strength));
    }
}
