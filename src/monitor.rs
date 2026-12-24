use std::{
    collections::{BTreeMap, VecDeque},
    fmt::Write,
};

use eframe::egui::{self, Color32, RichText, Ui};
use egui_plot::{ItemId, Line, LineStyle, Plot};

use crate::app::{ACCENT, ACTIVE, MUTED};
use crate::field::{Field, Group, GroupId, ModuleId};
use crate::thermal::RcFit;
use crate::{
    clipboard::copy_shortcut,
    live::Values,
    telemetry::{Status, TEMPERATURES},
};

const HISTORY_S: f64 = 900.0;
const SENSOR_COLORS: [Color32; 3] = [ACCENT, ACTIVE, Color32::from_rgb(255, 180, 95)];
type Sensor = (ModuleId, usize);

struct Sample {
    time_s: f64,
    readings: BTreeMap<ModuleId, Values>,
}

impl Sample {
    fn new(field: &Field, time_s: f64) -> Self {
        Self {
            time_s,
            readings: field
                .modules()
                .iter()
                .map(|module| (module.id, Values::simulated(field, module, time_s)))
                .collect(),
        }
    }

    fn segments(samples: &[&Self], value: impl Fn(&Self) -> Option<f64>) -> Vec<Vec<[f64; 2]>> {
        let mut segments = Vec::new();
        let mut points: Vec<[f64; 2]> = Vec::new();
        for sample in samples {
            let reading = value(sample);
            if (reading.is_none()
                || points
                    .last()
                    .is_some_and(|last| sample.time_s - last[0] > 2.5))
                && !points.is_empty()
            {
                segments.push(std::mem::take(&mut points));
            }
            if let Some(value) = reading {
                points.push([sample.time_s, value]);
            }
        }
        if !points.is_empty() {
            segments.push(points);
        }
        segments
    }

    fn electrical(&self, id: ModuleId, index: usize) -> Option<f64> {
        self.readings
            .get(&id)?
            .electrical
            .map(|values| values[index])
    }

    fn temperature(&self, id: ModuleId, sensor: usize) -> Option<f64> {
        self.readings.get(&id)?.temperatures[sensor]
    }

    fn total(&self, ids: &[ModuleId]) -> Option<f64> {
        (!ids.is_empty()).then_some(())?;
        ids.iter().map(|&id| self.electrical(id, 0)).sum()
    }
}

struct Projection {
    curve: Sensor,
    last_s: f64,
    current_a: f64,
    fit: RcFit,
}

impl Projection {
    fn forecast_end(&self) -> f64 {
        self.last_s + 3.0 * self.fit.tau_s
    }
}

pub struct Monitor {
    history: VecDeque<Sample>,
    running: bool,
    follow: bool,
    end_s: f64,
    span_s: f64,
    group: Option<GroupId>,
    temperature: TemperaturePlot,
}

#[derive(Default)]
struct TemperaturePlot {
    module: Option<ModuleId>,
    projection: Option<Projection>,
    quantized: bool,
}

impl Default for Monitor {
    fn default() -> Self {
        Self {
            history: VecDeque::new(),
            running: true,
            follow: true,
            end_s: 75.0,
            span_s: 60.0,
            group: None,
            temperature: TemperaturePlot::default(),
        }
    }
}

impl Monitor {
    pub fn record(&mut self, field: &Field, time_s: f64) {
        if self.history.is_empty() {
            self.history
                .extend((0..=75).map(|t| Sample::new(field, f64::from(t))));
        }
        if self.running
            && self
                .history
                .back()
                .is_some_and(|last| time_s - last.time_s >= 1.0)
        {
            self.history.push_back(Sample::new(field, time_s));
            while self
                .history
                .front()
                .is_some_and(|sample| time_s - sample.time_s > HISTORY_S)
            {
                self.history.pop_front();
            }
        }
    }

    pub fn record_live(&mut self, readings: &BTreeMap<ModuleId, Values>, time_s: f64) {
        self.temperature.quantized = true;
        if self.running
            && !readings.is_empty()
            && self
                .history
                .back()
                .is_none_or(|last| time_s - last.time_s >= 0.25)
        {
            self.history.push_back(Sample {
                time_s,
                readings: readings.clone(),
            });
            while self
                .history
                .front()
                .is_some_and(|sample| time_s - sample.time_s > HISTORY_S)
            {
                self.history.pop_front();
            }
        }
    }

