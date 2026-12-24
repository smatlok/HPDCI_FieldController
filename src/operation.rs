use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
};

use eframe::egui::{self, RichText, Ui};
use egui_extras::{Column, TableBuilder};

use crate::app::{ACCENT, ACTIVE, MUTED};
use crate::field::{Field, Group, GroupId, ModuleId};
use crate::{
    clipboard::copy_shortcut,
    connection::CanConnection,
    control::{self, Command, Request},
    firmware::{Event, Job},
    live::Values,
    telemetry::Status,
};

#[derive(Clone, Copy)]
enum Mode<'a> {
    Simulation,
    Live {
        connection: &'a CanConnection,
        firmware_busy: bool,
    },
}

impl Mode<'_> {
    fn live(self) -> bool {
        matches!(self, Self::Live { .. })
    }
}

#[derive(Default)]
pub struct Operation {
    selected: BTreeSet<ModuleId>,
    search: String,
    current_group: Option<GroupId>,
    current_input: String,
    pending: Option<(GroupId, Command)>,
    uncertain: BTreeSet<GroupId>,
    command_note: Option<String>,
}

impl Operation {
    pub fn show_simulation(&mut self, ui: &mut Ui, field: &mut Field, time_s: f64) {
        let readings = field
            .modules()
            .iter()
            .map(|module| (module.id, Values::simulated(field, module, time_s)))
            .collect();
        self.show(ui, field, &readings, Mode::Simulation);
    }

    pub fn show_live(
        &mut self,
        ui: &mut Ui,
        field: &mut Field,
        readings: &BTreeMap<ModuleId, Values>,
        connection: &CanConnection,
        firmware_busy: bool,
    ) {
        self.show(
            ui,
            field,
            readings,
            Mode::Live {
                connection,
                firmware_busy,
            },
        );
    }

