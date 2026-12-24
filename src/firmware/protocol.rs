use crate::{
    control::{self, Command, Request},
    live::{self, LiveTelemetry},
    telemetry::Status,
};
use std::{
    collections::BTreeSet,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};

use super::{
    bus::{Adapter, Bitrate, Bus, Frame},
    image::{BASE, Image, SECTOR},
};

const ANNOUNCE: u8 = 0x01;
const READY: u8 = 0x02;
const BLOCK_ACK: u8 = 0x04;
const BLOCK_NAK: u8 = 0x05;
const ERROR: u8 = 0x06;
const DONE: u8 = 0x07;
const NO_ERROR: u16 = 0x1000;
const COMMAND_ERROR: u16 = 0x5000;
const ENTER: u8 = 0x01;
const START_ADDRESS: u8 = 0x02;
const WRITE_CRC: u8 = 0x04;
const JUMP_APP: u8 = 0x05;
const PING: u8 = 0x06;
const ERASE_ALL: u8 = 0x07;
const DATA_LENGTH: u8 = 0x0A;
const GET_INFO: u8 = 0x20;
const NORMAL_MS: u64 = 750;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Info,
    Erase,
    Update,
    Start,
}

impl Action {
    pub const ALL: [Self; 4] = [Self::Info, Self::Erase, Self::Update, Self::Start];

    pub fn label(self) -> &'static str {
        match self {
            Self::Info => "Info",
            Self::Erase => "Erase",
            Self::Update => "Update",
            Self::Start => "Start",
        }
    }
}

#[derive(Default, Clone, Copy)]
pub struct Metadata {
    pub values: [Option<u32>; 5],
}

#[derive(Clone, Debug)]
pub enum Phase {
    Announced,
    Catching,
    Reading,
    Ready,
    Legacy,
    Erasing,
    Erased,
    Writing { done: usize, total: usize },
    BlocksAck,
    Verified,
    JumpAck,
    Stopped,
    Failed(String),
}

impl Phase {
    pub fn label(&self) -> String {
        match self {
            Self::Announced => "Announced",
            Self::Catching => "Catching",
            Self::Reading => "Reading info",
            Self::Ready => "Ready",
            Self::Legacy => "Ready (legacy)",
            Self::Erasing => "Erasing both app banks",
            Self::Erased => "Erased",
            Self::Writing { .. } => "Writing",
            Self::BlocksAck => "Blocks ACK",
            Self::Verified => "CRC verified",
            Self::JumpAck => "Jump ACK",
            Self::Stopped => "Stopped",
            Self::Failed(message) => return format!("Failed: {message}"),
        }
        .into()
    }
}

pub enum Event {
    Connected,
    Row(u8, Phase, Option<Metadata>),
    Finished,
    ControlSent(std::result::Result<(), String>),
    Disconnected(String),
}

pub enum Job {
    Power,
    Scan,
    Batch {
        action: Action,
        targets: Vec<u8>,
        image: Option<Arc<Image>>,
    },
    Disconnect,
    Control(Request),
}

#[derive(Default)]
pub struct Switches {
    pub catch: AtomicBool,
    pub stop: AtomicBool,
}

pub struct Session {
    pub switches: Arc<Switches>,
    pub events: Receiver<Event>,
    pub jobs: Sender<Job>,
    pub telemetry: Arc<Mutex<LiveTelemetry>>,
}

impl Session {
    pub fn connect(
        adapter: Adapter,
        bitrate: Bitrate,
        catch: bool,
    ) -> std::result::Result<Self, String> {
        let (jobs, receive_jobs) = mpsc::channel();
        let (send_events, events) = mpsc::channel();
        let switches = Arc::new(Switches::default());
        switches.catch.store(catch, Ordering::Relaxed);
        let worker_switches = Arc::clone(&switches);
        let telemetry = Arc::new(Mutex::new(LiveTelemetry::default()));
        let worker_telemetry = Arc::clone(&telemetry);
        thread::Builder::new()
            .name("hpdcifc-can".into())
            .spawn(move || {
                let result = adapter.open(bitrate).and_then(|bus| {
                    let _ = send_events.send(Event::Connected);
                    Engine::new(bus, &worker_switches, &send_events, &worker_telemetry)
                        .work(&receive_jobs)
                        .map_err(|error| error.message())
                });
                let _ = send_events.send(Event::Disconnected(
                    result.err().unwrap_or_else(|| "Disconnected".into()),
                ));
            })
            .map_err(|error| error.to_string())?;
        Ok(Self {
            switches,
            events,
            jobs,
            telemetry,
        })
    }
}

