//! Local Discord Rich Presence over Discord's desktop IPC socket/pipe, implemented from scratch.
//!
//! Sends only explicitly permitted non-secret launcher/game presence fields (never tokens, paths,
//! arguments, accounts, or server addresses). Runs on an isolated background thread with bounded
//! timeouts so a missing or unresponsive Discord client never stalls the launcher.

use std::{
    io::{self, Read},
    sync::mpsc::{self, RecvTimeoutError, SyncSender},
    time::{Duration, Instant},
};

use parking_lot::Mutex;
use schema::backend_config::DiscordRichPresenceConfig;
use serde::Serialize;

/// Owner's public Discord Application ID for Aurora Launcher / Aurora Client activity display.
const AURORA_DISCORD_APP_ID: &str = "1553653987545317396";

const OP_HANDSHAKE: u32 = 0;
const OP_FRAME: u32 = 1;
const OP_CLOSE: u32 = 2;
const OP_PING: u32 = 3;
const OP_PONG: u32 = 4;

const MAX_IPC_FRAME_BYTES: usize = 64 * 1024;
const IPC_IO_TIMEOUT: Duration = Duration::from_secs(2);
const RECONNECT_BACKOFF: Duration = Duration::from_secs(15);

pub fn application_id() -> Option<&'static str> {
    validate_application_id(option_env!("AURORA_DISCORD_APPLICATION_ID").unwrap_or(AURORA_DISCORD_APP_ID))
}

fn validate_application_id(raw: &'static str) -> Option<&'static str> {
    let trimmed = raw.trim();
    if (17..=20).contains(&trimmed.len())
        && trimmed.bytes().all(|b| b.is_ascii_digit())
        && trimmed.parse::<u64>().is_ok_and(|v| v > 0)
    {
        Some(trimmed)
    } else {
        None
    }
}

/// Non-secret summary of a running or starting Minecraft instance for presence formatting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningGameSnapshot {
    pub instance_name: String,
    pub minecraft_version: String,
    pub loader_name: String,
    pub started_at_unix_secs: Option<u64>,
    pub launching: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiscordActivity {
    pub details: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamps: Option<DiscordTimestamps>,
    pub assets: DiscordAssets,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiscordTimestamps {
    pub start: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiscordAssets {
    pub large_image: &'static str,
    pub large_text: &'static str,
}

fn sanitize_field(value: &str) -> String {
    value.chars().filter(|c| !c.is_control()).take(64).collect::<String>().trim().to_owned()
}

/// Builds the Discord activity payload strictly from permitted configuration toggles and non-secret facts.
pub fn build_activity(
    config: &DiscordRichPresenceConfig,
    game: Option<&RunningGameSnapshot>,
) -> Option<DiscordActivity> {
    if !config.enabled {
        return None;
    }

    let Some(game) = game else {
        return Some(DiscordActivity {
            details: "In Launcher".into(),
            state: None,
            timestamps: None,
            assets: DiscordAssets {
                large_image: "aurora-logo",
                large_text: "Aurora Launcher",
            },
        });
    };

    let details = if game.launching {
        "Starting Minecraft"
    } else {
        "Playing Minecraft"
    };

    let mut parts = Vec::new();
    if config.show_version {
        let ver = sanitize_field(&game.minecraft_version);
        if !ver.is_empty() {
            parts.push(format!("Minecraft {ver}"));
        }
    }
    if config.show_loader {
        let loader = sanitize_field(&game.loader_name);
        if !loader.is_empty() {
            parts.push(loader);
        }
    }
    if config.show_instance_name {
        let name = sanitize_field(&game.instance_name);
        if !name.is_empty() {
            parts.push(name);
        }
    }

    let state = (!parts.is_empty()).then(|| parts.join(" \u{b7} ").chars().take(128).collect());
    let timestamps = if config.show_elapsed_time && !game.launching {
        game.started_at_unix_secs.map(|start| DiscordTimestamps { start })
    } else {
        None
    };

    Some(DiscordActivity {
        details: details.into(),
        state,
        timestamps,
        assets: DiscordAssets {
            large_image: "aurora-logo",
            large_text: "Aurora Launcher",
        },
    })
}

fn encode_frame(opcode: u32, payload: &[u8]) -> io::Result<Vec<u8>> {
    let len = u32::try_from(payload.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "Discord IPC payload too large"))?;
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(&opcode.to_le_bytes());
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}

fn decode_frame<R: Read>(reader: &mut R) -> io::Result<(u32, Vec<u8>)> {
    let mut header = [0u8; 8];
    reader.read_exact(&mut header)?;
    let opcode = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
    let length = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    if length > MAX_IPC_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Discord IPC reply exceeded maximum frame size",
        ));
    }
    let mut body = vec![0u8; length];
    if length > 0 {
        reader.read_exact(&mut body)?;
    }
    Ok((opcode, body))
}

