//! Local Discord Rich Presence over Discord's desktop IPC socket/pipe, implemented from scratch.
//!
//! Sends only explicitly permitted non-secret launcher/game presence fields (never tokens, paths,
//! arguments, accounts, or server addresses). Runs in a background task with bounded
//! timeouts so a missing or unresponsive Discord client never stalls the launcher.

use std::{io, time::Duration};

use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::watch,
    task::JoinHandle,
    time::{Instant, timeout},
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
const IDLE_HEARTBEAT: Duration = Duration::from_secs(120);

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

trait IpcStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> IpcStream for T {}

async fn write_frame(stream: &mut dyn IpcStream, opcode: u32, payload: &[u8]) -> io::Result<()> {
    if payload.len() > MAX_IPC_FRAME_BYTES {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    stream.write_u32_le(opcode).await?;
    stream.write_u32_le(payload.len() as u32).await?;
    stream.write_all(payload).await
}

async fn read_frame(stream: &mut dyn IpcStream) -> io::Result<(u32, Vec<u8>)> {
    let opcode = stream.read_u32_le().await?;
    let length = stream.read_u32_le().await? as usize;
    if length > MAX_IPC_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Discord IPC reply exceeded maximum frame size",
        ));
    }
    let mut body = vec![0; length];
    stream.read_exact(&mut body).await?;
    Ok((opcode, body))
}

async fn open_connection() -> io::Result<Box<dyn IpcStream>> {
    #[cfg(windows)]
    for slot in 0..10 {
        if let Ok(pipe) =
            tokio::net::windows::named_pipe::ClientOptions::new().open(format!(r"\\.\pipe\discord-ipc-{slot}"))
        {
            return Ok(Box::new(pipe));
        }
    }
    #[cfg(unix)]
    {
        use std::path::PathBuf;

        let mut dirs = Vec::new();
        for key in ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"] {
            if let Some(val) = std::env::var_os(key).filter(|val| !val.is_empty()) {
                let base = PathBuf::from(val);
                dirs.push(base.join("app").join("com.discordapp.Discord"));
                dirs.push(base.join("snap.discord"));
                dirs.push(base);
            }
        }
        dirs.push(PathBuf::from("/tmp"));
        for dir in dirs {
            for slot in 0..10 {
                if let Ok(stream) = tokio::net::UnixStream::connect(dir.join(format!("discord-ipc-{slot}"))).await {
                    return Ok(Box::new(stream));
                }
            }
        }
    }
    Err(io::ErrorKind::NotFound.into())
}

async fn wait_for_response(stream: &mut dyn IpcStream, nonce: Option<&str>) -> io::Result<()> {
    for _ in 0..8 {
        let (opcode, body) = read_frame(stream).await?;
        match opcode {
            OP_PING => write_frame(stream, OP_PONG, &body).await?,
            OP_CLOSE => return Err(io::ErrorKind::ConnectionReset.into()),
            OP_FRAME => {
                let value: serde_json::Value = serde_json::from_slice(&body)?;
                let event = value.get("evt").and_then(serde_json::Value::as_str);
                let command = value.get("cmd").and_then(serde_json::Value::as_str);
                if event == Some("ERROR") {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                if match nonce {
                    Some(nonce) => {
                        command == Some("SET_ACTIVITY")
                            && value.get("nonce").and_then(serde_json::Value::as_str) == Some(nonce)
                    },
                    None => command == Some("DISPATCH") && event == Some("READY"),
                } {
                    return Ok(());
                }
            },
            _ => return Err(io::ErrorKind::InvalidData.into()),
        }
    }
    Err(io::ErrorKind::InvalidData.into())
}

async fn connect(app_id: &str) -> io::Result<Box<dyn IpcStream>> {
    timeout(IPC_IO_TIMEOUT, async {
        let mut stream = open_connection().await?;
        let handshake = serde_json::to_vec(&serde_json::json!({"v": 1, "client_id": app_id}))?;
        write_frame(stream.as_mut(), OP_HANDSHAKE, &handshake).await?;
        wait_for_response(stream.as_mut(), None).await?;
        Ok(stream)
    })
    .await?
}

async fn publish(stream: &mut dyn IpcStream, activity: Option<&DiscordActivity>) -> io::Result<()> {
    let nonce = uuid::Uuid::new_v4().to_string();
    let payload = serde_json::to_vec(&serde_json::json!({
        "cmd": "SET_ACTIVITY",
        "args": {"pid": std::process::id(), "activity": activity},
        "nonce": nonce,
    }))?;
    timeout(IPC_IO_TIMEOUT, async {
        write_frame(stream, OP_FRAME, &payload).await?;
        wait_for_response(stream, Some(&nonce)).await
    })
    .await?
}

#[derive(Default)]
struct WorkerSlot {
    sender: Option<watch::Sender<DiscordActivity>>,
    task: Option<JoinHandle<()>>,
}

/// Owns the Discord connection and coalesces presence updates to the latest value.
#[derive(Default)]
pub struct DiscordRpcManager {
    slot: Mutex<WorkerSlot>,
}

impl DiscordRpcManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn sync(&self, config: &DiscordRichPresenceConfig, game: Option<&RunningGameSnapshot>) {
        let mut slot = self.slot.lock();
        let Some(desired) = build_activity(config, game) else {
            slot.sender.take();
            return;
        };
        if let Some(sender) = &slot.sender
            && !sender.is_closed()
        {
            sender.send_if_modified(|current| {
                if *current == desired {
                    return false;
                }
                *current = desired;
                true
            });
            return;
        }

        let Some(app_id) = application_id() else {
            return;
        };
        let (sender, rx) = watch::channel(desired);
        let previous_task = slot.task.take();
        slot.sender = Some(sender);
        slot.task = Some(tokio::spawn(async move {
            if let Some(previous_task) = previous_task {
                let _ = previous_task.await;
            }
            run_worker(app_id, rx).await;
        }));
    }

    /// Clears active presence and waits for the bounded IPC task to exit.
    pub async fn shutdown(&self) {
        let task = {
            let mut slot = self.slot.lock();
            slot.sender.take();
            slot.task.take()
        };
        if let Some(task) = task {
            let _ = task.await;
        }
    }
}