#[derive(Debug)]
enum Failure {
    Transport(String),
    Device(String),
    Timeout(u8),
    Stopped,
}

impl Failure {
    fn message(self) -> String {
        match self {
            Self::Transport(message) | Self::Device(message) => message,
            Self::Timeout(opcode) => format!("Timeout on command 0x{opcode:02X}"),
            Self::Stopped => "Stopped".into(),
        }
    }
}

type Result<T> = std::result::Result<T, Failure>;

struct Reply {
    opcode: u8,
    value: u32,
    error: u16,
}

enum Received {
    Empty,
    Irrelevant,
    Reply(Reply),
}

struct Engine<'a> {
    bus: Box<dyn Bus>,
    switches: &'a Switches,
    events: &'a Sender<Event>,
    telemetry: &'a Mutex<LiveTelemetry>,
    pending: BTreeSet<u8>,
    blocked: BTreeSet<u8>,
}

impl<'a> Engine<'a> {
    fn new(
        bus: Box<dyn Bus>,
        switches: &'a Switches,
        events: &'a Sender<Event>,
        telemetry: &'a Mutex<LiveTelemetry>,
    ) -> Self {
        Self {
            bus,
            switches,
            events,
            telemetry,
            pending: BTreeSet::new(),
            blocked: BTreeSet::new(),
        }
    }

    fn publish(&self, event: Event) {
        let _ = self.events.send(event);
    }

    fn row(&self, rotary: u8, phase: Phase, metadata: Option<Metadata>) {
        self.publish(Event::Row(rotary, phase, metadata));
    }

    fn send(&mut self, rotary: u8, opcode: u8, argument: u32) -> Result<()> {
        let mut data = [0; 8];
        data[0] = opcode;
        data[1..5].copy_from_slice(&argument.to_le_bytes());
        self.bus
            .send(Frame::full(u16::from(rotary) * 10 + 2, data))
            .map_err(Failure::Transport)
    }

    fn receive(&mut self, active: Option<u8>) -> Result<Received> {
        let Some(frame) = self.bus.read().map_err(Failure::Transport)? else {
            return Ok(Received::Empty);
        };
        if let Some((rotary, payload)) = live::decode(frame.id, frame.len, frame.data) {
            self.telemetry
                .lock()
                .unwrap()
                .insert(rotary, payload, Instant::now());
            return Ok(Received::Irrelevant);
        }
        if frame.len != 8
            || !(9..=2039).contains(&frame.id)
            || frame.id % 10 != 9
            || frame.data[7] != 0
        {
            return Ok(Received::Irrelevant);
        }
        let rotary = (frame.id / 10) as u8;
        let reply = Reply {
            opcode: frame.data[0],
            value: u32::from_le_bytes(frame.data[1..5].try_into().unwrap()),
            error: u16::from_le_bytes(frame.data[5..7].try_into().unwrap()),
        };
        if reply.opcode == ANNOUNCE && reply.value == 0 && reply.error == NO_ERROR {
            // Handle announcements in every receive path, including during
            // another module's erase, data transfer, verification or scan.
            if self.switches.catch.load(Ordering::Relaxed) {
                self.send(rotary, ENTER, 0)?;
                self.pending.insert(rotary);
                self.row(rotary, Phase::Catching, Some(Metadata::default()));
            } else {
                self.row(rotary, Phase::Announced, Some(Metadata::default()));
            }
            if active == Some(rotary) {
                // Preserve the interruption in the table for the operator.
                self.pending.remove(&rotary);
                return Err(Failure::Device("Module reset during operation".into()));
            }
            return Ok(Received::Irrelevant);
        }
        Ok(if active == Some(rotary) {
            Received::Reply(reply)
        } else {
            Received::Irrelevant
        })
    }

