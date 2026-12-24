use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use eframe::egui::{self, Color32, RichText, Stroke, Ui};

use crate::{
    connection::CanConnection,
    field::{Field, ModuleId},
    firmware::{Event, FirmwareTab},
    live::Values,
    monitor::Monitor,
    operation::Operation,
};

pub const ACCENT: Color32 = Color32::from_rgb(0, 170, 212);
pub const MUTED: Color32 = Color32::from_rgb(157, 170, 185);
pub const ACTIVE: Color32 = Color32::from_rgb(106, 211, 157);
const BORDER: Color32 = Color32::from_rgb(52, 65, 78);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Operation,
    GroupMonitor,
    ModuleDetail,
    Firmware,
    ArbitraryWaveform,
    Settings,
}

impl Tab {
    const ALL: [Self; 6] = [
        Self::Operation,
        Self::GroupMonitor,
        Self::ModuleDetail,
        Self::Firmware,
        Self::ArbitraryWaveform,
        Self::Settings,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Operation => "Operation",
            Self::GroupMonitor => "Group Monitor",
            Self::ModuleDetail => "Module Detail",
            Self::Firmware => "Firmware",
            Self::ArbitraryWaveform => "Arbitrary Waveform",
            Self::Settings => "Settings",
        }
    }
}

pub struct Controller {
    tab: Tab,
    field: Field,
    operation: Operation,
    connection: CanConnection,
    live_field: Field,
    live_operation: Operation,
    live_readings: BTreeMap<ModuleId, Values>,
    firmware: FirmwareTab,
    monitor: Monitor,
    live_monitor: Monitor,
    epoch: Instant,
    live_epoch: Instant,
}

impl Controller {
    pub fn new(ctx: &egui::Context) -> Self {
        egui_extras::install_image_loaders(ctx);
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = Color32::from_rgb(22, 28, 35);
        visuals.faint_bg_color = Color32::from_rgb(29, 37, 46);
        visuals.extreme_bg_color = Color32::from_rgb(15, 20, 26);
        visuals.widgets.inactive.bg_fill = Color32::from_rgb(37, 48, 59);
        visuals.widgets.inactive.weak_bg_fill = visuals.widgets.inactive.bg_fill;
        visuals.widgets.hovered.bg_fill = Color32::from_rgb(48, 64, 77);
        visuals.widgets.hovered.weak_bg_fill = visuals.widgets.hovered.bg_fill;
        visuals.selection.bg_fill = Color32::from_rgb(19, 62, 77);
        visuals.selection.stroke = Stroke::new(1.0, ACCENT);
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
        ctx.set_theme(egui::Theme::Dark);
        ctx.set_visuals(visuals);

        Self {
            tab: Tab::Operation,
            field: Field::simulated(12),
            operation: Operation::default(),
            connection: CanConnection::default(),
            live_field: Field::simulated(0),
            live_operation: Operation::default(),
            live_readings: BTreeMap::new(),
            firmware: FirmwareTab::default(),
            monitor: Monitor::default(),
            live_monitor: Monitor::default(),
            epoch: Instant::now(),
            live_epoch: Instant::now(),
        }
    }

