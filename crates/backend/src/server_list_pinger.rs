// Code adapted from https://gist.github.com/ThatGravyBoat/fcdab4a3562b082f82e09e6263cc0210
// Licensed as MIT Copyright (c) 2026 ThatGravyBoat

use std::{sync::Arc, time::{Duration, Instant}};

use bridge::instance::{ConnectionCheck, InstanceID, PingConnection, PreviousPing};
use hickory_resolver::name_server::TokioConnectionProvider;
use once_cell::sync::OnceCell;
use parking_lot::RwLock;
use rc_zip_sync::ReadZip;
use rustc_hash::{FxHashMap, FxHashSet};
use schema::server_status::ServerStatus;
use tokio::net::TcpStream;
use ustr::Ustr;
use std::io::{Cursor, Error, ErrorKind};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::Semaphore;

use crate::BackendState;

const MINECRAFT_PORT: u16 = 25565;
const TIMEOUT: Duration = Duration::from_secs(5);
const FALLBACK_PROTOCOL_VERSION: i32 = 774;

struct StatusReply {
    status: ServerStatus,
    ping: Option<Duration>,
    source: Option<std::net::IpAddr>,
}

pub struct ServerListPinger {
    data: Arc<RwLock<FxHashMap<(Arc<str>, i32), PingEntry>>>,
    start: Instant,
    resolver: OnceCell<Option<Box<hickory_resolver::Resolver<TokioConnectionProvider>>>>,
    protocol_versions: Arc<RwLock<FxHashMap<Ustr, i32>>>,
    ping_semaphore: Arc<Semaphore>,
    connection_check: Semaphore,
    pending_refresh: Arc<parking_lot::Mutex<FxHashSet<InstanceID>>>,
}

enum PingEntry {
    Loading {
        instances: FxHashSet<InstanceID>,
    },
    Loaded {
        status: Arc<ServerStatus>,
        ping: Option<Duration>,
        /// Only a complete manual check can serve as a comparison for another one.
        checked: Option<(Instant, Option<PingConnection>)>,
    },
    Failed,
}

pub enum PingResult {
    Pinging,
    Loaded {
        status: Arc<ServerStatus>,
        ping: Option<Duration>
    },
    Error,
}

impl ServerListPinger {
    pub fn new() -> Self {
        Self {
            data: Default::default(),
            start: Instant::now(),
            resolver: OnceCell::new(),
            protocol_versions: Default::default(),
            ping_semaphore: Arc::new(Semaphore::new(8)),
            connection_check: Semaphore::new(1),
            pending_refresh: Default::default(),
        }
    }

    fn load_minecraft_data_version(file: std::fs::File) -> Option<i32> {
        let archive = file.read_zip().ok()?;
        let version_json = archive.by_name("version.json")?;
        let bytes = version_json.bytes().ok()?;

        let Ok(serde_json::Value::Object(json)) = serde_json::from_slice(&bytes) else {
            return None
        };

        let protocol_version = json.get("protocol_version")?;
        protocol_version.as_i64().map(|v| v as i32)
    }

