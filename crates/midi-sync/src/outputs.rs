use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use core_model::{MidiSettings, SendTimecode, Transport};
use midir::{MidiOutput, MidiOutputConnection};

use crate::inputs::{NAME, Ports, SCAN_EVERY, Watcher, is_own};
use crate::sequencer::Sequencer;
use crate::{Event, InputInfo, Song};

/// While a song runs, the thread looks this often if something is due.
const TICK: Duration = Duration::from_millis(1);

enum Order {
    Settings(MidiSettings),
    Song(Song),
    Transport(Transport),
    Thru {
        source: u32,
        bytes: [u8; 10],
        length: usize,
    },
    Opened(String, MidiOutputConnection),
    Closed(String),
    Quit,
}

/// Passes incoming timecode on without a detour.
#[derive(Clone)]
pub struct Thru {
    enabled: Arc<AtomicBool>,
    orders: Sender<Order>,
}

impl Thru {
    pub(crate) fn pass_on(&self, source: u32, message: &[u8]) {
        let is_timecode = matches!(message, [0xf1, _] | [0xf0, 0x7f, _, 1, 1, _, _, _, _, 0xf7]);
        if is_timecode && self.enabled.load(Ordering::Relaxed) {
            let length = message.len();
            let mut bytes = [0; 10];
            bytes[..length].copy_from_slice(message);
            let _ = self.orders.send(Order::Thru {
                source,
                bytes,
                length,
            });
        }
    }
}

/// Finds the devices that are switched on and hands them to the sending thread.
struct SystemPorts {
    client: MidiOutput,
    wanted: Vec<String>,
    orders: Sender<Order>,
}

/// Closes the device when it is dropped.
struct Opened {
    id: String,
    orders: Sender<Order>,
}

impl Drop for Opened {
    fn drop(&mut self) {
        let _ = self
            .orders
            .send(Order::Closed(std::mem::take(&mut self.id)));
    }
}

impl SystemPorts {
    fn names(&self) -> Vec<(String, String)> {
        let ports = self.client.ports().into_iter();
        ports
            .filter_map(|port| Some((port.id(), self.client.port_name(&port).ok()?)))
            .filter(|(_, name)| !is_own(name))
            .collect()
    }
}

impl Ports for SystemPorts {
    type Connection = Opened;

    fn list(&self) -> Vec<(String, String)> {
        let mut names = self.names();
        names.retain(|(_, name)| self.wanted.contains(name));
        names
    }

    fn open(&self, id: &str) -> Result<Opened, String> {
        let client = MidiOutput::new(NAME).map_err(|e| e.to_string())?;
        let port = client.find_port_by_id(id).ok_or("Gerät ist weg.")?;
        let connection = client.connect(&port, NAME).map_err(|e| e.to_string())?;
        let _ = self.orders.send(Order::Opened(id.to_owned(), connection));
        Ok(Opened {
            id: id.to_owned(),
            orders: self.orders.clone(),
        })
    }
}

/// An output of our own that other programs on this computer can listen to.
/// Windows has no such thing.
#[cfg(unix)]
fn open_virtual(name: &str) -> Option<MidiOutputConnection> {
    use midir::os::unix::VirtualOutput;
    MidiOutput::new(NAME).ok()?.create_virtual(name).ok()
}

#[cfg(not(unix))]
fn open_virtual(_name: &str) -> Option<MidiOutputConnection> {
    None
}

/// Sends timecode and notes until dropped. No call waits.
pub struct MidiOutputs {
    orders: Sender<Order>,
    enabled: Arc<AtomicBool>,
    wanted: Option<Sender<Vec<String>>>,
    settings: MidiSettings,
    threads: Vec<JoinHandle<()>>,
}

impl MidiOutputs {
    /// Call it on the main thread. `epoch` is the zero of the common clock.
    /// `report` gets [`Event::Outputs`]. Other programs see `name`, usually
    /// [`crate::NAME`].
    pub fn start(
        name: &str,
        epoch: Instant,
        report: impl Fn(Event) + Send + 'static,
    ) -> Result<Self, String> {
        let (orders, incoming) = channel();
        let ports = SystemPorts {
            client: MidiOutput::new(NAME).map_err(|e| e.to_string())?,
            wanted: Vec::new(),
            orders: orders.clone(),
        };
        let own = open_virtual(name);
        let (wanted, changes) = channel();
        let sender = std::thread::Builder::new()
            .name("midi out".into())
            .spawn(move || send_all(epoch, own, &incoming))
            .map_err(|e| e.to_string())?;
        let mut outputs = Self {
            orders,
            enabled: Arc::default(),
            wanted: Some(wanted),
            settings: MidiSettings::default(),
            threads: vec![sender],
        };
        let watcher = std::thread::Builder::new()
            .name("midi out devices".into())
            .spawn(move || watch(Watcher::new(ports), &report, &changes))
            .map_err(|e| e.to_string())?;
        outputs.threads.push(watcher);
        Ok(outputs)
    }