    fn header(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            for tab in Tab::ALL {
                ui.selectable_value(&mut self.tab, tab, tab.label());
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add(
                    egui::Image::new(egui::include_image!("../assets/Logo3_dark.svg"))
                        .fit_to_exact_size(egui::vec2(91.0, 30.0)),
                );
                ui.add_space(6.0);
                if ui
                    .selectable_label(false, RichText::new(self.connection.label()).color(ACCENT))
                    .on_hover_text(self.connection.description())
                    .clicked()
                {
                    self.tab = Tab::Settings;
                }
                if self.tab != Tab::Firmware
                    && self.connection.connected()
                    && self.connection.catching()
                    && ui
                        .small_button("Catch ON")
                        .on_hover_text("Firmware Catch Bootloader is active")
                        .clicked()
                {
                    self.tab = Tab::Firmware;
                }
            });
        });
    }

    fn settings(&mut self, ui: &mut Ui) {
        ui.heading("Settings");
        ui.add_space(8.0);
        let configuration = self.connection.configuration();
        self.connection.settings(
            ui,
            self.firmware.busy(),
            self.live_operation.control_active(&self.live_field),
        );
        if self.connection.configuration() != configuration {
            self.live_field = Field::simulated(0);
            self.live_operation = Operation::default();
            self.live_readings.clear();
            self.live_monitor = Monitor::default();
            self.live_epoch = Instant::now();
        }
        if self.connection.is_simulation() {
            ui.separator();
            ui.strong("Simulation");
            ui.label("Loading a scenario clears the simulated groups and setpoints.");
            ui.horizontal(|ui| {
                for count in [12, 128] {
                    if ui.button(format!("Load {count} modules")).clicked() {
                        self.field = Field::simulated(count);
                        self.operation = Operation::default();
                        self.monitor = Monitor::default();
                        self.epoch = Instant::now();
                        self.tab = Tab::Operation;
                    }
                }
            });
        }
    }
}

impl eframe::App for Controller {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        for event in self.connection.poll() {
            self.live_operation.on_event(&mut self.live_field, &event);
            if matches!(event, Event::Disconnected(_)) && !self.connection.is_simulation() {
                self.live_monitor
                    .mark_gap(self.live_epoch.elapsed().as_secs_f64());
            }
            self.firmware.on_event(event, &self.connection);
        }
        self.firmware.guard_close(ctx);
        if self.connection.connected()
            && self.live_operation.control_active(&self.live_field)
            && ctx.input(|input| input.viewport().close_requested())
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.live_operation.ask_off_before_close();
            self.tab = Tab::Operation;
        }
        if self.connection.is_simulation() {
            self.monitor
                .record(&self.field, 75.0 + self.epoch.elapsed().as_secs_f64());
        } else {
            self.live_readings = self.connection.snapshot();
            self.live_monitor
                .record_live(&self.live_readings, self.live_epoch.elapsed().as_secs_f64());
            for &id in self.live_readings.keys() {
                self.live_field.discover(id);
            }
        }
        ctx.request_repaint_after(Duration::from_millis(100));
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        egui::Panel::top("navigation").show(ui, |ui| self.header(ui));
        match self.tab {
            Tab::Operation if self.connection.is_simulation() => self.operation.show_simulation(
                ui,
                &mut self.field,
                75.0 + self.epoch.elapsed().as_secs_f64(),
            ),
            Tab::Operation => self.live_operation.show_live(
                ui,
                &mut self.live_field,
                &self.live_readings,
                &self.connection,
                self.firmware.busy(),
            ),
            Tab::GroupMonitor => {
                egui::CentralPanel::default().show(ui, |ui| {
                    if self.connection.is_simulation() {
                        self.monitor.show_simulation(
                            ui,
                            &self.field,
                            75.0 + self.epoch.elapsed().as_secs_f64(),
                        );
                    } else {
                        self.live_monitor
                            .show(ui, &self.live_field, &self.live_readings);
                    }
                });
            }
            Tab::Firmware => {
                egui::CentralPanel::default().show(ui, |ui| {
                    self.firmware.show(
                        ui,
                        &mut self.connection,
                        self.live_operation.control_active(&self.live_field),
                    )
                });
            }
            Tab::Settings => {
                egui::CentralPanel::default().show(ui, |ui| self.settings(ui));
            }
            tab => {
                egui::CentralPanel::default().show(ui, |ui| {
                    ui.heading(tab.label());
                    ui.label(RichText::new(match tab {
                        Tab::ModuleDetail => "Individual CAN parameters are planned for this tab.",
                        Tab::ArbitraryWaveform => "Waveform editing, playback and CAN triggering are planned for this tab.",
                        _ => unreachable!(),
                    }).color(MUTED));
                });
            }
        }
    }
}