async fn run_worker(app_id: &'static str, mut rx: watch::Receiver<DiscordActivity>) {
    let mut connection = None;
    let mut backoff = RECONNECT_BACKOFF;
    let mut next_publish = Instant::now();
    let mut retry_at = Instant::now();
    loop {
        // A changed activity wakes an existing connection immediately. It does not bypass reconnect backoff.
        let deadline = retry_at.max(next_publish);
        tokio::select! {
            biased;
            changed = rx.changed() => {
                if changed.is_err() {
                    break;
                }
                next_publish = Instant::now();
            },
            _ = tokio::time::sleep_until(deadline) => {},
        }
        if Instant::now() < retry_at {
            continue;
        }
        if connection.is_none() {
            connection = connect(app_id).await.ok();
        }
        if rx.has_changed().is_err() {
            break;
        }
        let desired = rx.borrow_and_update().clone();
        if let Some(stream) = connection.as_mut()
            && publish(stream.as_mut(), Some(&desired)).await.is_ok()
        {
            backoff = RECONNECT_BACKOFF;
            next_publish = Instant::now() + IDLE_HEARTBEAT;
            continue;
        }
        connection = None;
        retry_at = Instant::now() + backoff;
        backoff = (2 * backoff).min(Duration::from_secs(120));
    }

    if let Some(mut stream) = connection {
        let _ = publish(stream.as_mut(), None).await;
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

    #[tokio::test]
    async fn ipc_responds_to_ping_before_accepting_matching_activity_ack() {
        let (mut launcher, mut discord) = tokio::io::duplex(1024);
        let server = async {
            let (opcode, bytes) = read_frame(&mut discord).await.unwrap();
            assert_eq!(opcode, OP_FRAME);
            let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            write_frame(&mut discord, OP_PING, b"keepalive").await.unwrap();
            assert_eq!(read_frame(&mut discord).await.unwrap(), (OP_PONG, b"keepalive".to_vec()));
            let ack = serde_json::json!({"cmd": "SET_ACTIVITY", "nonce": value["nonce"]});
            write_frame(&mut discord, OP_FRAME, &serde_json::to_vec(&ack).unwrap()).await.unwrap();
        };
        let (result, ()) = tokio::join!(publish(&mut launcher, None), server);
        assert!(result.is_ok());

        discord.write_u32_le(OP_FRAME).await.unwrap();
        discord.write_u32_le((MAX_IPC_FRAME_BYTES + 1) as u32).await.unwrap();
        assert_eq!(read_frame(&mut launcher).await.unwrap_err().kind(), io::ErrorKind::InvalidData);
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
