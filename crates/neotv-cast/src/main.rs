//! NeoTV Cast — MS-MICE (Miracast over Infrastructure) receiver compatible with
//! **GNOME Network Displays** (`_display._tcp`, signalling TCP 7250, RTSP `/wfd1.0` on TCP 7236).
//!
//! Advertises this TV over Avahi (`avahi-publish-service`), listens on TCP port 7250 for
//! `SOURCE_READY` messages, and immediately spawns fullscreen low-latency `mpv` with VA-API
//! and PipeWire audio against `rtsp://<sender>:<port>/wfd1.0`. Connecting immediately beats
//! GNOME Network Displays' 500 ms WFD query timeout so `WfdClient` serves standard RTSP
//! (H.264 video + 48 kHz AAC audio) cleanly.

use std::fs;
use std::io::Read;
use std::net::{IpAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const MICE_SIGNALLING_PORT: u16 = 7250;
const DEFAULT_RTSP_PORT: u16 = 7236;
const MICE_VERSION: u8 = 0x01;
const MICE_CMD_SOURCE_READY: u8 = 0x01;

static RUNNING: AtomicBool = AtomicBool::new(true);

extern "C" fn handle_signal(_sig: libc::c_int) {
    RUNNING.store(false, Ordering::SeqCst);
}

fn install_signal_handlers() {
    // SAFETY: `handle_signal` only performs an async-signal-safe atomic store.
    unsafe {
        libc::signal(
            libc::SIGTERM,
            handle_signal as *const () as libc::sighandler_t,
        );
        libc::signal(
            libc::SIGINT,
            handle_signal as *const () as libc::sighandler_t,
        );
    }
}

fn cache_status_path() -> PathBuf {
    let base = std::env::var("XDG_CACHE_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let h = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
            PathBuf::from(h).join(".cache")
        });
    base.join("neotv").join("cast-status")
}

fn write_status(status: &str) {
    let p = cache_status_path();
    if let Some(parent) = p.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(&p, format!("{status}\n"));
}

fn display_name() -> String {
    if let Ok(raw) = fs::read_to_string("/etc/hostname") {
        let name = raw.trim();
        if !name.is_empty() && !name.eq_ignore_ascii_case("localhost") {
            return name.to_string();
        }
    }
    "NeoTV".to_string()
}

fn first_non_loopback_mac() -> Option<String> {
    let entries = fs::read_dir("/sys/class/net").ok()?;
    let mut names: Vec<(String, PathBuf)> = entries
        .flatten()
        .map(|e| (e.file_name().to_string_lossy().to_string(), e.path()))
        .filter(|(n, _)| n != "lo")
        .collect();
    names.sort_by(|a, b| a.0.cmp(&b.0));

    for (_, p) in names {
        if let Ok(mac) = fs::read_to_string(p.join("address")) {
            let m = mac.trim().to_ascii_uppercase();
            if m.len() == 17 && m != "00:00:00:00:00:00" {
                return Some(m);
            }
        }
    }
    None
}