    fn pump(&mut self, active: Option<u8>) -> Result<()> {
        for _ in 0..512 {
            match self.receive(active)? {
                Received::Empty => break,
                Received::Reply(reply) if rejected(&reply) => return Err(reply_error(&reply)),
                _ => {}
            }
        }
        Ok(())
    }

    fn ask(
        &mut self,
        rotary: u8,
        command: u8,
        arg: u32,
        status: u8,
        expected: Option<u32>,
        ms: u64,
    ) -> Result<u32> {
        self.pump(Some(rotary))?;
        self.send(rotary, command, arg)?;
        let deadline = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < deadline {
            match self.receive(Some(rotary))? {
                Received::Empty => thread::sleep(Duration::from_millis(1)),
                Received::Irrelevant => {}
                Received::Reply(reply) => {
                    if command == GET_INFO
                        && arg == 0
                        && reply.opcode == ERROR
                        && reply.value == 0
                        && reply.error == COMMAND_ERROR
                    {
                        return Ok(0);
                    }
                    if rejected(&reply) {
                        return Err(reply_error(&reply));
                    }
                    if reply.opcode == status && expected.is_none_or(|value| reply.value == value) {
                        if command == GET_INFO && arg == 0 && reply.value == 0 {
                            return Err(Failure::Device("Invalid info capabilities".into()));
                        }
                        return Ok(reply.value);
                    }
                }
            }
        }
        Err(Failure::Timeout(command))
    }

    fn ping(&mut self, rotary: u8, ms: u64) -> Result<()> {
        self.ask(rotary, PING, 0, READY, Some(0), ms)?;
        Ok(())
    }

    fn info(&mut self, rotary: u8, expected_crc: Option<u32>) -> Result<bool> {
        self.ping(rotary, NORMAL_MS)?;
        self.row(rotary, Phase::Reading, Some(Metadata::default()));
        let capabilities = self.ask(rotary, GET_INFO, 0, 0x80, None, NORMAL_MS)?;
        if capabilities == 0 {
            self.row(rotary, Phase::Legacy, None);
            return Ok(false);
        }
        if capabilities >> 8 != 0x464201 {
            return Err(Failure::Device("Unknown bootloader info format".into()));
        }
        let mut metadata = Metadata::default();
        for (index, entry) in metadata.values.iter_mut().enumerate() {
            if capabilities & (1 << index) != 0 {
                let value = self.ask(
                    rotary,
                    GET_INFO,
                    index as u32 + 1,
                    0x81 + index as u8,
                    None,
                    if index == 4 { 15_000 } else { NORMAL_MS },
                )?;
                if index == 4 && expected_crc.is_some_and(|crc| crc != value) {
                    return Err(Failure::Device(format!(
                        "Image CRC mismatch (received {value:08X})"
                    )));
                }
                *entry = Some(value);
            }
        }
        self.row(rotary, Phase::Ready, Some(metadata));
        Ok(metadata.values[4].is_some())
    }

    fn check_stop(&self) -> Result<()> {
        if self.switches.stop.load(Ordering::Relaxed) {
            Err(Failure::Stopped)
        } else {
            Ok(())
        }
    }

    fn run(&mut self, rotary: u8, action: Action, image: Option<&Image>) -> Result<()> {
        self.pending.remove(&rotary);
        self.check_stop()?;
        if action == Action::Info {
            self.info(rotary, None)?;
            return Ok(());
        }
        if action == Action::Start && self.blocked.contains(&rotary) {
            return Err(Failure::Device(
                "Complete an update before starting this module".into(),
            ));
        }
        self.ping(rotary, NORMAL_MS)?;
        self.check_stop()?;
        if action == Action::Start {
            self.ask(rotary, JUMP_APP, 0, DONE, Some(BASE), NORMAL_MS)?;
            self.row(rotary, Phase::JumpAck, None);
            return Ok(());
        }
        if action == Action::Update && image.is_none() {
            return Err(Failure::Device("No valid firmware image loaded".into()));
        }
        self.blocked.insert(rotary);
        self.row(rotary, Phase::Erasing, Some(Metadata::default()));
        self.ask(rotary, ERASE_ALL, 0, DONE, Some(0), 60_000)?;
        if action == Action::Erase {
            self.row(rotary, Phase::Erased, None);
            return Ok(());
        }
        let image = image.expect("validated update image");
        let total = image.sectors.len();
        // Descending addresses put the codestart sector at the end.
        for (index, (address, sector)) in image.sectors.iter().rev().enumerate() {
            self.check_stop()?;
            self.row(rotary, Phase::Writing { done: index, total }, None);
            self.write_sector(rotary, *address, sector)?;
            self.row(
                rotary,
                Phase::Writing {
                    done: index + 1,
                    total,
                },
                None,
            );
        }
        self.check_stop()?;
        let verified = self.info(rotary, Some(image.crc))?;
        self.blocked.remove(&rotary);
        self.row(
            rotary,
            if verified {
                Phase::Verified
            } else {
                Phase::BlocksAck
            },
            None,
        );
        Ok(())
    }