#[cfg(windows)]
mod transport {
    use std::{
        fs::{File, OpenOptions},
        io::{self, Read, Write},
        os::windows::io::AsRawHandle,
        time::{Duration, Instant},
    };

    use windows::Win32::{Foundation::HANDLE, System::Pipes::PeekNamedPipe};

    use super::{IPC_IO_TIMEOUT, decode_frame, encode_frame};

    pub struct IpcConnection {
        pipe: File,
    }

    impl IpcConnection {
        pub fn connect() -> io::Result<Self> {
            let mut last_err = io::Error::new(io::ErrorKind::NotFound, "Discord IPC pipe not found");
            for slot in 0..10 {
                let path = format!(r"\\.\pipe\discord-ipc-{slot}");
                match OpenOptions::new().read(true).write(true).open(&path) {
                    Ok(pipe) => return Ok(Self { pipe }),
                    Err(err) => last_err = err,
                }
            }
            Err(last_err)
        }

        pub fn send_json(&mut self, opcode: u32, payload: &serde_json::Value) -> io::Result<()> {
            let bytes = serde_json::to_vec(payload).map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err))?;
            let frame = encode_frame(opcode, &bytes)?;
            self.pipe.write_all(&frame)?;
            self.pipe.flush()
        }

        pub fn recv_frame(&mut self) -> io::Result<(u32, Vec<u8>)> {
            let deadline = Instant::now() + IPC_IO_TIMEOUT;
            let handle = HANDLE(self.pipe.as_raw_handle());
            loop {
                let mut available: u32 = 0;
                unsafe {
                    PeekNamedPipe(handle, None, 0, None, Some(&mut available), None)
                        .map_err(|err| io::Error::new(io::ErrorKind::BrokenPipe, err.to_string()))?;
                }
                if available >= 8 {
                    break;
                }
                if Instant::now() >= deadline {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "Timed out waiting for Discord IPC"));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            decode_frame(&mut self.pipe)
        }
    }

    impl Read for IpcConnection {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.pipe.read(buf)
        }
    }
}

#[cfg(unix)]
mod transport {
    use std::{io, os::unix::net::UnixStream, path::PathBuf};

    use super::{IPC_IO_TIMEOUT, decode_frame, encode_frame};

    pub struct IpcConnection {
        stream: UnixStream,
    }

    fn candidate_dirs() -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        for key in ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"] {
            if let Some(val) = std::env::var_os(key)
                && !val.is_empty()
            {
                let base = PathBuf::from(val);
                dirs.push(base.clone());
                dirs.push(base.join("app").join("com.discordapp.Discord"));
                dirs.push(base.join("snap.discord"));
            }
        }
        dirs.push(PathBuf::from("/tmp"));
        dirs
    }

    impl IpcConnection {
        pub fn connect() -> io::Result<Self> {
            let mut last_err = io::Error::new(io::ErrorKind::NotFound, "Discord IPC socket not found");
            for dir in candidate_dirs() {
                for slot in 0..10 {
                    let path = dir.join(format!("discord-ipc-{slot}"));
                    match UnixStream::connect(&path) {
                        Ok(stream) => {
                            let _ = stream.set_read_timeout(Some(IPC_IO_TIMEOUT));
                            let _ = stream.set_write_timeout(Some(IPC_IO_TIMEOUT));
                            return Ok(Self { stream });
                        },
                        Err(err) => last_err = err,
                    }
                }
            }
            Err(last_err)
        }

        pub fn send_json(&mut self, opcode: u32, payload: &serde_json::Value) -> io::Result<()> {
            use std::io::Write;
            let bytes = serde_json::to_vec(payload).map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err))?;
            let frame = encode_frame(opcode, &bytes)?;
            self.stream.write_all(&frame)?;
            self.stream.flush()
        }

        pub fn recv_frame(&mut self) -> io::Result<(u32, Vec<u8>)> {
            decode_frame(&mut self.stream)
        }
    }
}

enum WorkerCommand {
    SetDesired(Option<DiscordActivity>),
    Shutdown,
}

struct WorkerSlot {
    sender: Option<SyncSender<WorkerCommand>>,
    last_desired: Option<DiscordActivity>,
}