fn spawn_avahi_publisher(name: &str, mac: Option<&str>) -> Option<Child> {
    let mut cmd = Command::new("avahi-publish-service");
    cmd.args([name, "_display._tcp", &MICE_SIGNALLING_PORT.to_string()]);
    if let Some(m) = mac {
        cmd.arg(format!("p2pMAC={m}"));
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()
}

fn stop_child(child: &mut Option<Child>) {
    if let Some(mut c) = child.take() {
        let _ = c.kill();
        let _ = c.wait();
    }
}

fn decode_utf16_le(bytes: &[u8]) -> String {
    let mut units = Vec::with_capacity(bytes.len() / 2);
    for chunk in bytes.chunks_exact(2) {
        units.push(u16::from_le_bytes([chunk[0], chunk[1]]));
    }
    let slice = if units.first() == Some(&0xFEFF) {
        &units[1..]
    } else {
        &units[..]
    };
    String::from_utf16_lossy(slice)
        .trim_matches('\0')
        .trim()
        .to_string()
}

fn parse_source_ready(buf: &[u8], fallback_name: &str) -> (String, u16) {
    let mut sender = fallback_name.to_string();
    let mut rtsp_port = DEFAULT_RTSP_PORT;

    if buf.len() < 4 || buf[2] != MICE_VERSION || buf[3] != MICE_CMD_SOURCE_READY {
        return (sender, rtsp_port);
    }

    let declared = u16::from_be_bytes([buf[0], buf[1]]) as usize;
    let end = if declared >= 4 && declared <= buf.len() {
        declared
    } else {
        buf.len()
    };

    let mut pos = 4usize;
    while pos + 3 <= end {
        let tlv_type = buf[pos];
        let tlv_len = u16::from_be_bytes([buf[pos + 1], buf[pos + 2]]) as usize;
        pos += 3;
        if pos + tlv_len > end {
            break;
        }
        let val = &buf[pos..pos + tlv_len];
        match tlv_type {
            0x00 => {
                // Friendly name: UTF-16LE (often prefixed with BOM 0xFEFF, or UTF-8 fallback).
                let decoded = if val.len() >= 2 && val.len() % 2 == 0 {
                    let s = decode_utf16_le(val);
                    if s.is_empty() {
                        String::from_utf8_lossy(val).trim().to_string()
                    } else {
                        s
                    }
                } else {
                    String::from_utf8_lossy(val).trim().to_string()
                };
                if !decoded.is_empty() {
                    sender = decoded;
                }
            }
            0x02 if val.len() == 2 => {
                let port = u16::from_be_bytes([val[0], val[1]]);
                if port > 0 {
                    rtsp_port = port;
                }
            }
            _ => {}
        }
        pos += tlv_len;
    }

    (sender, rtsp_port)
}

fn format_rtsp_url(ip: IpAddr, port: u16) -> String {
    match ip {
        IpAddr::V4(v4) => format!("rtsp://{v4}:{port}/wfd1.0"),
        IpAddr::V6(v6) => format!("rtsp://[{v6}]:{port}/wfd1.0"),
    }
}

fn spawn_mpv_receiver(url: &str, sender: &str) -> Option<Child> {
    let title = format!("NeoTV Cast — {sender}");
    Command::new("mpv")
        .args([
            "--fs",
            "--ontop",
            "--profile=low-latency",
            "--untimed",
            "--cache=no",
            "--hwdec=auto-safe",
            "--ao=pipewire,pulse,alsa",
            "--force-window=immediate",
            "--keep-open=no",
            "--osc=no",
            &format!("--title={title}"),
            url,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()
}

struct ActiveSession {
    stream: TcpStream,
    mpv: Child,
}

fn stop_session(sess: &mut Option<ActiveSession>) {
    if let Some(mut s) = sess.take() {
        let _ = s.mpv.kill();
        let _ = s.mpv.wait();
        drop(s.stream);
    }
}

fn handle_incoming(mut stream: TcpStream) -> Option<ActiveSession> {
    let peer_ip = stream.peer_addr().ok()?.ip();
    let fallback = peer_ip.to_string();
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));

    let mut buf = [0u8; 2048];
    let n = stream.read(&mut buf).ok()?;
    if n == 0 {
        return None;
    }

    let (sender, rtsp_port) = parse_source_ready(&buf[..n], &fallback);
    let url = format_rtsp_url(peer_ip, rtsp_port);
    eprintln!("[neotv-cast] Incoming cast from '{sender}' -> {url}");

    let _ = stream.set_nonblocking(true);
    let mpv = spawn_mpv_receiver(&url, &sender)?;
    write_status(&format!("casting:{sender}"));
    Some(ActiveSession { stream, mpv })
}

fn main() {
    install_signal_handlers();

    let name = display_name();
    let mac = first_non_loopback_mac();
    let mut avahi_child = spawn_avahi_publisher(&name, mac.as_deref());
    let mut last_avahi_try = Instant::now();

    let listener = match TcpListener::bind(("0.0.0.0", MICE_SIGNALLING_PORT)) {
        Ok(l) => l,
        Err(err) => {
            eprintln!("[neotv-cast] Failed to bind TCP {MICE_SIGNALLING_PORT}: {err}");
            stop_child(&mut avahi_child);
            write_status("stopped");
            std::process::exit(1);
        }
    };
    let _ = listener.set_nonblocking(true);
    write_status("listening");
    eprintln!("[neotv-cast] Advertising '{name}' (_display._tcp:{MICE_SIGNALLING_PORT})");

    let mut session: Option<ActiveSession> = None;
    let mut drain_buf = [0u8; 256];

    while RUNNING.load(Ordering::SeqCst) {
        // Keep Avahi DNS-SD service advertisement alive.
        let need_avahi = match avahi_child.as_mut() {
            Some(child) => matches!(child.try_wait(), Ok(Some(_)) | Err(_)),
            None => last_avahi_try.elapsed() >= Duration::from_secs(5),
        };
        if need_avahi {
            stop_child(&mut avahi_child);
            avahi_child = spawn_avahi_publisher(&name, mac.as_deref());
            last_avahi_try = Instant::now();
        }

        // Accept any new incoming signalling connection.
        if let Ok((stream, _addr)) = listener.accept() {
            stop_session(&mut session);
            if let Some(new_sess) = handle_incoming(stream) {
                session = Some(new_sess);
            } else {
                write_status("listening");
            }
        }

        // Supervise active cast session (disconnect from either PC or TV side).
        let mut ended = false;
        if let Some(sess) = session.as_mut() {
            match sess.mpv.try_wait() {
                Ok(Some(_)) | Err(_) => {
                    ended = true;
                }
                Ok(None) => {}
            }
            if !ended {
                match sess.stream.read(&mut drain_buf) {
                    Ok(0) => ended = true,
                    Ok(_) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(_) => ended = true,
                }
            }
        }
        if ended {
            stop_session(&mut session);
            write_status("listening");
        }

        thread::sleep(Duration::from_millis(150));
    }

    stop_session(&mut session);
    stop_child(&mut avahi_child);
    write_status("stopped");
}
