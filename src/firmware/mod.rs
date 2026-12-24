mod bus;
mod image;
mod protocol;

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::Arc,
    time::Instant,
};

use eframe::egui::{self, RichText, Ui};
use egui_extras::{Column, TableBuilder};

use crate::{
    app::{ACCENT, ACTIVE, MUTED},
    connection::CanConnection,
};
pub use bus::{Adapter, Bitrate};
use image::Image;
use protocol::{Action, Metadata, Phase};
pub use protocol::{Event, Job, Session};

struct Row {
    phase: Phase,
    metadata: Metadata,
}

struct Loaded {
    name: String,
    image: Arc<Image>,
}

impl Loaded {
    fn summary(&self) -> String {
        format!(
            "{} · {} sectors · CRC32 {:08X}",
            self.name,
            self.image.sectors.len(),
            self.image.crc
        )
    }
}

enum Confirmation {
    Scan,
    Batch(Action, Vec<u8>),
}

pub struct FirmwareTab {
    busy: bool,
    stopping: bool,
    image: Option<Loaded>,
    rows: BTreeMap<u8, Row>,
    selected: BTreeSet<u8>,
    confirm: Option<Confirmation>,
    log: Vec<String>,
    opened: Instant,
    last_note: String,
}

impl Default for FirmwareTab {
    fn default() -> Self {
        Self {
            busy: false,
            stopping: false,
            image: None,
            rows: BTreeMap::new(),
            selected: BTreeSet::new(),
            confirm: None,
            log: Vec::new(),
            opened: Instant::now(),
            last_note: "Connect and enable Catch Bootloader before powering the modules.".into(),
        }
    }
}

impl FirmwareTab {
    pub fn busy(&self) -> bool {
        self.busy
    }

    pub fn on_event(&mut self, event: Event, connection: &CanConnection) {
        match event {
            Event::Connected => {
                self.rows.clear();
                self.selected.clear();
                self.note(format!("Connected · {}", connection.description()));
            }
            Event::Row(rotary, phase, metadata) => {
                if !matches!(phase, Phase::Writing { .. }) {
                    self.note(format!("Rotary {rotary} · {}", phase.label()));
                }
                let row = self.rows.entry(rotary).or_insert(Row {
                    phase: Phase::Announced,
                    metadata: Metadata::default(),
                });
                row.phase = phase;
                if let Some(metadata) = metadata {
                    row.metadata = metadata;
                }
            }
            Event::Finished => {
                if self.stopping {
                    self.note("Job stopped at a command or sector boundary.".into());
                }
                self.busy = false;
                self.stopping = false;
            }
            Event::Disconnected(message) => {
                self.busy = false;
                self.stopping = false;
                self.confirm = None;
                self.note(message);
            }
            Event::ControlSent(_) => {}
        }
    }

