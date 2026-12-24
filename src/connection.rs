use std::{
    collections::BTreeMap,
    sync::{atomic::Ordering, mpsc::TryRecvError},
    time::Instant,
};

use eframe::egui::{self, RichText, Ui};

use crate::{
    app::{ACTIVE, MUTED},
    field::ModuleId,
    firmware::{Adapter, Bitrate, Event, Job, Session},
    live::Values,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Disconnected,
    Connecting,
    Connected,
    Disconnecting,
}

pub struct CanConnection {
    adapter: Adapter,
    bitrate: Bitrate,
    session: Option<Session>,
    state: State,
    catching: bool,
    last_error: Option<String>,
}

impl Default for CanConnection {
    fn default() -> Self {
        Self {
            adapter: Adapter::Simulation,
            bitrate: Bitrate::default(),
            session: None,
            state: State::Disconnected,
            catching: false,
            last_error: None,
        }
    }
}

impl CanConnection {
    pub fn configuration(&self) -> (Adapter, Bitrate) {
        (self.adapter, self.bitrate)
    }

    pub fn is_simulation(&self) -> bool {
        self.adapter == Adapter::Simulation
    }

    pub fn connected(&self) -> bool {
        self.state == State::Connected
    }

    pub fn catching(&self) -> bool {
        self.catching
    }

    pub fn toggle_catch(&mut self) {
        self.catching = !self.catching;
        if let Some(session) = &self.session {
            session
                .switches
                .catch
                .store(self.catching, Ordering::Relaxed);
        }
    }

    pub fn set_stop(&self, stop: bool) {
        if let Some(session) = &self.session {
            session.switches.stop.store(stop, Ordering::Relaxed);
        }
    }

    pub fn send(&self, job: Job) -> bool {
        self.connected()
            && self
                .session
                .as_ref()
                .is_some_and(|session| session.jobs.send(job).is_ok())
    }

    pub fn label(&self) -> String {
        match self.state {
            State::Connecting => "Connecting…".into(),
            State::Disconnecting => "Disconnecting…".into(),
            State::Connected => self.adapter.label(),
            State::Disconnected if self.is_simulation() => "Simulation".into(),
            State::Disconnected => "PCAN disconnected".into(),
        }
    }

    pub fn description(&self) -> String {
        format!("{} · {}", self.adapter.label(), self.bitrate.label())
    }

    pub fn snapshot(&self) -> BTreeMap<ModuleId, Values> {
        if self.connected()
            && let Some(session) = &self.session
        {
            return session.telemetry.lock().unwrap().snapshot(Instant::now());
        }
        BTreeMap::new()
    }

    pub fn poll(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        while let Some(session) = &self.session {
            let event = match session.events.try_recv() {
                Ok(event) => event,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    Event::Disconnected("CAN worker stopped unexpectedly".into())
                }
            };
            match &event {
                Event::Connected => self.state = State::Connected,
                Event::Disconnected(message) => {
                    if message != "Disconnected" {
                        self.last_error = Some(message.clone());
                    }
                    self.state = State::Disconnected;
                    self.session = None;
                }
                _ => {}
            }
            events.push(event);
        }
        events
    }

    pub fn settings(&mut self, ui: &mut Ui, firmware_busy: bool, output_control_active: bool) {
        ui.strong("CAN connection");
        ui.horizontal_wrapped(|ui| {
            let before = self.configuration();
            ui.add_enabled_ui(self.state == State::Disconnected, |ui| {
                egui::ComboBox::from_id_salt("can_adapter")
                    .width(130.0)
                    .selected_text(self.adapter.label())
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.adapter, Adapter::Simulation, "Simulation");
                        for channel in 1..=16 {
                            let adapter = Adapter::Pcan(channel);
                            ui.selectable_value(&mut self.adapter, adapter, adapter.label());
                        }
                    });
                egui::ComboBox::from_id_salt("can_bitrate")
                    .width(100.0)
                    .selected_text(self.bitrate.label())
                    .show_ui(ui, |ui| {
                        for bitrate in Bitrate::ALL {
                            ui.selectable_value(&mut self.bitrate, bitrate, bitrate.label());
                        }
                    });
            });
            if before != self.configuration() {
                self.last_error = None;
            }
            match self.state {
                State::Disconnected => {
                    if ui.button("Connect").clicked() {
                        self.last_error = None;
                        match Session::connect(self.adapter, self.bitrate, self.catching) {
                            Ok(session) => {
                                self.session = Some(session);
                                self.state = State::Connecting;
                            }
                            Err(error) => self.last_error = Some(error),
                        }
                    }
                }
                State::Connected => {
                    if ui
                        .add_enabled(
                            !firmware_busy && !output_control_active,
                            egui::Button::new("Disconnect"),
                        )
                        .on_disabled_hover_text(if firmware_busy {
                            "Stop the firmware job before disconnecting."
                        } else {
                            "Send Off for controlled groups before disconnecting."
                        })
                        .clicked()
                        && self.send(Job::Disconnect)
                    {
                        self.state = State::Disconnecting;
                    }
                }
                state => {
                    ui.label(if state == State::Connecting {
                        "Connecting…"
                    } else {
                        "Disconnecting…"
                    });
                }
            }
        });
        if self.connected() {
            ui.label(RichText::new(format!("Connected · {}", self.description())).color(ACTIVE));
        }
        if let Some(error) = &self.last_error {
            ui.label(RichText::new(error).color(ui.visuals().error_fg_color));
        }
        if self.catching {
            ui.label(RichText::new("Catch Bootloader is enabled in Firmware.").color(MUTED));
        }
    }
}