/// Thread-safe handle owned by `BackendState` that lazily spawns the Discord IPC worker on first enable.
pub struct DiscordRpcManager {
    slot: Mutex<WorkerSlot>,
}

impl Default for DiscordRpcManager {
    fn default() -> Self {
        Self::new()
    }
}

impl DiscordRpcManager {
    pub fn new() -> Self {
        Self {
            slot: Mutex::new(WorkerSlot {
                sender: None,
                last_desired: None,
            }),
        }
    }

    /// Updates Discord Rich Presence if the computed activity changed. Deduplicated so periodic ticks are free.
    pub fn sync(&self, config: &DiscordRichPresenceConfig, game: Option<&RunningGameSnapshot>) {
        let desired = build_activity(config, game);
        let mut slot = self.slot.lock();
        if slot.last_desired == desired {
            return;
        }
        slot.last_desired = desired.clone();

        if desired.is_none() && slot.sender.is_none() {
            return;
        }

        if slot.sender.is_none() {
            let Some(app_id) = application_id() else {
                log::warn!("Discord Rich Presence disabled: invalid application ID");
                return;
            };
            let (tx, rx) = mpsc::sync_channel::<WorkerCommand>(16);
            match std::thread::Builder::new()
                .name("aurora-discord-rpc".into())
                .spawn(move || run_worker(app_id, rx))
            {
                Ok(_) => slot.sender = Some(tx),
                Err(err) => {
                    log::warn!("Could not spawn Discord Rich Presence worker: {err}");
                    return;
                },
            }
        }

        if let Some(sender) = &slot.sender {
            let _ = sender.try_send(WorkerCommand::SetDesired(desired));
        }
    }

    /// Clears any active presence and terminates the background worker cleanly.
    pub fn shutdown(&self) {
        let sender = {
            let mut slot = self.slot.lock();
            slot.last_desired = None;
            slot.sender.take()
        };
        if let Some(sender) = sender {
            let _ = sender.send(WorkerCommand::Shutdown);
        }
    }
}

fn perform_handshake(conn: &mut transport::IpcConnection, app_id: &str) -> io::Result<()> {
    let payload = serde_json::json!({
        "v": 1,
        "client_id": app_id,
    });
    conn.send_json(OP_HANDSHAKE, &payload)?;
    let (opcode, _body) = conn.recv_frame()?;
    if opcode == OP_CLOSE {
        return Err(io::Error::new(io::ErrorKind::ConnectionReset, "Discord closed IPC during handshake"));
    }
    Ok(())
}

fn send_set_activity(conn: &mut transport::IpcConnection, activity: Option<&DiscordActivity>) -> io::Result<()> {
    let nonce = uuid::Uuid::new_v4().to_string();
    let payload = serde_json::json!({
        "cmd": "SET_ACTIVITY",
        "args": {
            "pid": std::process::id(),
            "activity": activity,
        },
        "nonce": nonce,
    });
    conn.send_json(OP_FRAME, &payload)?;
    let (opcode, body) = conn.recv_frame()?;
    if opcode == OP_PING {
        let pong = serde_json::from_slice(&body).unwrap_or_else(|_| serde_json::json!({}));
        let _ = conn.send_json(OP_PONG, &pong);
    } else if opcode == OP_CLOSE {
        return Err(io::Error::new(io::ErrorKind::ConnectionReset, "Discord closed IPC after SET_ACTIVITY"));
    }
    Ok(())
}

fn disconnect_cleanly(conn_slot: &mut Option<transport::IpcConnection>) {
    if let Some(mut conn) = conn_slot.take() {
        let _ = send_set_activity(&mut conn, None);
        let _ = conn.send_json(OP_CLOSE, &serde_json::json!({}));
    }
}