    pub fn mark_gap(&mut self, time_s: f64) {
        if !self.history.is_empty() {
            self.history.push_back(Sample {
                time_s,
                readings: BTreeMap::new(),
            });
        }
    }

    pub fn show_simulation(&mut self, ui: &mut Ui, field: &Field, time_s: f64) {
        self.show(ui, field, &Sample::new(field, time_s).readings);
    }

    pub fn show(&mut self, ui: &mut Ui, field: &Field, latest_values: &BTreeMap<ModuleId, Values>) {
        if self
            .group
            .is_some_and(|id| !field.groups().contains_key(&id))
        {
            self.group = None;
            self.temperature.module = None;
            self.temperature.projection = None;
        }
        ui.horizontal_wrapped(|ui| {
            let group = self.group;
            egui::ComboBox::from_id_salt("plot_group")
                .width(112.0)
                .selected_text(group.map_or_else(|| "All modules".into(), Group::label))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.group, None, "All modules");
                    for &id in field.groups().keys() {
                        ui.selectable_value(&mut self.group, Some(id), Group::label(id));
                    }
                });
            if group != self.group {
                self.temperature.module = None;
                self.temperature.projection = None;
            }
            if ui
                .button(if self.running { "Stop" } else { "Start" })
                .clicked()
            {
                self.running = !self.running;
            }
            ui.label(
                RichText::new(if self.running { "Recording" } else { "Stopped" })
                    .color(if self.running { ACTIVE } else { MUTED }),
            );
            let span = self.span_s;
            egui::ComboBox::from_id_salt("timebase")
                .width(75.0)
                .selected_text(format!("{span:.0} s"))
                .show_ui(ui, |ui| {
                    for seconds in [15.0, 30.0, 60.0, 120.0, 300.0] {
                        ui.selectable_value(&mut self.span_s, seconds, format!("{seconds:.0} s"));
                    }
                })
                .response
                .on_hover_text("Time span shown in each plot");
            if span != self.span_s {
                self.temperature.projection = None;
            }
            ui.checkbox(&mut self.follow, "Follow latest");
        });

        let Some((first, last)) = self.history.front().zip(self.history.back()) else {
            ui.label(RichText::new("Waiting for HPDCI measurements.").color(MUTED));
            return;
        };
        self.history_slider(ui, first.time_s, last.time_s);

        let ids: Vec<_> = field
            .modules()
            .iter()
            .filter(|module| self.group.is_none() || self.group == module.group())
            .map(|module| module.id)
            .collect();
        let start = (self.end_s - self.span_s).max(0.0);
        let end = self.end_s;
        let samples: Vec<_> = self
            .history
            .iter()
            .filter(|sample| (start..=end).contains(&sample.time_s))
            .collect();
        if samples.is_empty() {
            ui.label("No recorded samples in this interval.");
            return;
        }

        ui.horizontal(|ui| {
            if ui
                .button("Copy plot data")
                .on_hover_text("Copy visible samples as tab-separated text (Ctrl+C)")
                .clicked()
                || copy_shortcut(ui)
            {
                ui.ctx().copy_text(plot_tsv(&samples, &ids));
            }
        });
        self.temperature.projection = self.temperature.projection.take().filter(|projection| {
            if !(start..=end).contains(&projection.last_s) {
                return false;
            }
            latest_values
                .get(&projection.curve.0)
                .filter(|value| operating(value))
                .and_then(|value| value.current_a())
                .is_some_and(|current| {
                    (current - projection.current_a).abs() <= load_tolerance(projection.current_a)
                })
        });

        let available = ui.available_height();
        egui::ScrollArea::vertical()
            .id_salt("monitor_charts")
            .show(ui, |ui| {
                let height = ((available - 105.0) * 0.42).max(135.0);
                ui.columns(2, |columns| {
                    current_plot(
                        &mut columns[0],
                        &samples,
                        &ids,
                        start..=end,
                        height,
                        self.temperature.module,
                    );
                    voltage_plot(
                        &mut columns[1],
                        &samples,
                        &ids,
                        start..=end,
                        height,
                        self.temperature.module,
                    );
                });
                ui.separator();
                self.temperature.show(
                    ui,
                    &samples,
                    &ids,
                    start..=end,
                    (available - height - 108.0).max(190.0),
                    latest_values,
                );
            });
    }

    fn history_slider(&mut self, ui: &mut Ui, first: f64, latest: f64) {
        let min_end = (first + self.span_s).min(latest);
        let shown_end = if self.follow {
            latest
        } else {
            self.end_s.clamp(min_end, latest)
        };
        let mut slider_end = shown_end;
        let keyboard_seek = ui.input(|input| {
            [egui::Key::ArrowLeft, egui::Key::ArrowRight]
                .iter()
                .any(|&key| input.key_pressed(key))
        });
        let manual_edit = ui
            .horizontal(|ui| {
                ui.label("History");
                ui.spacing_mut().slider_width = (ui.available_width() - 70.0).clamp(100.0, 280.0);
                let response = ui.add_enabled(
                    min_end < latest,
                    egui::Slider::new(&mut slider_end, min_end..=latest)
                        .show_value(false)
                        .smart_aim(false),
                );
                ui.label(format!("{slider_end:.0} s"));
                response.changed()
                    && (response.is_pointer_button_down_on()
                        || response.clicked()
                        || response.has_focus() && keyboard_seek)
            })
            .inner;
        if manual_edit {
            self.end_s = slider_end;
            self.follow = false;
            self.temperature.projection = None;
        } else {
            self.end_s = shown_end;
        }
    }
}