    fn write_sector(&mut self, rotary: u8, address: u32, sector: &[u8; SECTOR]) -> Result<()> {
        self.ask(
            rotary,
            START_ADDRESS,
            address,
            READY,
            Some(address),
            NORMAL_MS,
        )?;
        self.ask(
            rotary,
            DATA_LENGTH,
            SECTOR as u32,
            READY,
            Some(address),
            NORMAL_MS,
        )?;
        let wait = self.bus.data_interval();
        for (index, data) in sector.as_chunks::<8>().0.iter().enumerate() {
            self.bus
                .send(Frame::full(u16::from(rotary) * 10 + 3, *data))
                .map_err(Failure::Transport)?;
            let next = Instant::now() + wait;
            if index % 8 == 7 {
                self.pump(Some(rotary))?;
            }
            while Instant::now() < next {
                std::hint::spin_loop();
            }
        }
        self.ask(
            rotary,
            WRITE_CRC,
            crc32fast::hash(sector),
            BLOCK_ACK,
            Some(address),
            5000,
        )?;
        Ok(())
    }

    fn report_failure(&self, rotary: u8, error: Failure) -> Result<()> {
        match error {
            Failure::Transport(message) => {
                self.row(rotary, Phase::Failed(message.clone()), None);
                Err(Failure::Transport(message))
            }
            Failure::Stopped => {
                self.row(rotary, Phase::Stopped, None);
                Ok(())
            }
            _ => {
                self.row(rotary, Phase::Failed(error.message()), None);
                Ok(())
            }
        }
    }

    fn work(&mut self, jobs: &Receiver<Job>) -> Result<()> {
        loop {
            self.pump(None)?;
            match jobs.try_recv() {
                Ok(Job::Disconnect) | Err(TryRecvError::Disconnected) => return Ok(()),
                Ok(Job::Control(request)) => {
                    let result = self.control(request);
                    self.publish(Event::ControlSent(result));
                }
                Ok(Job::Power) => self.bus.power(),
                Ok(Job::Scan) => {
                    for rotary in 0..=203 {
                        if self.check_stop().is_err() {
                            break;
                        }
                        match self.ping(rotary, 45) {
                            Ok(()) => {
                                self.row(rotary, Phase::Ready, None);
                                self.pending.insert(rotary);
                            }
                            Err(Failure::Timeout(_)) => {}
                            Err(error) => {
                                self.report_failure(rotary, error)?;
                                break;
                            }
                        }
                    }
                    self.publish(Event::Finished);
                }
                Ok(Job::Batch {
                    action,
                    targets,
                    image,
                }) => {
                    for rotary in targets {
                        if self.check_stop().is_err() {
                            break;
                        }
                        if let Err(error) = self.run(rotary, action, image.as_deref()) {
                            self.report_failure(rotary, error)?;
                            break;
                        }
                    }
                    self.publish(Event::Finished);
                }
                Err(TryRecvError::Empty) => {
                    if let Some(rotary) = self.pending.pop_first() {
                        // Catch info reads also work after a previous manual Stop.
                        // They never program flash and continue pumping for announcements.
                        if let Err(error) = self.info(rotary, None) {
                            self.report_failure(rotary, error)?;
                        }
                    } else {
                        thread::sleep(Duration::from_millis(1));
                    }
                }
            }
        }
    }