fn run_worker(app_id: &'static str, rx: mpsc::Receiver<WorkerCommand>) {
    let mut conn: Option<transport::IpcConnection> = None;
    let mut desired: Option<DiscordActivity> = None;
    let mut dirty = false;
    let mut next_connect_at = Instant::now();

    loop {
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(WorkerCommand::SetDesired(next)) => {
                if desired != next {
                    desired = next;
                    dirty = true;
                }
            },
            Ok(WorkerCommand::Shutdown) | Err(RecvTimeoutError::Disconnected) => {
                disconnect_cleanly(&mut conn);
                return;
            },
            Err(RecvTimeoutError::Timeout) => {},
        }

        // Drain any coalesced newer updates.
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                WorkerCommand::SetDesired(next) => {
                    if desired != next {
                        desired = next;
                        dirty = true;
                    }
                },
                WorkerCommand::Shutdown => {
                    disconnect_cleanly(&mut conn);
                    return;
                },
            }
        }

        match &desired {
            None => {
                if conn.is_some() {
                    disconnect_cleanly(&mut conn);
                }
                dirty = false;
            },
            Some(activity) => {
                if conn.is_none() {
                    if Instant::now() < next_connect_at {
                        continue;
                    }
                    match transport::IpcConnection::connect() {
                        Ok(mut new_conn) => match perform_handshake(&mut new_conn, app_id) {
                            Ok(()) => {
                                log::debug!("Connected to Discord Rich Presence IPC");
                                conn = Some(new_conn);
                                dirty = true;
                            },
                            Err(err) => {
                                log::debug!("Discord IPC handshake failed: {err}");
                                next_connect_at = Instant::now() + RECONNECT_BACKOFF;
                                continue;
                            },
                        },
                        Err(_) => {
                            next_connect_at = Instant::now() + RECONNECT_BACKOFF;
                            continue;
                        },
                    }
                }

                if dirty && let Some(active_conn) = conn.as_mut() {
                    if let Err(err) = send_set_activity(active_conn, Some(activity)) {
                        log::debug!("Discord IPC SET_ACTIVITY failed: {err}");
                        conn = None;
                        next_connect_at = Instant::now() + RECONNECT_BACKOFF;
                    } else {
                        dirty = false;
                    }
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_discord_application_id() {
        assert_eq!(application_id(), Some(AURORA_DISCORD_APP_ID));
        assert!(validate_application_id("12345").is_none());
        assert!(validate_application_id("not-a-number-123456").is_none());
        assert!(validate_application_id("000000000000000000").is_none());
    }

    #[test]
    fn encodes_and_decodes_ipc_frames_and_rejects_oversized() {
        let payload = br#"{"v":1,"client_id":"1553653987545317396"}"#;
        let encoded = encode_frame(OP_HANDSHAKE, payload).unwrap();
        let mut cursor = io::Cursor::new(encoded);
        let (op, body) = decode_frame(&mut cursor).unwrap();
        assert_eq!(op, OP_HANDSHAKE);
        assert_eq!(body, payload);

        let mut huge_header = Vec::new();
        huge_header.extend_from_slice(&OP_FRAME.to_le_bytes());
        huge_header.extend_from_slice(&((MAX_IPC_FRAME_BYTES as u32) + 1).to_le_bytes());
        let mut cursor = io::Cursor::new(huge_header);
        assert!(decode_frame(&mut cursor).is_err());
    }

    #[test]
    fn activity_builder_respects_all_privacy_toggles_and_sanitizes() {
        let game = RunningGameSnapshot {
            instance_name: "My\nPrivate\tSMP".into(),
            minecraft_version: "1.21.4".into(),
            loader_name: "Fabric".into(),
            started_at_unix_secs: Some(1_700_000_000),
            launching: false,
        };

        let disabled = DiscordRichPresenceConfig::default();
        assert!(build_activity(&disabled, Some(&game)).is_none());

        let all_on = DiscordRichPresenceConfig {
            enabled: true,
            ..Default::default()
        };
        let idle = build_activity(&all_on, None).unwrap();
        assert_eq!(idle.details, "In Launcher");
        assert!(idle.state.is_none());
        assert!(idle.timestamps.is_none());

        let playing = build_activity(&all_on, Some(&game)).unwrap();
        assert_eq!(playing.details, "Playing Minecraft");
        assert_eq!(playing.state.as_deref(), Some("Minecraft 1.21.4 · Fabric · MyPrivateSMP"));
        assert_eq!(playing.timestamps, Some(DiscordTimestamps { start: 1_700_000_000 }));

        let minimal = DiscordRichPresenceConfig {
            enabled: true,
            show_instance_name: false,
            show_version: false,
            show_loader: false,
            show_elapsed_time: false,
        };
        let private_playing = build_activity(&minimal, Some(&game)).unwrap();
        assert_eq!(private_playing.details, "Playing Minecraft");
        assert!(private_playing.state.is_none());
        assert!(private_playing.timestamps.is_none());

        let mut launching_game = game.clone();
        launching_game.launching = true;
        let starting = build_activity(&all_on, Some(&launching_game)).unwrap();
        assert_eq!(starting.details, "Starting Minecraft");
        assert!(starting.timestamps.is_none());
    }
}