    pub fn guard_close(&mut self, ctx: &egui::Context) {
        if self.busy && ctx.input(|input| input.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.note(
                "Stop the active firmware job and wait for it to finish before closing.".into(),
            );
        }
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        connection: &mut CanConnection,
        output_control_active: bool,
    ) {
        let editable = !self.busy && self.confirm.is_none() && !output_control_active;
        let ready = editable && connection.connected();
        self.connection_bar(ui, editable, connection);
        if output_control_active {
            ui.label("Send Off for controlled groups in Operation before starting firmware jobs.");
        }
        ui.separator();

        if editable {
            self.accept_drop(ui);
        }
        ui.horizontal_wrapped(|ui| {
            #[cfg(windows)]
            if ui
                .add_enabled(editable, egui::Button::new("Browse Intel HEX…"))
                .clicked()
                && let Some(file) = rfd::FileDialog::new()
                    .add_filter("Intel HEX", &["hex", "ihex"])
                    .pick_file()
            {
                self.load_file(&file);
            }
            if let Some(image) = &self.image {
                ui.label(image.summary());
                if ui
                    .add_enabled(editable, egui::Button::new("Clear image"))
                    .clicked()
                {
                    self.image = None;
                }
            } else {
                ui.label(RichText::new("Drop an Intel HEX file here.").color(MUTED));
            }
        });

        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    ready && !self.rows.is_empty(),
                    egui::Button::new("Select all"),
                )
                .clicked()
            {
                self.selected = self.rows.keys().copied().collect();
            }
            if ui
                .add_enabled(
                    editable && !self.selected.is_empty(),
                    egui::Button::new("Clear selection"),
                )
                .clicked()
            {
                self.selected.clear();
            }
            ui.label(format!("{} selected", self.selected.len()));
            ui.separator();
            for action in Action::ALL {
                let available = ready
                    && !self.selected.is_empty()
                    && (action != Action::Update || self.image.is_some());
                if ui
                    .add_enabled(
                        available,
                        egui::Button::new(format!("{} selected", action.label())),
                    )
                    .clicked()
                {
                    self.request_action(
                        action,
                        self.selected.iter().copied().collect(),
                        connection,
                    );
                }
            }
            if ui
                .add_enabled(self.busy && !self.stopping, egui::Button::new("Stop"))
                .clicked()
            {
                connection.set_stop(true);
                self.stopping = true;
                self.note("Stop requested · waiting for the current command or sector.".into());
            }
        });
        if !output_control_active {
            self.confirmation(ui, connection);
        }
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(&self.last_note).color(MUTED));
            #[cfg(windows)]
            if ui
                .add_enabled(!self.log.is_empty(), egui::Button::new("Save log…"))
                .clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .set_file_name("HPDCI-FieldBoot.txt")
                    .add_filter("Text log", &["txt"])
                    .save_file()
            {
                match std::fs::write(path, self.log.join("\r\n")) {
                    Ok(()) => self.note("Log saved.".into()),
                    Err(error) => self.note(format!("Could not save log: {error}")),
                }
            }
        });
        self.table(
            ui,
            ready && self.confirm.is_none() && !self.busy,
            connection,
        );
    }

    fn connection_bar(&mut self, ui: &mut Ui, editable: bool, connection: &mut CanConnection) {
        ui.horizontal_wrapped(|ui| {
            if connection.connected() {
                ui.label(RichText::new(connection.description()).color(MUTED));
            } else {
                ui.label(RichText::new("Connect in Settings.").color(MUTED));
            }
            let label = if connection.catching() { "Catch Bootloader: ON" } else { "Catch Bootloader: OFF" };
            let mut toggle = egui::Button::new(RichText::new(label).strong());
            if connection.catching() {
                toggle = egui::Button::new(RichText::new(label).strong().color(egui::Color32::BLACK))
                    .fill(ACCENT);
            }
            if ui.add(toggle).on_hover_text(
                "Stays on until switched off. Every new announcement is held while connected. Turning it off leaves previously held bootloaders in place."
            ).clicked() {
                connection.toggle_catch();
                self.note(if connection.catching() { "Catch Bootloader enabled." } else { "Catch Bootloader disabled." }.into());
            }
            let can_issue = connection.connected() && editable;
            if ui.add_enabled(can_issue, egui::Button::new("Scan 0–203")).clicked() {
                self.confirm = Some(Confirmation::Scan);
            }
            if connection.is_simulation()
                && ui.add_enabled(can_issue, egui::Button::new("Simulate power")).clicked()
                && self.send(Job::Power, connection)
            {
                self.note("Simulated power-up for rotary addresses 1–5.".into());
            }
        });
    }

    fn table(&mut self, ui: &mut Ui, editable: bool, connection: &CanConnection) {
        if self.rows.is_empty() {
            ui.label(RichText::new("No bootloaders detected.").color(MUTED));
        }
        let mut row_action = None;
        const COLS: [(&str, f32); 9] = [
            ("", 25.0),
            ("Rotary", 55.0),
            ("Boot", 77.0),
            ("App", 77.0),
            ("HW rev", 55.0),
            ("Serial", 73.0),
            ("App CRC", 85.0),
            ("Status", 240.0),
            ("Actions", 216.0),
        ];
        let height = (ui.available_height() - 42.0).max(70.0);
        egui::ScrollArea::horizontal()
            .id_salt("firmware_columns")
            .show(ui, |ui| {
                let total_width = COLS.iter().map(|(_, width)| width).sum::<f32>()
                    + COLS.len() as f32 * ui.spacing().item_spacing.x
                    + 16.0;
                ui.set_min_width(total_width);
                let mut table = TableBuilder::new(ui)
                    .striped(true)
                    .max_scroll_height(height)
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center));
                for (_, width) in COLS {
                    table = table.column(Column::exact(width).clip(true));
                }
                let rows: Vec<_> = self.rows.iter().collect();
                table
                    .header(25.0, |mut header| {
                        for (title, _) in COLS {
                            header.col(|ui| {
                                ui.strong(title);
                            });
                        }
                    })
                    .body(|body| {
                        body.rows(26.0, rows.len(), |mut table_row| {
                            let (&rotary, row) = rows[table_row.index()];
                            let mut selected = self.selected.contains(&rotary);
                            table_row.set_selected(selected);
                            table_row.col(|ui| {
                                if ui
                                    .add_enabled(
                                        editable,
                                        egui::Checkbox::without_text(&mut selected),
                                    )
                                    .changed()
                                {
                                    if selected {
                                        self.selected.insert(rotary);
                                    } else {
                                        self.selected.remove(&rotary);
                                    }
                                }
                            });
                            table_row.col(|ui| {
                                ui.monospace(rotary.to_string());
                            });
                            for (index, value) in row.metadata.values.into_iter().enumerate() {
                                table_row.col(|ui| {
                                    ui.monospace(format_metadata(index, value));
                                });
                            }
                            table_row.col(|ui| match &row.phase {
                                Phase::Writing { done, total } => {
                                    ui.add(
                                        egui::ProgressBar::new(*done as f32 / *total as f32)
                                            .desired_width(200.0)
                                            .text(format!("{done}/{total} sectors")),
                                    );
                                }
                                phase => {
                                    let color = match phase {
                                        Phase::Failed(_) => ui.visuals().error_fg_color,
                                        Phase::Verified | Phase::BlocksAck => ACTIVE,
                                        Phase::Ready | Phase::Legacy | Phase::Catching => ACCENT,
                                        _ => MUTED,
                                    };
                                    let label = phase.label();
                                    ui.label(RichText::new(&label).color(color))
                                        .on_hover_text(label);
                                }
                            });
                            table_row.col(|ui| {
                                for action in Action::ALL {
                                    let available = editable
                                        && (action != Action::Update || self.image.is_some());
                                    if ui
                                        .add_enabled(
                                            available,
                                            egui::Button::new(action.label()).small(),
                                        )
                                        .clicked()
                                    {
                                        row_action = Some((action, rotary));
                                    }
                                }
                            });
                        });
                    });
            });
        if let Some((action, rotary)) = row_action {
            self.request_action(action, vec![rotary], connection);
        }
    }

    fn request_action(&mut self, action: Action, targets: Vec<u8>, connection: &CanConnection) {
        if action == Action::Info {
            self.start_batch(action, targets, connection);
        } else {
            self.confirm = Some(Confirmation::Batch(action, targets));
        }
    }

    fn confirmation(&mut self, ui: &mut Ui, connection: &CanConnection) {
        let Some(confirm) = &self.confirm else { return };
        let mut apply = false;
        let mut cancel = false;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            match confirm {
                Confirmation::Scan => {
                    ui.strong("Scan the CAN bus?");
                    ui.label("The scan sends PING to rotary addresses 0–203 and can hold starting bootloaders even when Catch Bootloader is off.");
                }
                Confirmation::Batch(action, targets) => {
                    ui.strong(format!("{} {} module(s) on {}?", action.label(), targets.len(), connection.description()));
                    ui.label(format!("Rotary: {}", rotary_list(targets)));
                    if *action == Action::Start {
                        ui.label("Send the application jump command.");
                    } else {
                        ui.label("Both application banks will be erased. Confirm unique rotary addresses.");
                        if *action == Action::Update && let Some(image) = &self.image {
                            ui.label(image.summary());
                        }
                    }
                }
            }
            ui.horizontal(|ui| {
                cancel = ui.button("Cancel").clicked();
                apply = ui.button("Confirm").clicked();
            });
        });
        if cancel {
            self.confirm = None;
        } else if apply && let Some(confirm) = self.confirm.take() {
            match confirm {
                Confirmation::Scan => {
                    if self.start_job(Job::Scan, connection) {
                        self.note("Scanning rotary addresses 0–203.".into());
                    }
                }
                Confirmation::Batch(action, targets) => {
                    self.start_batch(action, targets, connection)
                }
            }
        }
    }

    fn accept_drop(&mut self, ui: &Ui) {
        let paths = ui.input(|input| {
            input
                .raw
                .dropped_files
                .iter()
                .map(|file| file.path().to_path_buf())
                .collect::<Vec<_>>()
        });
        match paths.as_slice() {
            [] => {}
            [path] if !path.as_os_str().is_empty() => self.load_file(path),
            _ => {
                self.image = None;
                self.note("Drop one Intel HEX file from disk.".into());
            }
        }
    }

    fn load_file(&mut self, path: &Path) {
        self.image = None;
        match Image::load(path) {
            Ok(image) => {
                let name = path
                    .file_name()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy()
                    .into_owned();
                let loaded = Loaded {
                    name,
                    image: Arc::new(image),
                };
                self.note(loaded.summary());
                self.image = Some(loaded);
            }
            Err(error) => self.note(format!("Image rejected: {error}")),
        }
    }

    fn start_batch(&mut self, action: Action, targets: Vec<u8>, connection: &CanConnection) {
        let note = format!("{} rotary {}", action.label(), rotary_list(&targets));
        let image = self.image.as_ref().map(|image| Arc::clone(&image.image));
        if self.start_job(
            Job::Batch {
                action,
                targets,
                image,
            },
            connection,
        ) {
            self.note(note);
        }
    }

    fn start_job(&mut self, job: Job, connection: &CanConnection) -> bool {
        connection.set_stop(false);
        let queued = self.send(job, connection);
        self.busy = queued;
        self.stopping = false;
        queued
    }

    fn send(&mut self, job: Job, connection: &CanConnection) -> bool {
        if connection.send(job) {
            true
        } else {
            self.note("CAN session is no longer available.".into());
            false
        }
    }

    fn note(&mut self, message: String) {
        self.log.push(format!(
            "+{:08.3}s  {message}",
            self.opened.elapsed().as_secs_f64()
        ));
        self.last_note = message;
    }
}

fn rotary_list(targets: &[u8]) -> String {
    targets
        .iter()
        .map(u8::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

fn format_metadata(index: usize, value: Option<u32>) -> String {
    let Some(value) = value else {
        return "—".into();
    };
    match index {
        0 | 1 => {
            let [major, minor, patch, build] = value.to_be_bytes();
            format!("{major}.{minor}.{patch}+{build}")
        }
        4 => format!("{value:08X}"),
        _ => value.to_string(),
    }
}