    fn control(&mut self, request: Request) -> std::result::Result<(), String> {
        let Request { members, command } = request;
        if members.is_empty() || members.iter().any(|&id| id > 203) {
            return Err("Invalid control targets".into());
        }
        let frame = |id, enabled, reference| Frame {
            id: u16::from(id) * 10,
            len: 3,
            data: control::payload(enabled, reference),
        };
        let send_off = |bus: &mut dyn Bus| {
            let mut first_error = None;
            for &id in &members {
                if let Err(error) = bus.send(frame(id, false, 0)) {
                    first_error.get_or_insert(error);
                }
            }
            first_error.map_or(Ok(()), Err)
        };
        if matches!(command, Command::Off) {
            return send_off(&mut *self.bus);
        }

        let values = self.telemetry.lock().unwrap().snapshot(Instant::now());
        if members.iter().any(|id| {
            !values.get(id).is_some_and(|value| {
                value.electrical.is_some() && matches!(value.status, Some(Status::Ok))
            })
        }) {
            return Err("All group members need fresh measurements and OK status".into());
        }
        let reference = command.reference();
        if reference > (control::MAX_MODULE_CURRENT_A * 10.0) as u16 {
            return Err("Current reference exceeds the firmware limit".into());
        }
        let send: std::result::Result<(), String> = (|| {
            if matches!(command, Command::On(_)) {
                // CAN_RX_CONTROL processes Enable before Reference. Preload
                // the new reference with Enable clear on every target first.
                for &id in &members {
                    self.bus.send(frame(id, false, reference))?;
                }
            }
            for &id in &members {
                self.bus.send(frame(id, true, reference))?;
            }
            Ok(())
        })();
        if let Err(error) = send {
            let cleanup = send_off(&mut *self.bus);
            return Err(format!(
                "{error}. {}",
                if cleanup.is_ok() {
                    "Off queued for the group."
                } else {
                    "Could not queue Off for every module."
                }
            ));
        }
        Ok(())
    }
}

fn rejected(reply: &Reply) -> bool {
    reply.error != NO_ERROR || matches!(reply.opcode, BLOCK_NAK | ERROR)
}