    /// For [`crate::MidiInputs::start`].
    pub fn thru(&self) -> Thru {
        Thru {
            enabled: self.enabled.clone(),
            orders: self.orders.clone(),
        }
    }

    pub fn set_settings(&mut self, settings: &MidiSettings) {
        if *settings == self.settings {
            return;
        }
        self.settings = settings.clone();
        let thru = settings.send_timecode == SendTimecode::Thru;
        self.enabled.store(thru, Ordering::Relaxed);
        if let Some(wanted) = &self.wanted {
            let _ = wanted.send(settings.outputs.clone());
        }
        let _ = self.orders.send(Order::Settings(settings.clone()));
    }

    pub fn set_song(&self, song: Song) {
        let _ = self.orders.send(Order::Song(song));
    }

    pub fn set_transport(&self, transport: Transport) {
        let _ = self.orders.send(Order::Transport(transport));
    }
}

impl Drop for MidiOutputs {
    fn drop(&mut self) {
        let _ = self.orders.send(Order::Quit);
        self.wanted = None;
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

fn watch(
    mut watcher: Watcher<SystemPorts>,
    report: &impl Fn(Event),
    changes: &Receiver<Vec<String>>,
) {
    let mut known = None;
    loop {
        watcher.scan(&|_| {});
        let names = watcher.ports.names().into_iter();
        let problem = |name: &str| {
            let mut opened = watcher.known().iter();
            opened.find(|i| i.name == name)?.problem.clone()
        };
        let infos: Vec<_> = names
            .map(|(_, name)| InputInfo {
                problem: problem(&name),
                name,
            })
            .collect();
        if known.as_ref() != Some(&infos) {
            known = Some(infos.clone());
            report(Event::Outputs(infos));
        }
        match changes.recv_timeout(SCAN_EVERY) {
            Ok(wanted) => watcher.ports.wanted = wanted,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn send_all(epoch: Instant, mut own: Option<MidiOutputConnection>, orders: &Receiver<Order>) {
    /// Another device may take over the timecode after this silence.
    const SILENCE: Duration = Duration::from_secs(1);
    let mut devices = BTreeMap::<String, MidiOutputConnection>::new();
    let mut sequencer = Sequencer::default();
    let mut passed_on: Option<(u32, Instant)> = None;
    loop {
        let wait = if sequencer.is_running() {
            TICK
        } else {
            SCAN_EVERY
        };
        let order = match orders.recv_timeout(wait) {
            Ok(order) => Some(order),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let mut quit = false;
        let mut opened = None;
        let mut send = |message: &[u8]| {
            for device in devices.values_mut().chain(&mut own) {
                // A device that is gone is noticed by the other thread.
                let _ = device.send(message);
            }
        };
        match order {
            None => {}
            Some(Order::Settings(settings)) => {
                let own_timecode = settings.send_timecode == SendTimecode::Own;
                sequencer.send_timecode(own_timecode.then_some(settings.frame_rate));
            }
            Some(Order::Song(song)) => sequencer.set_song(song, &mut send),
            Some(Order::Transport(transport)) => sequencer.set_transport(transport, &mut send),
            Some(Order::Thru {
                source,
                bytes,
                length,
            }) => {
                let now = Instant::now();
                let blocked = passed_on.is_some_and(|(s, at)| s != source && now - at < SILENCE);
                if !blocked {
                    passed_on = Some((source, now));
                    send(&bytes[..length]);
                }
            }
            Some(Order::Opened(id, device)) => opened = Some((id, Some(device))),
            Some(Order::Closed(id)) => opened = Some((id, None)),
            Some(Order::Quit) => {
                sequencer.release_all(&mut send);
                quit = true;
            }
        }
        if quit {
            return;
        }
        sequencer.run(epoch.elapsed().as_secs_f64(), &mut send);
        match opened {
            Some((id, Some(device))) => drop(devices.insert(id, device)),
            Some((id, None)) => {
                // Switched off in the middle of a note: it must not go on for ever.
                if let Some(mut device) = devices.remove(&id) {
                    for channel in 0..16 {
                        let _ = device.send(&[0xb0 | channel, 123, 0]);
                    }
                }
            }
            None => {}
        }
    }
}