fn current_plot(
    ui: &mut Ui,
    samples: &[&Sample],
    ids: &[ModuleId],
    range: std::ops::RangeInclusive<f64>,
    height: f32,
    module: Option<ModuleId>,
) {
    ui.strong("Current");
    ui.label(RichText::new("Total and individual module currents").color(MUTED));
    let width = ui.available_width();
    chart("current_plot", "A", height)
        .width(width)
        .include_y(0.0)
        .show(ui, |plot| {
            plot.set_plot_bounds_x(range);
            for &id in ids {
                let selected = module == Some(id);
                for points in Sample::segments(samples, |s| s.electrical(id, 0)) {
                    plot.line(
                        Line::new(module_label(id), points)
                            .color(if selected {
                                ACTIVE
                            } else {
                                MUTED.gamma_multiply(0.25)
                            })
                            .width(if selected { 2.0 } else { 1.0 }),
                    );
                }
            }
            for points in Sample::segments(samples, |sample| sample.total(ids)) {
                plot.line(Line::new("Total current", points).color(ACCENT).width(2.4));
            }
        });
}

fn voltage_plot(
    ui: &mut Ui,
    samples: &[&Sample],
    ids: &[ModuleId],
    range: std::ops::RangeInclusive<f64>,
    height: f32,
    module: Option<ModuleId>,
) {
    ui.strong("Voltage");
    ui.horizontal(|ui| {
        ui.label(RichText::new("Input").color(ACCENT));
        ui.label(RichText::new("Output").color(SENSOR_COLORS[2]));
    });
    let width = ui.available_width();
    chart("voltage_plot", "V", height)
        .width(width)
        .show(ui, |plot| {
            plot.set_plot_bounds_x(range);
            for &id in ids {
                let selected = module.is_none() || module == Some(id);
                let opacity = if selected { 1.0 } else { 0.18 };
                for (index, label, color) in [(1, "input", ACCENT), (2, "output", SENSOR_COLORS[2])]
                {
                    for points in Sample::segments(samples, |s| s.electrical(id, index)) {
                        plot.line(
                            Line::new(format!("{} {label}", module_label(id)), points)
                                .color(color.gamma_multiply(opacity)),
                        );
                    }
                }
            }
        });
}