    pub fn load_status(backend: &Arc<BackendState>, server: Arc<str>, version: Ustr, instance: InstanceID) -> PingResult {
        let protocol_version = {
            let mut protocol_versions = backend.server_list_pinger.protocol_versions.upgradable_read();
            let mut protocol_version = protocol_versions.get(&version).copied();

            if protocol_version.is_none() {
                let minecraft_jar_pathname = format!("net/minecraft/{0}/minecraft-client-{0}.jar", version);
                let minecraft_jar_path = backend.directories.libraries_dir.join(minecraft_jar_pathname);
                if let Ok(minecraft_jar) = std::fs::File::open(minecraft_jar_path) {
                    let protocol_version_number = Self::load_minecraft_data_version(minecraft_jar).unwrap_or(FALLBACK_PROTOCOL_VERSION);
                    protocol_versions.with_upgraded(|upgraded| {
                        upgraded.insert(version, protocol_version_number);
                    });
                    protocol_version = Some(protocol_version_number);
                }
            }

            protocol_version.unwrap_or(FALLBACK_PROTOCOL_VERSION)
        };

        let key = (server.clone(), protocol_version);
        {
            let mut data = backend.server_list_pinger.data.write();
            if let Some(existing) = data.get_mut(&key) {
                match existing {
                    PingEntry::Loading { instances } => {
                        instances.insert(instance);
                        return PingResult::Pinging;
                    },
                    PingEntry::Loaded { status, ping, .. } => {
                        return PingResult::Loaded { status: status.clone(), ping: ping.clone() };
                    },
                    PingEntry::Failed => {
                        return PingResult::Error;
                    },
                }
            }
            if backend.gameplay.network_deferred() {
                drop(data);
                // Re-read servers.dat after the match. An address may be removed while paused.
                Self::schedule_refresh(backend, [instance]);
                return PingResult::Pinging;
            }
            let mut instances = FxHashSet::default();
            instances.insert(instance);
            if data.len() >= 512 {
                data.retain(|_, entry| matches!(entry, PingEntry::Loading { .. }));
            }
            data.insert(key.clone(), PingEntry::Loading { instances });
        }

        let backend = backend.clone();
        tokio::spawn(async move {
            let pinger = &backend.server_list_pinger;
            let entry = backend
                .gameplay
                .until_network_paused(pinger.automatic_ping(&server, protocol_version))
                .await;
            let instances = pinger.finish_loading(&key, entry);
            Self::schedule_refresh(&backend, instances);
        });

        PingResult::Pinging
    }

    async fn automatic_ping(&self, server: &str, protocol: i32) -> PingEntry {
        let Some((host, port)) = server_endpoint(server) else {
            return PingEntry::Failed;
        };
        let _permit = self.ping_semaphore.acquire().await;
        match self.request_status(host, port, protocol, false).await {
            Ok(StatusReply { status, ping, .. }) => PingEntry::Loaded {
                status: Arc::new(status),
                ping,
                checked: None,
            },
            Err(_) => PingEntry::Failed,
        }
    }

    /// A deferred ping leaves no cached failure. Preserve a newer manual check if it completed first.
    fn finish_loading(&self, key: &(Arc<str>, i32), result: Option<PingEntry>) -> FxHashSet<InstanceID> {
        let mut data = self.data.write();
        let Some(PingEntry::Loading { instances }) = data.get_mut(key) else {
            return FxHashSet::default();
        };
        let waiting = std::mem::take(instances);
        if let Some(result) = result {
            data.insert(key.clone(), result);
        } else {
            data.remove(key);
        }
        waiting
    }