fn reply_error(reply: &Reply) -> Failure {
    Failure::Device(format!(
        "Status 0x{:02X}, error 0x{:04X}, value 0x{:08X}",
        reply.opcode, reply.error, reply.value
    ))
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use super::*;
    use crate::firmware::{bus::Simulation, image::test_image};

    type Trace = Rc<RefCell<Vec<Frame>>>;

    struct AnnouncingBus {
        simulation: Simulation,
        trace: Trace,
        injected: bool,
        telemetry_frame: Option<Frame>,
    }

    impl Bus for AnnouncingBus {
        fn send(&mut self, frame: Frame) -> std::result::Result<(), String> {
            self.trace.borrow_mut().push(frame);
            if frame.id % 10 == 3 && !self.injected {
                self.injected = true;
                self.simulation.power_module(8);
                self.telemetry_frame = Some(Frame {
                    id: 76,
                    len: 2,
                    data: [2, 91, 0, 0, 0, 0, 0, 0],
                });
            }
            self.simulation.send(frame)
        }

        fn read(&mut self) -> std::result::Result<Option<Frame>, String> {
            match self.telemetry_frame.take() {
                Some(frame) => Ok(Some(frame)),
                None => self.simulation.read(),
            }
        }

        fn power(&mut self) {
            self.simulation.power();
        }
    }

    #[test]
    fn catches_later_powerups_during_a_verified_update_and_keeps_catch_armed() {
        let switches = Switches::default();
        switches.catch.store(true, Ordering::Relaxed);
        let (sender, events) = mpsc::channel();
        let trace = Trace::default();
        let mut bus = AnnouncingBus {
            simulation: Simulation::default(),
            trace: Rc::clone(&trace),
            injected: false,
            telemetry_frame: None,
        };
        bus.simulation.power_module(2);
        let telemetry = Mutex::new(LiveTelemetry::default());
        let mut engine = Engine::new(Box::new(bus), &switches, &sender, &telemetry);

        engine.pump(None).unwrap();
        engine.run(2, Action::Update, Some(&test_image())).unwrap();
        assert!(switches.catch.load(Ordering::Relaxed));
        assert!(engine.pending.contains(&8));
        assert_eq!(
            telemetry.lock().unwrap().snapshot(Instant::now())[&7].temperatures,
            [None, Some(51.0), None],
        );
        assert!(
            events
                .try_iter()
                .any(|event| matches!(event, Event::Row(2, Phase::Verified, _)))
        );
        let frames = trace.borrow();
        let addresses: Vec<_> = frames
            .iter()
            .filter(|frame| frame.id == 22 && frame.data[0] == START_ADDRESS)
            .map(|frame| u32::from_le_bytes(frame.data[1..5].try_into().unwrap()))
            .collect();
        assert_eq!(addresses, [BASE + SECTOR as u32, BASE]);
        let late_catch = frames
            .iter()
            .position(|frame| frame.id == 82 && frame.data[0] == ENTER)
            .unwrap();
        let crc_command = frames
            .iter()
            .position(|frame| frame.id == 22 && frame.data[0] == WRITE_CRC)
            .unwrap();
        assert!(late_catch < crc_command);
        drop(frames);

        engine.run(2, Action::Start, None).unwrap();
        let old_count = trace.borrow().len();
        switches.catch.store(false, Ordering::Relaxed);
        engine.bus.power();
        engine.pump(None).unwrap();
        assert_eq!(trace.borrow().len(), old_count);
        assert!(
            events
                .try_iter()
                .any(|event| matches!(event, Event::Row(5, Phase::Announced, _)))
        );
        engine.info(8, None).unwrap();
    }

    #[test]
    fn distinguishes_legacy_block_acks_from_crc_and_blocks_start_after_erase() {
        let switches = Switches::default();
        let (sender, events) = mpsc::channel();
        let mut bus = Simulation::default();
        bus.power_module(1);
        let telemetry = Mutex::new(LiveTelemetry::default());
        let mut engine = Engine::new(Box::new(bus), &switches, &sender, &telemetry);

        engine.pump(None).unwrap();
        engine.run(1, Action::Erase, None).unwrap();
        assert!(matches!(
            engine.run(1, Action::Start, None),
            Err(Failure::Device(_))
        ));
        engine.run(1, Action::Update, Some(&test_image())).unwrap();
        assert!(
            events
                .try_iter()
                .any(|event| matches!(event, Event::Row(1, Phase::BlocksAck, _)))
        );
        engine.run(1, Action::Start, None).unwrap();
    }

    #[test]
    fn preloads_every_target_before_enabling_and_sends_off_without_telemetry() {
        let switches = Switches::default();
        let (sender, _) = mpsc::channel();
        let trace = Trace::default();
        let telemetry = Mutex::new(LiveTelemetry::default());
        let mut engine = Engine::new(
            Box::new(AnnouncingBus {
                simulation: Simulation::default(),
                trace: Rc::clone(&trace),
                injected: false,
                telemetry_frame: None,
            }),
            &switches,
            &sender,
            &telemetry,
        );
        let members = vec![2, 7];
        assert!(
            engine
                .control(Request {
                    members: members.clone(),
                    command: Command::On(2500)
                })
                .is_err()
        );
        assert!(trace.borrow().is_empty());
        for id in [24, 25, 74, 75] {
            let (rotary, payload) = live::decode(id, 8, [0; 8]).unwrap();
            telemetry
                .lock()
                .unwrap()
                .insert(rotary, payload, Instant::now());
        }
        engine
            .control(Request {
                members: members.clone(),
                command: Command::On(2500),
            })
            .unwrap();
        *telemetry.lock().unwrap() = LiveTelemetry::default();
        engine
            .control(Request {
                members,
                command: Command::Off,
            })
            .unwrap();
        let frames: Vec<_> = trace
            .borrow()
            .iter()
            .map(|frame| {
                (
                    frame.id,
                    frame.len,
                    frame.data[0],
                    frame.data[1],
                    frame.data[2],
                )
            })
            .collect();
        assert_eq!(
            frames,
            [
                (20, 3, 0, 0xC4, 9),
                (70, 3, 0, 0xC4, 9),
                (20, 3, 1, 0xC4, 9),
                (70, 3, 1, 0xC4, 9),
                (20, 3, 0, 0, 0),
                (70, 3, 0, 0, 0),
            ]
        );
    }
}