impl TemperaturePlot {
    fn show(
        &mut self,
        ui: &mut Ui,
        samples: &[&Sample],
        ids: &[ModuleId],
        range: std::ops::RangeInclusive<f64>,
        height: f32,
        latest_values: &BTreeMap<ModuleId, Values>,
    ) {
        ui.horizontal_wrapped(|ui| {
            ui.strong("Temperature");
            egui::ComboBox::from_id_salt("plot_focus")
                .width(120.0)
                .selected_text(
                    self.module
                        .map_or_else(|| "Highlight module".into(), module_label),
                )
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.module, None, "None");
                    for &id in ids {
                        ui.selectable_value(&mut self.module, Some(id), module_label(id));
                    }
                });
            for (sensor, color) in TEMPERATURES.into_iter().zip(SENSOR_COLORS) {
                ui.label(RichText::new(sensor).color(color));
            }
        });
        ui.horizontal_wrapped(|ui| {
            if let Some(projection) = &self.projection {
                let (id, sensor) = projection.curve;
                let name = temperature_label(id, sensor);
                let fit = &projection.fit;
                ui.label(
                    RichText::new(format!(
                        "{name}  ·  Estimated steady state ≈ {:.*} °C  ·  τ {:.0} s",
                        usize::from(!self.quantized),
                        fit.steady_c,
                        fit.tau_s
                    ))
                    .color(SENSOR_COLORS[sensor]),
                );
                if ui.small_button("Clear fit").clicked() {
                    self.projection = None;
                }
            } else {
                ui.label(
                    RichText::new("Click a temperature curve to check for an RC estimate.")
                        .color(MUTED),
                )
                .on_hover_text("Requires at least 30 s and half a time constant under load.");
            }
        });

        let mut keys = Vec::with_capacity(ids.len() * TEMPERATURES.len());
        let end = *range.end();
        let response = chart("temperature_plot", "°C", height).show(ui, |plot| {
            let projection = self
                .projection
                .as_ref()
                .filter(|p| range.contains(&p.last_s));
            let plot_end = projection.map_or(end, |p| end.max(p.forecast_end()));
            plot.set_plot_bounds_x(*range.start()..=plot_end);
            for &id in ids {
                for (sensor, color) in SENSOR_COLORS.into_iter().enumerate() {
                    let name = temperature_label(id, sensor);
                    let selected = self.module == Some(id);
                    for (index, points) in Sample::segments(samples, |s| s.temperature(id, sensor))
                        .into_iter()
                        .enumerate()
                    {
                        let key = (id, sensor, index);
                        keys.push((ItemId::new(key), (id, sensor)));
                        plot.line(
                            Line::new(&name, points)
                                .id(key)
                                .color(color.gamma_multiply(if selected { 1.0 } else { 0.37 }))
                                .width(if selected { 2.2 } else { 1.0 }),
                        );
                    }
                }
            }
            if let Some(projection) = projection {
                let fit = &projection.fit;
                let future = (0..=80)
                    .map(|i| {
                        let t = projection.last_s + 3.0 * fit.tau_s * f64::from(i) / 80.0;
                        [t, fit.temperature_at(t)]
                    })
                    .collect::<Vec<_>>();
                plot.line(
                    Line::new("RC projection", future)
                        .color(SENSOR_COLORS[projection.curve.1])
                        .width(2.5)
                        .style(LineStyle::dashed_loose()),
                );
            }
        });
        if response.response.clicked()
            && let Some(hovered) = response.hovered_plot_item
            && let Some(&(_, (id, sensor))) = keys.iter().find(|(key, _)| *key == hovered)
        {
            self.module = Some(id);
            self.projection = latest_values
                .get(&id)
                .filter(|value| operating(value))
                .and_then(|_| loaded_projection(samples, id, sensor, self.quantized));
            ui.ctx().request_repaint();
        }
    }
}

fn operating(value: &Values) -> bool {
    value
        .current_a()
        .is_some_and(|current| current.abs() >= 1.0)
        && matches!(value.status, Some(Status::Ok | Status::Warning))
}

fn load_tolerance(value: f64) -> f64 {
    (0.10 * value.abs()).max(1.0)
}