    /// Coalesce ping completions and deferred requests into one list reload per instance.
    fn schedule_refresh(backend: &Arc<BackendState>, instances: impl IntoIterator<Item = InstanceID>) {
        let to_schedule: Vec<_> = {
            let mut pending = backend.server_list_pinger.pending_refresh.lock();
            instances.into_iter().filter(|id| pending.insert(*id)).collect()
        };
        if to_schedule.is_empty() {
            return;
        }
        let backend = backend.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            backend.gameplay.wait_for_background().await;
            {
                let mut pending = backend.server_list_pinger.pending_refresh.lock();
                for id in &to_schedule {
                    pending.remove(id);
                }
            }
            let mut state = backend.instance_state.write();
            for id in to_schedule {
                if let Some(instance) = state.instances.get_mut(id) {
                    instance.mark_servers_dirty(&backend, true);
                }
            }
        });
    }

    /// A user-requested check on one saved server. Never start a series for an entire list.
    pub(crate) async fn check_connection(
        &self,
        backend: &Arc<BackendState>,
        id: InstanceID,
        address: Arc<str>,
    ) -> ConnectionCheck {
        let Ok(_permit) = self.connection_check.try_acquire() else {
            return ConnectionCheck::Busy;
        };
        let version = {
            let mut state = backend.instance_state.write();
            let Some(instance) = state.instances.get_mut(id).filter(|instance| instance.has_saved_server(&address))
            else {
                return ConnectionCheck::Unavailable;
            };
            instance.configuration.get().minecraft_version
        };
        let protocol = self.protocol_versions.read().get(&version).copied().unwrap_or(FALLBACK_PROTOCOL_VERSION);
        let Some((host, port)) = server_endpoint(&address) else {
            return ConnectionCheck::Unavailable;
        };
        let (mut result, status) = self.measure(host, port, protocol, &backend.gameplay).await;
        if let Some(status) = status {
            let instances = self.record_check((address, protocol), status, &mut result, Instant::now());
            Self::schedule_refresh(backend, [id]);
            Self::schedule_refresh(backend, instances);
        }
        result
    }

    /// Reuse the existing status cache, keyed by saved address and Minecraft protocol.
    /// Automatic pings and incomplete checks have different sample counts.
    fn record_check(
        &self,
        key: (Arc<str>, i32),
        status: ServerStatus,
        result: &mut ConnectionCheck,
        now: Instant,
    ) -> FxHashSet<InstanceID> {
        let ConnectionCheck::Measured {
            median,
            replies,
            connection,
            previous,
            ..
        } = result
        else {
            return FxHashSet::default();
        };
        let entry = PingEntry::Loaded {
            status: Arc::new(status),
            ping: Some(*median),
            checked: (*replies == 3).then_some((now, *connection)),
        };
        match self.data.write().insert(key, entry) {
            Some(PingEntry::Loading { instances }) => return instances,
            Some(PingEntry::Loaded {
                ping: Some(median),
                checked: Some((at, connection)),
                ..
            }) if *replies == 3 => {
                let age = now.saturating_duration_since(at);
                if age <= Duration::from_secs(600) {
                    *previous = Some(PreviousPing {
                        median,
                        connection,
                        age,
                    });
                }
            },
            _ => {},
        }
        FxHashSet::default()
    }

    async fn measure(
        &self,
        host: &str,
        port: Option<u16>,
        protocol: i32,
        gameplay: &aurora::gameplay::Gameplay,
    ) -> (ConnectionCheck, Option<ServerStatus>) {
        gameplay
            .until_network_paused(self.sample_pings(host, port, protocol))
            .await
            .unwrap_or((ConnectionCheck::Paused, None))
    }

    async fn sample_pings(
        &self,
        host: &str,
        port: Option<u16>,
        protocol: i32,
    ) -> (ConnectionCheck, Option<ServerStatus>) {
        let mut samples = Vec::with_capacity(3);
        #[cfg(windows)]
        let mut routes = Vec::with_capacity(3);
        let mut latest = None;
        for attempt in 0..3 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            let check = self.request_status(host, port, protocol, cfg!(windows));
            if let Ok(Ok(StatusReply {
                status,
                ping: Some(ping),
                source,
            })) = tokio::time::timeout(Duration::from_secs(4), check).await
            {
                latest = Some(status);
                samples.push(ping);
                #[cfg(windows)]
                routes.push(match source {
                    Some(ip) => tokio::task::spawn_blocking(move || aurora::system_activity::ConnectionSample::read(ip))
                        .await
                        .ok()
                        .flatten()
                        .map(|sample| (ip, sample)),
                    None => None,
                });
                #[cfg(not(windows))]
                let _ = source;
            }
        }
        #[cfg(windows)]
        let route = ping_connection(&routes);
        #[cfg(not(windows))]
        let route = None;
        let mut result = summarize(&mut samples);
        if let ConnectionCheck::Measured { connection, .. } = &mut result {
            *connection = route;
        }
        (result, latest)
    }

    async fn request_status(
        &self,
        host: &str,
        port: Option<u16>,
        protocol: i32,
        capture_source: bool,
    ) -> std::io::Result<StatusReply> {
        let port = port.unwrap_or(MINECRAFT_PORT);
        let (host, port) = if port == MINECRAFT_PORT
            && host.parse::<std::net::IpAddr>().is_err()
            && let Some(result) = self.srv_lookup(host).await
        {
            result
        } else {
            (host.to_string(), port)
        };

        let (response, stream) = tokio::time::timeout(TIMEOUT, async {
            let stream = TcpStream::connect((host.as_str(), port)).await?;
            stream.set_nodelay(true)?;
            let mut stream = BufReader::with_capacity(4096, stream);

            let handshake = ServerboundPacket::Handshake {
                pvn: protocol,
                host,
                port,
                intention: 1, // Status
            };
            let status_request = ServerboundPacket::StatusRequest;

            // Combine handshake + status request into a single TCP write syscall.
            let mut out = Cursor::new(Vec::with_capacity(64));
            handshake.write_framed(&mut out).await?;
            status_request.write_framed(&mut out).await?;
            stream.get_mut().write_all(&out.into_inner()).await?;
            stream.get_mut().flush().await?;

            let response = ClientboundPacket::read_from_stream(&mut stream).await?;
            std::io::Result::Ok((response, stream))
        }).await??;

        match response {
            ClientboundPacket::StatusResponse { response } => {
                let source = if capture_source {
                    stream.get_ref().local_addr().ok().map(|s| s.ip())
                } else {
                    None
                };
                let ping = tokio::time::timeout(TIMEOUT, self.request_ping(stream))
                    .await.ok().map(Result::ok).flatten();

                Ok(StatusReply {
                    status: serde_json::from_str(&response)?,
                    ping,
                    source,
                })
            },
            _ => Err(Error::new(
                ErrorKind::InvalidData,
                format!("Expected status response, got other packet"),
            ))
        }
    }

    async fn request_ping(&self, mut stream: BufReader<TcpStream>) -> std::io::Result<Duration> {
        let ping_start = Instant::now();
        let time = ping_start.checked_duration_since(self.start).map(|d| d.as_millis()).unwrap_or(0);
        let ping_request = ServerboundPacket::PingRequest {
            id: time as i64
        };

        let mut out = Cursor::new(Vec::with_capacity(16));
        ping_request.write_framed(&mut out).await?;
        stream.get_mut().write_all(&out.into_inner()).await?;
        stream.get_mut().flush().await?;

        let response = ClientboundPacket::read_from_stream(&mut stream).await?;

        match response {
            ClientboundPacket::PingResponse { id } if id == time as i64 => {
                Ok(Instant::now() - ping_start)
            },
            _ => Err(Error::new(
                ErrorKind::InvalidData,
                format!("Expected ping response, got other packet"),
            ))
        }
    }

    async fn srv_lookup(&self, host: &str) -> Option<(String, u16)> {
        let resolver = self.resolver.get_or_init(|| {
            Some(Box::new(hickory_resolver::Resolver::builder_tokio().ok()?.build()))
        }).as_ref()?;
        let query = &format!("_minecraft._tcp.{}", host);
        let lookup = tokio::time::timeout(TIMEOUT, resolver.srv_lookup(query))
            .await
            .ok()?
            .ok()?;

        let record = lookup.iter().next()?;
        let mut host = record.target().to_utf8();
        if host.ends_with('.') {
            host.pop();
        }

        Some((host, record.port()))
    }
}

