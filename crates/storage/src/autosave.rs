use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;

use core_model::Project;

use crate::{StorageError, Store};

/// Saves in the background, so that a slow disk never holds up the interface.
/// Dropping it waits until the latest state is on disk.
pub struct Autosave {
    projects: Option<Sender<Project>>,
    results: Receiver<Result<(), StorageError>>,
    thread: Option<JoinHandle<()>>,
}

impl Autosave {
    pub fn start(mut store: Store) -> Result<Self, StorageError> {
        let (projects, incoming) = channel::<Project>();
        let (outgoing, results) = channel();
        let thread = std::thread::Builder::new()
            .name("autosave".into())
            .spawn(move || {
                while let Ok(mut project) = incoming.recv() {
                    // Only the newest state matters.
                    while let Ok(newer) = incoming.try_recv() {
                        project = newer;
                    }
                    // Nobody listens any more while the program is closing.
                    let _ = outgoing.send(store.save(&project));
                }
            })?;
        Ok(Self {
            projects: Some(projects),
            results,
            thread: Some(thread),
        })
    }

    /// Queues the state for saving. Fails only if saving has stopped for good.
    pub fn save(&self, project: Project) -> Result<(), StorageError> {
        self.projects
            .as_ref()
            .and_then(|projects| projects.send(project).ok())
            .ok_or(StorageError::Stopped)
    }

    /// Outcome of the latest save since the last call, if there was one.
    pub fn poll(&self) -> Option<Result<(), StorageError>> {
        self.results.try_iter().last()
    }
}

impl Drop for Autosave {
    fn drop(&mut self) {
        self.projects = None;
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
        }
        drop(autosave);
        assert_eq!(Store::open(&path).unwrap().1, Some(project));
    }
}
