use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use midir::{Ignore, MidiInput, MidiInputConnection};

use crate::{Message, Thru, Tick, TimecodeReader};

/// Name shown to other programs. Names that begin with it are never taken for
/// devices.
pub const NAME: &str = "OpenLaser";
pub(crate) const SCAN_EVERY: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Message(Message),
    Timecode {
        /// Tells apart several devices that send timecode.
        source: u32,
        tick: Tick,
        at: Instant,
    },
    /// The list of devices has changed.
    Inputs(Vec<InputInfo>),
    /// The list of devices to send to has changed.
    Outputs(Vec<InputInfo>),
    /// A device is gone, so notes still held on it will never be released.
    Lost,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputInfo {
    pub name: String,
    /// Why nothing arrives from this device, e.g. because another program has
    /// it. Tried again all the time.
    pub problem: Option<String>,
}

/// Where devices come from.
pub(crate) trait Ports {
    type Connection;
    /// Id and name of every device.
    fn list(&self) -> Vec<(String, String)>;
    fn open(&self, id: &str) -> Result<Self::Connection, String>;
}

/// Follows devices being plugged in and out.
pub(crate) struct Watcher<P: Ports> {
    pub ports: P,
    open: BTreeMap<String, P::Connection>,
    known: Vec<InputInfo>,
}

impl<P: Ports> Watcher<P> {
    pub fn new(ports: P) -> Self {
        Self {
            ports,
            open: BTreeMap::new(),
            known: Vec::new(),
        }
    }

    pub fn known(&self) -> &[InputInfo] {
        &self.known
    }

    pub fn scan(&mut self, report: &impl Fn(Event)) {
        let list = self.ports.list();
        let ids: BTreeSet<_> = list.iter().map(|(id, _)| id.clone()).collect();
        let before = self.open.len();
        self.open.retain(|id, _| ids.contains(id));
        if self.open.len() < before {
            report(Event::Lost);
        }
        let mut infos = Vec::new();
        for (id, name) in list {
            let mut problem = None;
            if !self.open.contains_key(&id) {
                match self.ports.open(&id) {
                    Ok(connection) => drop(self.open.insert(id, connection)),
                    Err(error) => problem = Some(error),
                }
            }
            infos.push(InputInfo { name, problem });
        }
        if infos != self.known {
            self.known.clone_from(&infos);
            report(Event::Inputs(infos));
        }
    }
}

struct SystemPorts<F> {
    // On macOS the list only stays up to date if the first client was created on
    // the main thread, see `MidiInputs::start`.
    client: MidiInput,
    report: F,
    thru: Option<Thru>,
}

impl<F: Fn(Event) + Clone + Send + 'static> Ports for SystemPorts<F> {
    type Connection = MidiInputConnection<()>;

    fn list(&self) -> Vec<(String, String)> {
        let ports = self.client.ports().into_iter();
        ports
            // A device may disappear between listing and asking for its name.
            .filter_map(|port| Some((port.id(), self.client.port_name(&port).ok()?)))
            .filter(|(_, name)| !is_own(name))
            .collect()
    }

    fn open(&self, id: &str) -> Result<Self::Connection, String> {
        let client = new_client()?;
        let port = client.find_port_by_id(id).ok_or("Gerät ist weg.")?;
        client
            .connect(
                &port,
                NAME,
                callback(self.report.clone(), self.thru.clone()),
                (),
            )
            .map_err(|e| e.to_string())
    }
}

fn new_client() -> Result<MidiInput, String> {
    let mut client = MidiInput::new(NAME).map_err(|e| e.to_string())?;
    // Ignoring "time" would drop the timecode as well.
    client.ignore(Ignore::ActiveSense);
    Ok(client)
}

/// The connections of this app show up in the list of devices, too. Listening to
/// them would send everything round in a circle.
pub(crate) fn is_own(name: &str) -> bool {
    name.starts_with(NAME)
}

fn callback(report: impl Fn(Event), thru: Option<Thru>) -> impl FnMut(u64, &[u8], &mut ()) {
    static SOURCES: AtomicU32 = AtomicU32::new(0);
    let source = SOURCES.fetch_add(1, Ordering::Relaxed);
    let mut timecode = TimecodeReader::default();
    move |_, bytes, ()| {
        if let Some(thru) = &thru {
            thru.pass_on(source, bytes);
        }
        if let Some(tick) = timecode.read(bytes) {
            let at = Instant::now();
            report(Event::Timecode { source, tick, at });
        } else if let Some(message) = Message::parse(bytes) {
            report(Event::Message(message));
        }
    }
}