/// Keep local addresses inside the check. The first and last readings bracket the
/// two one-second gaps, without adding any requests or timing the counter lookup as ping.
#[cfg(windows)]
fn ping_connection(
    routes: &[Option<(std::net::IpAddr, aurora::system_activity::ConnectionSample)>],
) -> Option<PingConnection> {
    use aurora::system_activity::Connection;
    use bridge::instance::{PingAdapter, PingTraffic};
    let (source, start) = routes.first()?.as_ref()?;
    for route in routes {
        let (ip, reading) = route.as_ref()?;
        if ip != source || !start.same_adapter(reading) {
            return None;
        }
    }
    let adapter = match start.connection() {
        Connection::Ethernet => PingAdapter::Ethernet,
        Connection::Wifi => PingAdapter::Wifi,
        _ => return None,
    };
    let traffic = match routes {
        [_, _, Some((_, end))] => end.traffic_since(start).map(|sample| PingTraffic {
            received_mbps: sample.received_mbps,
            sent_mbps: sample.sent_mbps,
        }),
        _ => None,
    };
    Some(PingConnection { adapter, traffic })
}

fn summarize(samples: &mut [Duration]) -> ConnectionCheck {
    if samples.is_empty() {
        return ConnectionCheck::Unavailable;
    }
    samples.sort_unstable();
    let replies = samples.len();
    let lower = samples[(replies - 1) / 2];
    let upper = samples[replies / 2];
    ConnectionCheck::Measured {
        median: lower + (upper - lower) / 2,
        fastest: samples[0],
        slowest: samples[replies - 1],
        replies,
        connection: None,
        previous: None,
    }
}

