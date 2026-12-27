//! Background `mpv` JSON IPC controller for NeoTV Music (audio-only, PipeWire output).

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

#[derive(Debug, Clone)]
pub enum MpvEvent {
    Paused(bool),
    Position(f64),
    Duration(f64),
    TrackEnded,
    Unavailable(String),
}

#[derive(Debug)]
enum MpvCmd {
    Load(PathBuf),
    TogglePause,
    SeekAbs(f64),
    SeekRel(f64),
    Stop,
    Quit,
}

pub struct MpvEngine {
    cmd_tx: Sender<MpvCmd>,
    evt_rx: Receiver<MpvEvent>,
    sock_path: PathBuf,
    child_killed: bool,
}

impl MpvEngine {
    pub fn spawn() -> Self {
        let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_string());
        let sock_path = Path::new(&runtime).join(format!("neotv-music-{}.sock", std::process::id()));
        let _ = fs::remove_file(&sock_path);

        let (cmd_tx, cmd_rx) = mpsc::channel::<MpvCmd>();
        let (evt_tx, evt_rx) = mpsc::channel::<MpvEvent>();

        let sock_thread = sock_path.clone();
        thread::Builder::new()
            .name("neotv-mpv-ipc".into())
            .spawn(move || run_mpv_worker(sock_thread, cmd_rx, evt_tx))
            .ok();

        Self {
            cmd_tx,
            evt_rx,
            sock_path,
            child_killed: false,
        }
    }

    pub fn poll(&self) -> Vec<MpvEvent> {
        let mut out = Vec::new();
        while let Ok(evt) = self.evt_rx.try_recv() {
            out.push(evt);
        }
        out
    }

    pub fn load(&self, path: PathBuf) {
        let _ = self.cmd_tx.send(MpvCmd::Load(path));
    }

    pub fn toggle_pause(&self) {
        let _ = self.cmd_tx.send(MpvCmd::TogglePause);
    }

    pub fn seek_abs(&self, secs: f64) {
        let _ = self.cmd_tx.send(MpvCmd::SeekAbs(secs.max(0.0)));
    }

    pub fn seek_rel(&self, delta: f64) {
        let _ = self.cmd_tx.send(MpvCmd::SeekRel(delta));
    }

    pub fn stop(&self) {
        let _ = self.cmd_tx.send(MpvCmd::Stop);
    }

    pub fn quit(&self) {
        let _ = self.cmd_tx.send(MpvCmd::Quit);
    }
}

impl Drop for MpvEngine {
    fn drop(&mut self) {
        if !self.child_killed {
            self.child_killed = true;
            let _ = self.cmd_tx.send(MpvCmd::Quit);
            let _ = fs::remove_file(&self.sock_path);
        }
    }
}

fn spawn_mpv_process(sock_path: &Path) -> Result<Child, String> {
    let sock_arg = format!("--input-ipc-server={}", sock_path.display());
    Command::new("mpv")
        .args([
            "--idle=yes",
            "--no-video",
            "--no-terminal",
            "--audio-display=no",
            "--ao=pipewire,pulse,alsa",
            "--gapless-audio=yes",
            "--volume-max=150",
            "--keep-open=no",
            &sock_arg,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("mpv unavailable: {e}"))
}

fn send_json(stream: &mut UnixStream, payload: &Value) -> bool {
    let mut line = match serde_json::to_string(payload) {
        Ok(s) => s,
        Err(_) => return false,
    };
    line.push('\n');
    stream.write_all(line.as_bytes()).is_ok()
}

fn run_mpv_worker(sock_path: PathBuf, cmd_rx: Receiver<MpvCmd>, evt_tx: Sender<MpvEvent>) {
    let mut child = match spawn_mpv_process(&sock_path) {
        Ok(c) => c,
        Err(msg) => {
            let _ = evt_tx.send(MpvEvent::Unavailable(msg));
            return;
        }
    };

    // Wait up to 3s for mpv to bind its JSON IPC socket.
    let mut stream_opt = None;
    for _ in 0..60 {
        if let Ok(s) = UnixStream::connect(&sock_path) {
            stream_opt = Some(s);
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }

    let Some(mut writer) = stream_opt else {
        let _ = child.kill();
        let _ = child.wait();
        let _ = evt_tx.send(MpvEvent::Unavailable("mpv IPC socket timeout".into()));
        return;
    };

    let Ok(reader_stream) = writer.try_clone() else {
        let _ = child.kill();
        let _ = child.wait();
        return;
    };

    // Observe core playback properties for low-CPU event-driven UI updates.
    for (id, prop) in [(1, "pause"), (2, "time-pos"), (3, "duration")] {
        send_json(&mut writer, &json!({ "command": ["observe_property", id, prop] }));
    }

    // Reader thread parses mpv JSON events.
    let evt_reader = evt_tx.clone();
    thread::Builder::new()
        .name("neotv-mpv-events".into())
        .spawn(move || {
            let buf = BufReader::new(reader_stream);
            for line in buf.lines().map_while(Result::ok) {
                let Ok(v) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                match v.get("event").and_then(Value::as_str) {
                    Some("property-change") => {
                        let name = v.get("name").and_then(Value::as_str).unwrap_or("");
                        match name {
                            "pause" => {
                                if let Some(b) = v.get("data").and_then(Value::as_bool) {
                                    let _ = evt_reader.send(MpvEvent::Paused(b));
                                }
                            }
                            "time-pos" => {
                                if let Some(pos) = v.get("data").and_then(Value::as_f64) {
                                    let _ = evt_reader.send(MpvEvent::Position(pos));
                                }
                            }
                            "duration" => {
                                if let Some(dur) = v.get("data").and_then(Value::as_f64) {
                                    let _ = evt_reader.send(MpvEvent::Duration(dur));
                                }
                            }
                            _ => {}
                        }
                    }
                    Some("end-file") => {
                        if v.get("reason").and_then(Value::as_str) == Some("eof") {
                            let _ = evt_reader.send(MpvEvent::TrackEnded);
                        }
                    }
                    _ => {}
                }
            }
        })
        .ok();

    while let Ok(cmd) = cmd_rx.recv() {
        let payload = match cmd {
            MpvCmd::Load(path) => json!({
                "command": ["loadfile", path.to_string_lossy(), "replace"]
            }),
            MpvCmd::TogglePause => json!({
                "command": ["cycle", "pause"]
            }),
            MpvCmd::SeekAbs(secs) => json!({
                "command": ["seek", secs, "absolute"]
            }),
            MpvCmd::SeekRel(delta) => json!({
                "command": ["seek", delta, "relative"]
            }),
            MpvCmd::Stop => json!({
                "command": ["stop"]
            }),
            MpvCmd::Quit => {
                send_json(&mut writer, &json!({ "command": ["quit"] }));
                break;
            }
        };
        if !send_json(&mut writer, &payload) {
            break;
        }
    }

    let _ = child.kill();
    let _ = child.wait();
    let _ = fs::remove_file(&sock_path);
}