    fn show(
        &mut self,
        ui: &mut Ui,
        field: &mut Field,
        readings: &BTreeMap<ModuleId, Values>,
        mode: Mode<'_>,
    ) {
        egui::Panel::right("group_controls")
            .default_size(245.0)
            .size_range(210.0..=325.0)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .show(ui, |ui| self.group_controls(ui, field, readings, mode));
            });
        egui::CentralPanel::default().show(ui, |ui| self.module_table(ui, field, readings, mode));
    }

    fn module_table(
        &mut self,
        ui: &mut Ui,
        field: &mut Field,
        readings: &BTreeMap<ModuleId, Values>,
        mode: Mode<'_>,
    ) {
        ui.horizontal(|ui| {
            ui.heading("Modules");
            if mode.live() {
                let active = readings.values().filter(|value| !value.stale).count();
                ui.label(
                    RichText::new(format!("{active} live / {} seen", field.modules().len()))
                        .color(MUTED),
                );
            } else {
                ui.label(RichText::new(format!("{} detected", field.modules().len())).color(MUTED));
            }
        });
        ui.add_space(5.0);
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .hint_text("Filter by module or group")
                    .desired_width(175.0),
            );
            if ui
                .add_enabled(
                    !self.selected.is_empty(),
                    egui::Button::new("Clear selection"),
                )
                .clicked()
            {
                self.selected.clear();
            }
        });

        let query = self.search.trim().to_ascii_lowercase();
        let visible: Vec<_> = field
            .modules()
            .iter()
            .filter(|module| {
                query.is_empty()
                    || module.label().to_ascii_lowercase().contains(&query)
                    || module.group().map_or_else(
                        || "unassigned".contains(&query),
                        |id| Group::label(id).to_ascii_lowercase().contains(&query),
                    )
            })
            .collect();

        let create_group = ui
            .horizontal(|ui| {
                if ui
                    .add_enabled(
                        visible.iter().any(|module| module.group().is_none()),
                        egui::Button::new("Select visible"),
                    )
                    .on_hover_text("Select all unassigned modules shown in the table")
                    .clicked()
                {
                    self.selected.extend(
                        visible
                            .iter()
                            .filter(|module| module.group().is_none())
                            .map(|module| module.id),
                    );
                }
                let create = ui
                    .add_enabled(!self.selected.is_empty(), egui::Button::new("Create Group"))
                    .clicked();
                ui.label(RichText::new(format!("{} selected", self.selected.len())).color(MUTED));
                if ui
                    .add_enabled(!visible.is_empty(), egui::Button::new("Copy table"))
                    .on_hover_text("Copy filtered module rows (Ctrl+C)")
                    .clicked()
                    || (!visible.is_empty() && copy_shortcut(ui))
                {
                    ui.ctx()
                        .copy_text(module_tsv(&visible, field, readings, mode.live()));
                }
                create
            })
            .inner;

        ui.add_space(4.0);
        let notice = match mode {
            Mode::Live { connection, .. } if !connection.connected() => {
                Some("Connect to PCAN-USB in Settings.")
            }
            Mode::Live { .. } if field.modules().is_empty() => {
                Some("Waiting for HPDCI application CAN frames…")
            }
            _ if visible.is_empty() => Some("No matching modules."),
            _ => None,
        };
        if let Some(notice) = notice {
            ui.label(RichText::new(notice).color(MUTED));
        }

        let hottest = hottest_in_groups(field, readings);
        const COLUMNS: [(&str, f32); 13] = [
            ("", 22.0),
            ("Module", 79.0),
            ("Group", 74.0),
            ("Output", 44.0),
            ("Status", 68.0),
            ("Setpoint (A)", 79.0),
            ("Sum I (A)", 65.0),
            ("Input (V)", 61.0),
            ("Output (V)", 68.0),
            ("Primary (°C)", 80.0),
            ("Secondary (°C)", 98.0),
            ("Choke (°C)", 74.0),
            ("Trigger", 51.0),
        ];
        let columns = COLUMNS
            .into_iter()
            .filter(|(label, _)| !mode.live() || *label != "Trigger");
        let table_width = columns.clone().map(|(_, width)| width).sum::<f32>()
            + COLUMNS.len() as f32 * ui.spacing().item_spacing.x
            + 16.0;
        egui::ScrollArea::horizontal()
            .id_salt("module_columns")
            .show(ui, |ui| {
                ui.set_min_width(table_width);
                let body_height = (ui.available_height() - 42.0).max(85.0);
                let mut table = TableBuilder::new(ui)
                    .striped(true)
                    .max_scroll_height(body_height)
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center));
                for (_, width) in columns.clone() {
                    table = table.column(Column::exact(width));
                }
                table
                    .header(25.0, |mut header| {
                        for (label, _) in columns {
                            header.col(|ui| {
                                ui.strong(label);
                            });
                        }
                    })
                    .body(|body| {
                        body.rows(26.0, visible.len(), |mut row| {
                            let module = visible[row.index()];
                            let reading = readings.get(&module.id).copied().unwrap_or_default();
                            let group = module.group().map(|id| &field.groups()[&id]);
                            let mut selected = self.selected.contains(&module.id);
                            row.set_selected(selected);
                            row.col(|ui| {
                                let checkbox = egui::Checkbox::without_text(&mut selected);
                                if ui
                                    .add_enabled(group.is_none(), checkbox)
                                    .on_hover_text(module.label())
                                    .changed()
                                {
                                    if selected {
                                        self.selected.insert(module.id);
                                    } else {
                                        self.selected.remove(&module.id);
                                    }
                                }
                            });
                            row.col(|ui| {
                                ui.monospace(module.label());
                            });
                            row.col(|ui| {
                                if let Some(id) = module.group() {
                                    if ui
                                        .selectable_label(
                                            self.current_group == Some(id),
                                            Group::label(id),
                                        )
                                        .clicked()
                                    {
                                        self.open_group(field, id);
                                        ui.ctx().request_repaint();
                                    }
                                } else {
                                    ui.label(RichText::new("Unassigned").color(MUTED));
                                }
                            });
                            row.col(|ui| {
                                if let Some(enabled) = reading.output_on {
                                    output_status(ui, enabled);
                                } else {
                                    ui.label(RichText::new("—").color(MUTED))
                                        .on_hover_text("Output state is unavailable unless the firmware reports Running.");
                                }
                            });
                            row.col(|ui| {
                                if let Some(status) = reading.status {
                                    let color = match status {
                                        Status::Ok => MUTED,
                                        Status::Warning | Status::SoftLock => ui.visuals().warn_fg_color,
                                        Status::HardError => ui.visuals().error_fg_color,
                                    };
                                    let detail = reading.flags.map_or_else(|| status.detail().into(), |flags| flags.describe());
                                    ui.label(RichText::new(status.label()).color(color)).on_hover_text(detail);
                                } else if reading.stale {
                                    ui.label(RichText::new("Stale").color(ui.visuals().warn_fg_color))
                                        .on_hover_text("No recent HPDCI readings");
                                } else {
                                    ui.label(RichText::new("—").color(MUTED));
                                }
                            });
                            row.col(|ui| draw_value(ui, group.map(Group::per_module_current_a), 2, false));
                            let decimals = if mode.live() { [1, 2, 3] } else { [1; 3] };
                            for (index, digits) in decimals.into_iter().enumerate() {
                                row.col(|ui| draw_value(ui, reading.electrical.map(|values| values[index]), digits, false));
                            }
                            for (sensor, value) in reading.temperatures.into_iter().enumerate() {
                                row.col(|ui| draw_value(ui, value, 1, hottest.contains(&(module.id, sensor))));
                            }
                            if !mode.live() {
                                row.col(|ui| {
                                    if field.trigger_module == Some(module.id) {
                                        ui.label(RichText::new("Out").color(ACCENT));
                                    }
                                });
                            }
                        });
                    });
            });
        if create_group && let Some(id) = field.create_group(&self.selected) {
            self.selected.clear();
            self.open_group(field, id);
            ui.ctx().request_repaint();
        }
    }

    fn group_controls(
        &mut self,
        ui: &mut Ui,
        field: &mut Field,
        readings: &BTreeMap<ModuleId, Values>,
        mode: Mode<'_>,
    ) {
        if !mode.live() {
            ui.strong("CAN Trigger Output");
            let label = field
                .trigger_module
                .map_or_else(|| "None".to_owned(), |id| format!("HPDCI-{id:03}"));
            let mut trigger_module = field.trigger_module;
            egui::ComboBox::from_id_salt("trigger_module")
                .width(165.0)
                .selected_text(label)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut trigger_module, None, "None");
                    for module in field.modules() {
                        ui.selectable_value(&mut trigger_module, Some(module.id), module.label());
                    }
                })
                .response
                .on_hover_text(
                    "Select the module that will drive the trigger output. Simulation only.",
                );
            field.trigger_module = trigger_module;
            ui.separator();
        }
        ui.horizontal(|ui| {
            ui.heading("Group Controls");
            ui.label(RichText::new(format!("{} groups", field.groups().len())).color(MUTED));
        });
        ui.add_space(6.0);
        let Some(id) = self.current_group else {
            ui.label("Select unassigned modules and click Create Group.");
            return;
        };
        let mut selected = id;
        egui::ComboBox::from_id_salt("active_group")
            .width(165.0)
            .selected_text(Group::label(id))
            .show_ui(ui, |ui| {
                for &option in field.groups().keys() {
                    ui.selectable_value(&mut selected, option, Group::label(option));
                }
            });
        if selected != id {
            self.open_group(field, selected);
        }

        let group = &field.groups()[&selected];
        let count = group.member_count();
        let measured = field
            .modules()
            .iter()
            .filter(|module| module.group() == Some(selected))
            .filter_map(|module| {
                readings
                    .get(&module.id)
                    .and_then(|reading| reading.current_a())
            })
            .fold((0, 0.0), |(members, sum), current| {
                (members + 1, sum + current)
            });
        if mode.live() {
            ui.label(format!("{count} modules"));
            if measured.0 == count {
                ui.label(format!("Measured total: {:.1} A", measured.1));
            } else {
                ui.label(format!(
                    "Measured total unavailable ({}/{count} current readings)",
                    measured.0
                ));
            }
            self.live_group_controls(ui, field, readings, mode, selected);
        } else {
            let group = &field.groups()[&selected];
            let enabled = group.enabled();
            ui.horizontal(|ui| {
                ui.label(format!("{} modules", group.member_count()));
                output_status(ui, enabled);
            });
            ui.separator();

            let current_label = ui.strong("Total Current (A)");
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.current_input).desired_width(140.0))
                    .labelled_by(current_label.id);
                let current = self
                    .current_input
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|value| value.is_finite() && *value >= 0.0);
                if ui
                    .add_enabled(current.is_some(), egui::Button::new("Apply"))
                    .clicked()
                    && let Some(value) = current
                {
                    field.set_current(selected, value);
                }
                if current.is_none() {
                    ui.label(RichText::new("Invalid").color(ui.visuals().warn_fg_color))
                        .on_hover_text("Enter a non-negative current in amperes.");
                }
            });

            let group = &field.groups()[&selected];
            ui.label(
                RichText::new(format!("{:.2} A per module", group.per_module_current_a()))
                    .size(19.0)
                    .color(ACCENT),
            );
            ui.label(
                RichText::new(format!("Applied total: {:.2} A", group.total_current_a()))
                    .color(MUTED),
            );
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.add_enabled(!enabled, egui::Button::new("On")).clicked() {
                    field.set_enabled(selected, true);
                }
                if ui.add_enabled(enabled, egui::Button::new("Off")).clicked() {
                    field.set_enabled(selected, false);
                }
            });
            ui.label(format!("Measured total: {:.1} A", measured.1));
        }
        ui.separator();
        if ui
            .add_enabled(
                !mode.live()
                    || (!field.groups()[&selected].enabled()
                        && !self.uncertain.contains(&selected)
                        && self.pending.is_none()),
                egui::Button::new("Dissolve Group"),
            )
            .on_hover_text("Unassign the modules in this group")
            .clicked()
        {
            field.dissolve_group(selected);
            self.current_group = None;
            if let Some(&next) = field.groups().keys().next() {
                self.open_group(field, next);
            }
        }
    }

    pub fn control_active(&self, field: &Field) -> bool {
        self.pending.is_some()
            || !self.uncertain.is_empty()
            || field.groups().values().any(Group::enabled)
    }

    pub fn on_event(&mut self, field: &mut Field, event: &Event) {
        match event {
            Event::ControlSent(result) => {
                let Some((id, command)) = self.pending.take() else {
                    return;
                };
                match result {
                    Ok(()) => {
                        match command {
                            Command::Off => field.set_enabled(id, false),
                            Command::On(raw) | Command::SetCurrent(raw) => {
                                let total = f64::from(raw)
                                    * 0.1
                                    * field.groups()[&id].member_count() as f64;
                                field.set_current(id, total);
                                field.set_enabled(id, true);
                            }
                        }
                        self.uncertain.remove(&id);
                        self.command_note = Some(format!("{} queued on PCAN.", command.label()));
                    }
                    Err(error) => {
                        self.uncertain.insert(id);
                        self.command_note = Some(format!("{}: {error}", command.label()));
                    }
                }
            }
            Event::Disconnected(_) if self.control_active(field) => {
                if let Some((id, _)) = self.pending.take() {
                    self.uncertain.insert(id);
                }
                self.uncertain.extend(
                    field
                        .groups()
                        .iter()
                        .filter_map(|(&id, group)| group.enabled().then_some(id)),
                );
                self.command_note = Some("CAN connection lost. Output state is unknown.".into());
            }
            _ => {}
        }
    }

    pub fn ask_off_before_close(&mut self) {
        self.command_note = Some("Send Off for controlled groups before closing.".into());
    }

    fn live_group_controls(
        &mut self,
        ui: &mut Ui,
        field: &mut Field,
        readings: &BTreeMap<ModuleId, Values>,
        mode: Mode<'_>,
        id: GroupId,
    ) {
        let Mode::Live {
            connection,
            firmware_busy,
        } = mode
        else {
            return;
        };
        let group = &field.groups()[&id];
        let count = group.member_count();
        let enabled = group.enabled();
        let uncertain = self.uncertain.contains(&id);
        let members: Vec<_> = field
            .modules()
            .iter()
            .filter(|module| module.group() == Some(id))
            .map(|module| module.id)
            .collect();
        let healthy = members.iter().all(|member| {
            readings.get(member).is_some_and(|value| {
                value.electrical.is_some() && matches!(value.status, Some(Status::Ok))
            })
        });
        let ready = connection.connected() && !firmware_busy && self.pending.is_none();
        let live_update = ready && healthy && !uncertain;
        ui.label(
            RichText::new(if uncertain {
                "Output state unknown · send Off"
            } else if enabled {
                "On requested"
            } else {
                "No On command active"
            })
            .color(MUTED),
        );
        let input_label = ui.strong("Total Current (A)");
        ui.add(egui::TextEdit::singleline(&mut self.current_input).desired_width(140.0))
            .labelled_by(input_label.id);
        let raw = self
            .current_input
            .trim()
            .parse::<f64>()
            .ok()
            .and_then(|total| control::reference(total, count));
        if let Some(raw) = raw {
            ui.label(format!("{:.1} A per module", f64::from(raw) * 0.1));
        } else {
            ui.label(
                RichText::new(format!(
                    "Enter 0–{:.0} A total.",
                    control::MAX_MODULE_CURRENT_A * count as f64
                ))
                .color(ui.visuals().warn_fg_color),
            );
        }

        let mut command = None;
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    raw.is_some() && !uncertain && (!enabled || live_update),
                    egui::Button::new("Apply"),
                )
                .on_hover_text(
                    "Stage the setpoint, or send it if the group has been switched on here.",
                )
                .clicked()
                && let Some(raw) = raw
            {
                if enabled {
                    command = Some(Command::SetCurrent(raw));
                } else {
                    field.set_current(id, f64::from(raw) * 0.1 * count as f64);
                }
            }
            if ui
                .add_enabled(
                    raw.is_some() && !enabled && live_update,
                    egui::Button::new("On"),
                )
                .on_disabled_hover_text(
                    "Requires a CAN connection, fresh measurements and OK status for every module.",
                )
                .clicked()
                && let Some(raw) = raw
            {
                command = Some(Command::On(raw));
            }
            if ui.add_enabled(ready, egui::Button::new("Off")).clicked() {
                command = Some(Command::Off);
            }
        });
        if let Some(command) = command {
            if connection.send(Job::Control(Request { members, command })) {
                self.pending = Some((id, command));
                self.command_note = Some(format!("Sending {}…", command.label()));
            } else {
                self.command_note = Some("CAN session is no longer available.".into());
            }
        }
        if let Some(note) = &self.command_note {
            ui.label(RichText::new(note).color(MUTED));
        }
    }

    fn open_group(&mut self, field: &Field, id: GroupId) {
        if self.current_group != Some(id) {
            self.current_group = Some(id);
            self.current_input = field.groups()[&id].total_current_a().to_string();
        }
    }
}