/// Keep an IPv6 literal intact. Only a bracketed IPv6 address can have a port suffix.
fn server_endpoint(server: &str) -> Option<(&str, Option<u16>)> {
    let server = server.trim();
    let (host, port) = if let Some(rest) = server.strip_prefix('[') {
        let (host, suffix) = rest.split_once(']')?;
        host.parse::<std::net::Ipv6Addr>().ok()?;
        (
            host,
            if suffix.is_empty() {
                None
            } else {
                Some(suffix.strip_prefix(':')?)
            },
        )
    } else if server.parse::<std::net::Ipv6Addr>().is_ok() {
        (server, None)
    } else if let Some((host, port)) = server.split_once(':') {
        (host, Some(port))
    } else {
        (server, None)
    };
    let port = port.map(str::parse::<u16>).transpose().ok()?;
    (!host.is_empty() && port != Some(0)).then_some((host, port))
}

#[cfg(test)]
mod tests {
    use super::{
        ConnectionCheck, Duration, InstanceID, PacketBufferExt, PingEntry, ServerListPinger, server_endpoint, summarize,
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn deferred_ping_reloads_each_interested_instance_without_caching_the_address() {
        let pinger = ServerListPinger::new();
        let key = ("localhost".into(), 774);
        let first = InstanceID {
            index: 1,
            generation: 0,
        };
        let second = InstanceID {
            index: 2,
            generation: 0,
        };
        let instances = [first, first, second].into_iter().collect();
        pinger.data.write().insert(key.clone(), PingEntry::Loading { instances });
        let waiting = pinger.finish_loading(&key, None);
        assert_eq!(waiting.len(), 2);
        assert!(waiting.contains(&first) && waiting.contains(&second));
        assert!(!pinger.data.read().contains_key(&key));

        pinger.data.write().insert(key.clone(), PingEntry::Failed);
        assert!(pinger.finish_loading(&key, None).is_empty());
        assert!(pinger.data.read().contains_key(&key));
    }

    #[test]
    fn comparison_requires_recent_complete_checks_for_the_same_address_and_protocol() {
        use super::{Instant, PingConnection, PreviousPing};
        use bridge::instance::{PingAdapter, PingTraffic};
        let pinger = ServerListPinger::new();
        let start = Instant::now();
        let check = |address: &str, protocol, seconds, millis, replies, route: Option<PingAdapter>| {
            let mut samples = vec![Duration::from_millis(millis); replies];
            let mut result = summarize(&mut samples);
            let ConnectionCheck::Measured { connection, .. } = &mut result else {
                unreachable!()
            };
            *connection = route.map(|adapter| PingConnection {
                adapter,
                traffic: Some(PingTraffic {
                    received_mbps: millis as f64,
                    sent_mbps: 0.25,
                }),
            });
            pinger.record_check(
                (address.into(), protocol),
                serde_json::from_str("{}").unwrap(),
                &mut result,
                start + Duration::from_secs(seconds),
            );
            let ConnectionCheck::Measured { previous, .. } = result else {
                unreachable!()
            };
            previous
        };
        assert!(check("localhost", 774, 0, 41, 3, Some(PingAdapter::Wifi)).is_none());
        assert!(check("localhost:25566", 774, 2, 70, 3, None).is_none());
        assert!(check("localhost", 773, 5, 80, 3, None).is_none());
        let previous = check("localhost", 774, 15, 21, 3, Some(PingAdapter::Ethernet));
        assert!(matches!(
            previous,
            Some(PreviousPing {
                median,
                connection: Some(PingConnection {
                    adapter: PingAdapter::Wifi,
                    traffic: Some(PingTraffic { received_mbps: 41.0, sent_mbps: 0.25 }),
                }),
                age,
            })
                if median == Duration::from_millis(41) && age == Duration::from_secs(15)
        ));
        assert!(check("localhost", 774, 20, 22, 2, None).is_none());
        assert!(check("localhost", 774, 30, 23, 3, None).is_none());
        assert!(check("localhost", 774, 631, 24, 3, None).is_none());
    }

    #[test]
    fn connection_results_count_only_valid_replies() {
        let ms = Duration::from_millis;
        assert!(matches!(summarize(&mut []), ConnectionCheck::Unavailable));
        let ConnectionCheck::Measured {
            median,
            fastest,
            slowest,
            replies,
            ..
        } = summarize(&mut [ms(150), ms(21), ms(25)])
        else {
            panic!("expected a measurement");
        };
        assert_eq!((median, fastest, slowest, replies), (ms(25), ms(21), ms(150), 3));
        assert!(matches!(
            summarize(&mut [ms(20), ms(40)]),
            ConnectionCheck::Measured { median, replies: 2, .. } if median == ms(30)
        ));
    }

    #[tokio::test]
    async fn starting_play_closes_pending_pings_without_recording_a_failure_or_partial_check() {
        for manual in [false, true] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let pinger = ServerListPinger::new();
            let gameplay = aurora::gameplay::Gameplay::default();
            let check = async {
                if manual {
                    let result = pinger.measure("127.0.0.1", Some(address.port()), 774, &gameplay).await;
                    assert!(matches!(result, (ConnectionCheck::Paused, None)));
                } else {
                    let result = gameplay.until_network_paused(pinger.automatic_ping(&address.to_string(), 774)).await;
                    assert!(result.is_none());
                    assert_eq!(pinger.ping_semaphore.available_permits(), 8);
                }
            };
            let server = async {
                if manual {
                    // One valid sample must not turn a paused series into a saved measurement.
                    let mut socket = accept_status_request(&listener).await;
                    socket.write_all(&[4, 0, 2, b'{', b'}']).await.unwrap();
                    let mut ping = [0; 10];
                    socket.read_exact(&mut ping).await.unwrap();
                    socket.write_all(&ping).await.unwrap();
                }
                let mut socket = accept_status_request(&listener).await;
                gameplay.set_limits(aurora::gameplay::Limits {
                    defer_network: true,
                    ..Default::default()
                });
                let closed = tokio::time::timeout(Duration::from_secs(1), socket.read(&mut [0])).await.unwrap();
                assert_eq!(closed.unwrap(), 0);
            };
            tokio::time::timeout(Duration::from_secs(4), async { tokio::join!(check, server) })
                .await
                .unwrap();
        }
    }

