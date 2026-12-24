//! The side of the running app: takes calls from helpers on this computer.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::thread::JoinHandle;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// How long the app may take for an answer.
const PATIENCE: Duration = Duration::from_secs(10);
/// Longer than any sensible call.
const MAX_CALL: u64 = 16 << 20;

/// Where the helper finds the app, written to a file that only the user can
/// read. Nobody else on this computer, and no web page, knows the token.
#[derive(Serialize, Deserialize)]
pub(crate) struct Address {
    pub port: u16,
    pub token: String,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Request {
    pub token: String,
    pub tool: String,
    pub arguments: Value,
}

/// A call that waits for its answer.
pub struct Call {
    pub tool: String,
    pub arguments: Value,
    /// The error text is for the assistant.
    pub answer: Sender<Result<Value, String>>,
}

/// Takes calls until dropped.
pub struct Listener {
    file: PathBuf,
    port: u16,
    quit: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Listener {
    /// `file` tells helpers where to find the app.
    pub fn start(file: &Path, calls: Sender<Call>) -> std::io::Result<Self> {
        // Reachable from this computer only.
        let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = socket.local_addr()?.port();
        let token = uuid::Uuid::new_v4().to_string();
        write_private(
            file,
            &serde_json::to_string(&Address {
                port,
                token: token.clone(),
            })?,
        )?;
        let quit = Arc::new(AtomicBool::new(false));
        let thread = std::thread::Builder::new()
            .name("assistant".into())
            .spawn({
                let quit = quit.clone();
                move || {
                    for stream in socket.incoming() {
                        if quit.load(Ordering::Relaxed) {
                            return;
                        }
                        let Ok(stream) = stream else { continue };
                        let (token, calls) = (token.clone(), calls.clone());
                        // A stuck helper must not block the others.
                        let _ = std::thread::Builder::new()
                            .name("assistant call".into())
                            .spawn(move || serve(stream, &token, &calls));
                    }
                }
            })?;
        Ok(Self {
            file: file.to_owned(),
            port,
            quit,
            thread: Some(thread),
        })
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.quit.store(true, Ordering::Relaxed);
        let _ = std::fs::remove_file(&self.file);
        // Wakes the thread up.
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, self.port));
        let woken = TcpStream::connect_timeout(&address, Duration::from_secs(1));
        if let Some(thread) = self.thread.take()
            && woken.is_ok()
        {
            let _ = thread.join();
        }
    }
}

fn write_private(file: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Rights only count for a new file.
    let _ = std::fs::remove_file(file);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(file)?.write_all(text.as_bytes())
}

/// One line with the call, one line with the answer.
fn serve(stream: TcpStream, token: &str, calls: &Sender<Call>) {
    let _ = stream.set_read_timeout(Some(PATIENCE));
    let mut line = String::new();
    let read = BufReader::new((&stream).take(MAX_CALL)).read_line(&mut line);
    let request = serde_json::from_str::<Request>(&line).ok();
    let Some(request) = request.filter(|r| read.is_ok() && r.token == token) else {
        return;
    };
    let (answer, answers) = channel();
    let call = Call {
        tool: request.tool,
        arguments: request.arguments,
        answer,
    };
    let result = match calls.send(call) {
        Ok(()) => answers.recv_timeout(PATIENCE).unwrap_or_else(|_| {
            Err("OpenLaser did not answer in time. The call may still be carried out.".into())
        }),
        Err(_) => Err("OpenLaser is closing.".into()),
    };
    if let Ok(mut text) = serde_json::to_string(&result) {
        text.push('\n');
        let _ = (&stream).write_all(text.as_bytes());
    }
}

/// Passes a call on to the running app. The error text is for the assistant.
pub fn ask(file: &Path, tool: &str, arguments: Value) -> Result<Value, String> {
    let not_there = || {
        "OpenLaser is not running, or access for assistants is switched off. The user can switch \
         it on in the app under \"KI-Zugang\"."
            .to_owned()
    };
    let address = std::fs::read_to_string(file).map_err(|_| not_there())?;
    let address: Address = serde_json::from_str(&address).map_err(|_| not_there())?;
    let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, address.port));
    let stream = stream.map_err(|_| not_there())?;
    let request = Request {
        token: address.token,
        tool: tool.to_owned(),
        arguments,
    };
    let exchange = || -> std::io::Result<Result<Value, String>> {
        stream.set_read_timeout(Some(PATIENCE * 2))?;
        let mut text = serde_json::to_string(&request)?;
        text.push('\n');
        (&stream).write_all(text.as_bytes())?;
        let mut line = String::new();
        BufReader::new(&stream).read_line(&mut line)?;
        Ok(serde_json::from_str(&line)?)
    };
    exchange().unwrap_or_else(|e| Err(format!("OpenLaser cannot be reached: {e}")))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn calls_reach_the_app_only_with_the_token() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sub/address.json");
        assert!(
            ask(&file, "x", json!({}))
                .unwrap_err()
                .contains("KI-Zugang")
        );

        let (tx, calls) = channel();
        let listener = Listener::start(&file, tx).unwrap();
        let app = std::thread::spawn(move || {
            let mut answered = 0;
            for call in calls {
                let result = match call.tool.as_str() {
                    "good" => Ok(call.arguments),
                    _ => Err("bad\nluck".into()),
                };
                call.answer.send(result).unwrap();
                answered += 1;
            }
            answered
        });
        let arguments = json!({"text": "Größe\n1"});
        assert_eq!(ask(&file, "good", arguments.clone()), Ok(arguments));
        assert_eq!(ask(&file, "other", json!({})), Err("bad\nluck".into()));

        let text = std::fs::read_to_string(&file).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "readable for others");
        }
        let mut address: Address = serde_json::from_str(&text).unwrap();
        address.token = "guess".into();
        let forged = dir.path().join("forged.json");
        std::fs::write(&forged, serde_json::to_string(&address).unwrap()).unwrap();
        assert!(ask(&forged, "good", json!({})).is_err());

        drop(listener);
        assert!(!file.exists());
        assert_eq!(app.join().unwrap(), 2);
        assert!(ask(&forged, "good", json!({})).is_err());
    }
}
