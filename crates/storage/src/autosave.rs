use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;

use core_model::Project;

use crate::{StorageError, Store};

#[derive(Default)]
struct Waiting {
    project: Option<Project>,
    /// The inner `None` removes it.
    login: Option<Option<String>>,
}

impl Waiting {
    /// Only the newest state matters.
    fn add(&mut self, newer: Waiting) {
        self.project = newer.project.or(self.project.take());
        self.login = newer.login.or(self.login.take());
    }

    /// Whatever fails is tried again with the next change.
    fn write(&mut self, store: &mut Store) -> Result<(), StorageError> {
        if let Some(login) = &self.login {
            store.save_login(login.as_deref())?;
            self.login = None;
        }
        if let Some(project) = &self.project {
            store.save(project)?;
            self.project = None;
        }
        Ok(())
    }
}

/// Saves in the background, so that a slow disk never holds up the interface.
/// Dropping it waits until the latest state is on disk.
pub struct Autosave {
    changes: Option<Sender<Waiting>>,
    results: Receiver<Result<(), StorageError>>,
    thread: Option<JoinHandle<()>>,
}

impl Autosave {
    pub fn start(mut store: Store) -> Result<Self, StorageError> {
        let (changes, incoming) = channel::<Waiting>();
        let (outgoing, results) = channel();
        let thread = std::thread::Builder::new()
            .name("autosave".into())
            .spawn(move || {
                let mut waiting = Waiting::default();
                while let Ok(newer) = incoming.recv() {
                    waiting.add(newer);
                    while let Ok(newer) = incoming.try_recv() {
                        waiting.add(newer);
                    }
                    // Nobody listens any more while the program is closing.
                    let _ = outgoing.send(waiting.write(&mut store));
                }
            })?;
        Ok(Self {
            changes: Some(changes),
            results,
            thread: Some(thread),
        })
    }

    /// Queues the state for saving. Fails only if saving has stopped for good.
    pub fn save(&self, project: Project) -> Result<(), StorageError> {
        self.add(Waiting {
            project: Some(project),
            login: None,
        })
    }

    /// Like [`Self::save`], for the login that protects the program.
    pub fn save_login(&self, login: Option<String>) -> Result<(), StorageError> {
        self.add(Waiting {
            project: None,
            login: Some(login),
        })
    }

    fn add(&self, change: Waiting) -> Result<(), StorageError> {
        self.changes
            .as_ref()
            .and_then(|changes| changes.send(change).ok())
            .ok_or(StorageError::Stopped)
    }

    /// Outcome of the latest save since the last call, if there was one.
    pub fn poll(&self) -> Option<Result<(), StorageError>> {
        self.results.try_iter().last()
    }
}

impl Drop for Autosave {
    fn drop(&mut self) {
        self.changes = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use core_model::InterfaceConfig;

    use super::*;

    #[test]
    fn closing_waits_for_the_latest_state() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.sqlite");
        let autosave = Autosave::start(Store::open(&path).unwrap().0).unwrap();
        let mut project = Project::default();
        for i in 0..50 {
            let interface = InterfaceConfig::new(format!("Laser {i}"));
            project.interfaces.insert(interface.id, interface);
            autosave.save(project.clone()).unwrap();
            autosave.save_login(Some(i.to_string())).unwrap();
        }
        drop(autosave);
        let (store, saved) = Store::open(&path).unwrap();
        assert_eq!(saved, Some(project));
        assert_eq!(store.login().unwrap().as_deref(), Some("49"));
    }
}