    async fn accept_status_request(listener: &tokio::net::TcpListener) -> tokio::net::TcpStream {
        let (mut socket, _) = listener.accept().await.unwrap();
        for _ in 0..2 {
            let length = socket.read_varint().await.unwrap();
            assert!((1..512).contains(&length));
            socket.read_exact(&mut vec![0; length as usize]).await.unwrap();
        }
        socket
    }

    #[tokio::test]
    async fn check_uses_three_status_pings_and_ignores_an_incorrect_echo() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let pinger = ServerListPinger::new();
        let gameplay = aurora::gameplay::Gameplay::default();
        gameplay.set_limits(aurora::gameplay::Limits {
            defer_network: true,
            ..Default::default()
        });
        assert!(matches!(
            pinger.measure("127.0.0.1", Some(port), 774, &gameplay).await,
            (ConnectionCheck::Paused, None)
        ));
        gameplay.set_limits(Default::default());

        let server = tokio::spawn(async move {
            for attempt in 0..3 {
                let mut socket = accept_status_request(&listener).await;
                socket.write_all(&[4, 0, 2, b'{', b'}']).await.unwrap();
                let mut ping = [0; 10];
                socket.read_exact(&mut ping).await.unwrap();
                assert_eq!(ping[..2], [9, 1]);
                if attempt == 1 {
                    ping[9] ^= 1;
                }
                socket.write_all(&ping).await.unwrap();
            }
        });
        let result = pinger.measure("127.0.0.1", Some(port), 774, &gameplay).await;
        assert!(matches!(
            result,
            (
                ConnectionCheck::Measured {
                    replies: 2,
                    connection: None,
                    ..
                },
                Some(_)
            )
        ));
        server.await.unwrap();
    }

    #[test]
    fn saved_server_addresses_preserve_ipv6_and_explicit_ports() {
        assert_eq!(server_endpoint("example.org"), Some(("example.org", None)));
        assert_eq!(server_endpoint("127.0.0.1:25566"), Some(("127.0.0.1", Some(25566))));
        assert_eq!(server_endpoint("2001:db8::1"), Some(("2001:db8::1", None)));
        assert_eq!(server_endpoint("[::1]:25567"), Some(("::1", Some(25567))));
        for invalid in ["", ":25565", "[::1", "[::1]extra", "host:0", "host:65536"] {
            assert_eq!(server_endpoint(invalid), None);
        }
    }
}