fn module_tsv(
    modules: &[&crate::field::Module],
    field: &Field,
    readings: &BTreeMap<ModuleId, Values>,
    live: bool,
) -> String {
    let mut text = String::from(
        "Module\tGroup\tOutput\tStatus\tSetpoint (A)\tSum I (A)\tInput (V)\tOutput (V)\tPrimary (°C)\tSecondary (°C)\tChoke (°C)",
    );
    if !live {
        text.push_str("\tTrigger");
    }
    text.push('\n');
    for module in modules {
        let value = readings.get(&module.id).copied().unwrap_or_default();
        let group = module.group().map(Group::label).unwrap_or_default();
        let on = value
            .output_on
            .map_or("", |enabled| if enabled { "On" } else { "Off" });
        let status = value
            .status
            .map_or(if value.stale { "Stale" } else { "" }, Status::label);
        let _ = write!(text, "{}\t{group}\t{on}\t{status}", module.label());
        let setpoint = module
            .group()
            .map(|id| field.groups()[&id].per_module_current_a());
        let electrical = value
            .electrical
            .map(|values| values.map(Some))
            .unwrap_or_default();
        for reading in std::iter::once(setpoint)
            .chain(electrical)
            .chain(value.temperatures)
        {
            text.push('\t');
            if let Some(reading) = reading {
                let _ = write!(text, "{reading:.3}");
            }
        }
        if !live {
            text.push('\t');
            if field.trigger_module == Some(module.id) {
                text.push_str("Out");
            }
        }
        text.push('\n');
    }
    text
}