/// An input of our own that other programs on this computer can play to.
/// Windows has no such thing.
#[cfg(unix)]
fn open_virtual(
    report: impl Fn(Event) + Send + 'static,
    thru: Option<Thru>,
    name: &str,
) -> Option<MidiInputConnection<()>> {
    use midir::os::unix::VirtualInput;
    let client = new_client().ok()?;
    client.create_virtual(name, callback(report, thru), ()).ok()
}

/// All MIDI inputs of the computer, open until dropped.
pub struct MidiInputs {
    #[cfg(unix)]
    _virtual: Option<MidiInputConnection<()>>,
    quit: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl MidiInputs {
    /// Call it on the main thread. `report` is called on several threads and must
    /// not wait for long. Timecode goes to `thru` as well. Fails if the system has no
    /// MIDI at all. Other programs see `name`, usually [`NAME`].
    pub fn start(
        name: &str,
        report: impl Fn(Event) + Clone + Send + 'static,
        thru: Option<Thru>,
    ) -> Result<Self, String> {
        let ports = SystemPorts {
            client: new_client()?,
            report: report.clone(),
            thru: thru.clone(),
        };
        // Windows has no inputs of our own.
        #[cfg(not(unix))]
        let _ = name;
        #[cfg(unix)]
        let own_input = open_virtual(report.clone(), thru, name);
        let (quit, end) = channel();
        let thread = std::thread::Builder::new()
            .name("midi devices".into())
            .spawn(move || watch(Watcher::new(ports), &report, &end))
            .map_err(|e| e.to_string())?;
        Ok(Self {
            #[cfg(unix)]
            _virtual: own_input,
            quit: Some(quit),
            thread: Some(thread),
        })
    }
}

fn watch<P: Ports>(mut watcher: Watcher<P>, report: &impl Fn(Event), end: &Receiver<()>) {
    loop {
        watcher.scan(report);
        if end.recv_timeout(SCAN_EVERY) != Err(RecvTimeoutError::Timeout) {
            return;
        }
    }
}

impl Drop for MidiInputs {
    fn drop(&mut self) {
        self.quit = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// Devices as id, and whether another program has them.
    struct Fake(RefCell<Vec<(&'static str, bool)>>);

    impl Ports for Fake {
        type Connection = ();
        fn list(&self) -> Vec<(String, String)> {
            let devices = self.0.borrow();
            let named = |(id, _): &(&str, bool)| (id.to_string(), id.to_uppercase());
            devices.iter().map(named).collect()
        }
        fn open(&self, id: &str) -> Result<(), String> {
            let devices = self.0.borrow();
            let busy = devices.iter().any(|(d, busy)| *d == id && *busy);
            if busy { Err("belegt".into()) } else { Ok(()) }
        }
    }

    fn info(name: &str, problem: Option<&str>) -> InputInfo {
        InputInfo {
            name: name.into(),
            problem: problem.map(Into::into),
        }
    }

    #[test]
    fn devices_come_go_and_come_back() {
        let mut watcher = Watcher::new(Fake(RefCell::default()));
        let mut scan = |devices: &[(&'static str, bool)]| {
            *watcher.ports.0.borrow_mut() = devices.to_vec();
            let events = RefCell::new(Vec::new());
            watcher.scan(&|event| events.borrow_mut().push(event));
            events.into_inner()
        };
        assert_eq!(scan(&[]), []);
        let both = vec![info("A", None), info("B", Some("belegt"))];
        assert_eq!(scan(&[("a", false), ("b", true)]), [Event::Inputs(both)]);
        assert_eq!(scan(&[("a", false), ("b", true)]), [], "nothing new");
        let both = vec![info("A", None), info("B", None)];
        assert_eq!(scan(&[("a", false), ("b", false)]), [Event::Inputs(both)]);
        let rest = vec![info("B", None)];
        assert_eq!(scan(&[("b", false)]), [Event::Lost, Event::Inputs(rest)]);
        let both = vec![info("A", None), info("B", None)];
        assert_eq!(scan(&[("a", false), ("b", false)]), [Event::Inputs(both)]);
    }
}