fn loaded_projection(
    samples: &[&Sample],
    id: ModuleId,
    sensor: usize,
    quantized: bool,
) -> Option<Projection> {
    let segments = Sample::segments(samples, |sample| {
        if sample.readings.get(&id).is_some_and(operating) {
            sample.temperature(id, sensor)
        } else {
            None
        }
    });
    let points = segments.last()?;
    // Fit only the most recent contiguous loaded segment.
    let [start, .., end] = points.as_slice() else {
        return None;
    };
    if samples.last()?.time_s - end[0] > 1.0 {
        return None;
    }
    let (min, max) = samples
        .iter()
        .filter(|s| (start[0]..=end[0]).contains(&s.time_s))
        .filter_map(|s| s.electrical(id, 0))
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(min, max), value| {
            (min.min(value), max.max(value))
        });
    if max - min > load_tolerance(max.abs().max(min.abs())) {
        return None;
    }
    let fit = if quantized {
        RcFit::from_quantized_samples(points)
    } else {
        RcFit::from_samples(points)
    }?;
    Some(Projection {
        curve: (id, sensor),
        last_s: end[0],
        current_a: (min + max) * 0.5,
        fit,
    })
}

fn plot_tsv(samples: &[&Sample], ids: &[ModuleId]) -> String {
    let mut text = String::from(
        "Time (s)\tModule\tSum I (A)\tInput (V)\tOutput (V)\tPrimary (°C)\tSecondary (°C)\tChoke (°C)\n",
    );
    for sample in samples {
        for &id in ids {
            let Some(values) = sample.readings.get(&id) else {
                continue;
            };
            let _ = write!(text, "{:.3}\t{}", sample.time_s, module_label(id));
            for value in (0..3)
                .map(|index| sample.electrical(id, index))
                .chain(values.temperatures)
            {
                text.push('\t');
                if let Some(value) = value {
                    let _ = write!(text, "{value:.3}");
                }
            }
            text.push('\n');
        }
    }
    text
}

fn chart(id: &'static str, unit: &'static str, height: f32) -> Plot<'static> {
    Plot::new(id)
        .height(height)
        .allow_drag(false)
        .allow_zoom(false)
        .allow_scroll(false)
        .allow_boxed_zoom(false)
        .x_axis_label("Time (s)")
        .y_axis_label(unit)
}

fn module_label(id: ModuleId) -> String {
    format!("HPDCI-{id:03}")
}

fn temperature_label(id: ModuleId, sensor: usize) -> String {
    format!("{} {}", module_label(id), TEMPERATURES[sensor])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn following_does_not_stop_when_the_window_fills_or_history_rolls_over() {
        let context = egui::Context::default();
        let mut monitor = Monitor::default();
        for (first, latest) in [
            (0.0, 59.8),
            (0.0, 60.2),
            (0.0, 899.7),
            (0.3, 900.3),
            (0.6, 900.6),
        ] {
            let _ = context.run_ui(egui::RawInput::default(), |ui| {
                monitor.history_slider(ui, first, latest);
            });
            assert!(monitor.follow);
            assert_eq!(monitor.end_s, latest);
        }
        monitor.follow = false;
        monitor.end_s = 60.0;
        let _ = context.run_ui(egui::RawInput::default(), |ui| {
            monitor.history_slider(ui, 1.0, 901.0);
        });
        assert!(!monitor.follow);
        assert_eq!(monitor.end_s, 61.0);
        monitor.follow = true;
        let _ = context.run_ui(egui::RawInput::default(), |ui| {
            monitor.history_slider(ui, 1.3, 901.3);
        });
        assert!(monitor.follow);
        assert_eq!(monitor.end_s, 901.3);
    }

    #[test]
    fn projects_only_a_contiguous_loaded_temperature_trace() {
        let mut history: Vec<_> = (0..=50)
            .map(|time| {
                let t = f64::from(time);
                Sample {
                    time_s: t,
                    readings: BTreeMap::from([(
                        1,
                        Values {
                            electrical: Some([25.0, 100.0, 10.0]),
                            temperatures: [Some(60.0 - 30.0 * (-t / 45.0).exp()), None, None],
                            status: Some(Status::Ok),
                            ..Values::default()
                        },
                    )]),
                }
            })
            .collect();
        let projection = |history: &[Sample]| {
            loaded_projection(&history.iter().collect::<Vec<_>>(), 1, 0, false)
        };
        assert!(projection(&history).is_some());
        history[25].readings.get_mut(&1).unwrap().electrical = Some([0.0, 100.0, 10.0]);
        assert!(projection(&history).is_none());
    }
}