const VAR_INT_SECTION_BITS: u32 = 0x7F;
const VAR_INT_SECTION_CONTINUE_BIT: u32 = 0x80;

type VarInt = i32;

trait PacketBufferExt {
    async fn write_varint(&mut self, value: impl Into<VarInt>) -> std::io::Result<()>;
    async fn write_string(&mut self, value: impl Into<&str>, max_length: Option<usize>) -> std::io::Result<()>;

    async fn read_varint(&mut self) -> std::io::Result<VarInt>;
    async fn read_string(&mut self, max_length: Option<usize>) -> std::io::Result<String>;
}

impl <Buffer : AsyncReadExt + AsyncWriteExt + Unpin> PacketBufferExt for Buffer {
    async fn write_varint(&mut self, value: impl Into<VarInt>) -> std::io::Result<()> {
        let mut value = value.into() as u32;
        loop {
            if (value & !VAR_INT_SECTION_BITS) == 0 {
                self.write_u8(value as u8).await?;
                return Ok(());
            } else {
                self.write_u8(((value & VAR_INT_SECTION_BITS) | VAR_INT_SECTION_CONTINUE_BIT) as u8).await?;
                value >>= 7;
            }
        }
    }

    async fn write_string(&mut self, value: impl Into<&str>, max_length: Option<usize>) -> std::io::Result<()> {
        let bytes = value.into().as_bytes();
        let length = bytes.len();
        if let Some(max) = max_length && length > max {
            return Err(Error::new(
                ErrorKind::QuotaExceeded,
                format!("String length {} exceeds maximum of {}", length, max),
            ));
        }

        self.write_varint(length as i32).await?;
        self.write_all(bytes).await?;
        Ok(())
    }