fn hottest_in_groups(
    field: &Field,
    readings: &BTreeMap<ModuleId, Values>,
) -> BTreeSet<(ModuleId, usize)> {
    let mut temperatures = BTreeMap::<GroupId, Vec<_>>::new();
    for module in field.modules() {
        if let Some(group) = module.group() {
            let Some(reading) = readings.get(&module.id) else {
                continue;
            };
            let values = reading
                .temperatures
                .into_iter()
                .enumerate()
                .filter_map(|(sensor, value)| value.map(|value| ((module.id, sensor), value)));
            temperatures.entry(group).or_default().extend(values);
        }
    }
    temperatures
        .values_mut()
        .flat_map(|values| {
            values
                .sort_by(|first, second| second.1.total_cmp(&first.1).then(first.0.cmp(&second.0)));
            values.iter().take(3).map(|(key, _)| *key)
        })
        .collect()
}

fn draw_value(ui: &mut Ui, value: Option<f64>, decimals: usize, hottest: bool) {
    if let Some(value) = value {
        let text = RichText::new(format!("{value:.decimals$}")).monospace();
        if hottest {
            ui.label(text.strong().color(ui.visuals().warn_fg_color))
                .on_hover_text("One of the three hottest current readings in this group");
        } else {
            ui.label(text);
        }
    } else {
        ui.label(RichText::new("—").color(MUTED));
    }
}

fn output_status(ui: &mut Ui, enabled: bool) {
    let (state, color) = if enabled {
        ("On", ACTIVE)
    } else {
        ("Off", MUTED)
    };
    ui.label(RichText::new(state).color(color));
}