    async fn read_varint(&mut self) -> std::io::Result<VarInt> {
        let mut value: i32 = 0;
        let mut position: u32 = 0;
        let mut byte: u8;

        loop {
            byte = self.read_u8().await?;
            value |= ((byte & VAR_INT_SECTION_BITS as u8) as i32) << position;

            if (byte & VAR_INT_SECTION_CONTINUE_BIT as u8) == 0 {
                return Ok(value);
            }

            position += 7;
            if position >= 32 {
                return Err(Error::new(ErrorKind::InvalidData, "VarInt is too big"));
            }
        }
    }

    async fn read_string(&mut self, max_length: Option<usize>) -> std::io::Result<String> {
        let length = self.read_varint().await? as usize;
        if let Some(max) = max_length && length > max {
            return Err(Error::new(
                ErrorKind::QuotaExceeded,
                format!("String length {} exceeds maximum of {}", length, max),
            ));
        }

        let mut buffer = vec![0; length];
        self.read_exact(&mut buffer).await?;
        match String::from_utf8(buffer) {
            Ok(s) => Ok(s),
            Err(_) => Err(Error::new(ErrorKind::InvalidData, "Invalid UTF-8 string")),
        }
    }
}

#[derive(Debug)]
enum ServerboundPacket {
    Handshake {
        pvn: i32,
        host: String,
        port: u16,
        intention: i32,
    },
    StatusRequest,
    PingRequest {
        id: i64,
    }
}

#[derive(Debug)]
enum ClientboundPacket {
    StatusResponse {
        response: String,
    },
    PingResponse {
        id: i64,
    }
}

impl ServerboundPacket {
    async fn write_framed(&self, out: &mut Cursor<Vec<u8>>) -> std::io::Result<()> {
        let inner = self.write_packet().await?;
        out.write_varint(inner.len() as i32).await?;
        out.write_all(&inner).await?;
        Ok(())
    }

    async fn write_packet(&self) -> std::io::Result<Vec<u8>> {
        let mut buffer = Cursor::new(Vec::new());

        match self {
            ServerboundPacket::Handshake { pvn: protocol_version, host: host_name, port, intention } => {
                buffer.write_varint(0x00).await?; // Packet ID for Handshake
                buffer.write_varint(*protocol_version).await?;
                buffer.write_string(host_name.as_str(), Some(255)).await?;
                buffer.write_u16(*port).await?;
                buffer.write_varint(*intention).await?;
            },
            ServerboundPacket::StatusRequest => {
                buffer.write_varint(0x00).await?; // Packet ID for Status Request
            },
            ServerboundPacket::PingRequest { id } => {
                buffer.write_varint(0x01).await?; // Packet ID for Ping Request
                buffer.write_i64(*id).await?;
            },
        }

        Ok(buffer.into_inner())
    }
}

impl ClientboundPacket {
    async fn read_from_stream<R: AsyncReadExt + AsyncWriteExt + Unpin>(stream: &mut R) -> std::io::Result<ClientboundPacket> {
        let length = stream.read_varint().await?;

        if length <= 0 {
            return Err(Error::new(ErrorKind::UnexpectedEof, "Packet length cannot be zero"));
        } else if length > 100000 {
            return Err(Error::new(ErrorKind::UnexpectedEof, "Packet length cannot be greater than 100kb"));
        }

        let mut buffer = vec![0; length as usize];
        stream.read_exact(&mut buffer).await?;

        Self::read_packet(buffer).await
    }

    async fn read_packet(buffer: Vec<u8>) -> std::io::Result<Self> {
        let mut buffer = Cursor::new(buffer);
        let packet_id = buffer.read_varint().await?;

        match packet_id {
            0x00 => { // Packet ID for Status Response
                let response = buffer.read_string(Some(32767)).await?;
                Ok(ClientboundPacket::StatusResponse { response })
            },
            0x01 => { // Packet ID for Ping Response
                let id = buffer.read_i64().await?;
                Ok(ClientboundPacket::PingResponse { id })
            },
            _ => Err(Error::new(
                ErrorKind::InvalidData,
                format!("Unexpected packet ID: {}", packet_id),
            )),
        }
    }
}
