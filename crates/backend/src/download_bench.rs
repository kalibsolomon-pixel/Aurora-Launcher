use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use bridge::modal_action::ModalAction;
use schema::{backend_config::ProxyConfig, version::GameLibraryArtifact};
use sha1::{Digest, Sha1};
use sha2::Sha256;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};

use crate::{HttpClientProvider, HttpProfile, launch::do_libraries_load};

/// Async HTTP/1.1 keep-alive test server supporting `Range: bytes=start-end` (`206 Partial Content`),
/// configurable per-request RTT latency, and optional per-connection bandwidth pacing (bytes/sec).
async fn spawn_http_server(
    routes: Arc<HashMap<String, Arc<Vec<u8>>>>,
    rtt: Duration,
    per_conn_bps: Option<usize>,
) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let _ = stream.set_nodelay(true);
            let routes = routes.clone();
            tokio::spawn(async move {
                serve_connection(stream, routes, rtt, per_conn_bps).await;
            });
        }
    });
    addr
}

async fn serve_connection(
    stream: TcpStream,
    routes: Arc<HashMap<String, Arc<Vec<u8>>>>,
    rtt: Duration,
    per_conn_bps: Option<usize>,
) {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();

    loop {
        line.clear();
        let Ok(n) = reader.read_line(&mut line).await else {
            break;
        };
        if n == 0 {
            break;
        }
        let mut parts = line.split_whitespace();
        let method = parts.next().unwrap_or("").to_owned();
        let path = parts.next().unwrap_or("").to_owned();

        let mut range_header: Option<String> = None;
        let mut close_conn = false;
        loop {
            line.clear();
            let Ok(hn) = reader.read_line(&mut line).await else {
                return;
            };
            if hn <= 2 {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                let key = k.trim();
                let val = v.trim();
                if key.eq_ignore_ascii_case("range") {
                    range_header = Some(val.to_owned());
                } else if key.eq_ignore_ascii_case("connection") && val.eq_ignore_ascii_case("close") {
                    close_conn = true;
                }
            }
        }

        if !rtt.is_zero() {
            tokio::time::sleep(rtt).await;
        }

        let Some(body) = routes.get(&path) else {
            let head = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n";
            if write_half.write_all(head.as_bytes()).await.is_err() {
                break;
            }
            continue;
        };

        let total = body.len();
        let (status, slice, content_range) = if let Some(ref rh) = range_header
            && let Some(spec) = rh.strip_prefix("bytes=")
            && let Some((s, e)) = spec.split_once('-')
            && let Ok(start) = s.parse::<usize>()
        {
            let end = if e.is_empty() {
                total.saturating_sub(1)
            } else {
                e.parse::<usize>().unwrap_or(total.saturating_sub(1)).min(total.saturating_sub(1))
            };
            if start <= end && start < total {
                ("206 Partial Content", &body[start..=end], Some(format!("bytes {start}-{end}/{total}")))
            } else {
                ("416 Range Not Satisfiable", &body[0..0], None)
            }
        } else {
            ("200 OK", &body[..], None)
        };

        let mut head = format!(
            "HTTP/1.1 {status}\r\nAccept-Ranges: bytes\r\nETag: \"bench-etag\"\r\nContent-Length: {}\r\n",
            slice.len()
        );
        if let Some(cr) = content_range {
            head.push_str(&format!("Content-Range: {cr}\r\n"));
        }
        head.push_str(if close_conn {
            "Connection: close\r\n\r\n"
        } else {
            "Connection: keep-alive\r\n\r\n"
        });

        if write_half.write_all(head.as_bytes()).await.is_err() {
            break;
        }

        if method != "HEAD" && !slice.is_empty() {
            if let Some(bps) = per_conn_bps {
                let chunk_sz = 64 * 1024usize;
                let started = Instant::now();
                let mut sent = 0usize;
                for chunk in slice.chunks(chunk_sz) {
                    if write_half.write_all(chunk).await.is_err() {
                        return;
                    }
                    sent += chunk.len();
                    let target = Duration::from_secs_f64(sent as f64 / bps as f64);
                    let elapsed = started.elapsed();
                    if target > elapsed {
                        tokio::time::sleep(target - elapsed).await;
                    }
                }
            } else if write_half.write_all(slice).await.is_err() {
                break;
            }
        }

        if close_conn {
            break;
        }
    }
}

#[test]
#[ignore]
fn bench_download_suite() {
    // Match production Tokio runtime config from crates/pandora_launcher/src/main.rs
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(24)
        .thread_keep_alive(Duration::from_secs(3))
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        let http = HttpClientProvider::create("AuroraBench/1.0", &ProxyConfig::default(), None);
        let gameplay = Arc::new(aurora::gameplay::Gameplay::default());

        // ------------------------------------------------------------------
        // 1. Check actual HTTP/2 SETTINGS_INITIAL_WINDOW_SIZE on Redirecting
        // ------------------------------------------------------------------
        {
            use tokio::io::AsyncReadExt;
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let h2_client = HttpProfile::Redirecting
                .configure_http2(reqwest::Client::builder().no_proxy().http2_prior_knowledge())
                .build()
                .unwrap();
            let req = h2_client.get(format!("http://{addr}/probe")).send();
            let probe = async {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut preface = [0u8; 24];
                sock.read_exact(&mut preface).await.unwrap();
                let mut header = [0u8; 9];
                sock.read_exact(&mut header).await.unwrap();
                let len = u32::from_be_bytes([0, header[0], header[1], header[2]]);
                let mut stream_win = 65_535u32;
                let mut max_frame = 16_384u32;
                for _ in 0..(len / 6) {
                    let id = sock.read_u16().await.unwrap();
                    let val = sock.read_u32().await.unwrap();
                    if id == 4 {
                        stream_win = val;
                    } else if id == 5 {
                        max_frame = val;
                    }
                }
                (stream_win, max_frame)
            };
            let (stream_win, max_frame) = tokio::select! {
                v = probe => v,
                _ = req => (0, 0),
            };
            println!(
                "BENCH http2_settings: initial_stream_window={stream_win} bytes, max_frame_size={max_frame} bytes"
            );
        }

        // ------------------------------------------------------------------
        // 2. Bulk 240 files x 32 KiB (7.5 MiB) @ 20ms RTT via do_libraries_load
        // ------------------------------------------------------------------
        {
            let count = 240usize;
            let size = 32 * 1024usize;
            let mut routes = HashMap::with_capacity(count);
            let mut artifacts = Vec::with_capacity(count);
            let mut base_payload = vec![0xABu8; size];
            let addr_placeholder = String::new();
            let _ = addr_placeholder;
            let mut specs = Vec::with_capacity(count);
            for i in 0..count {
                base_payload[0..4].copy_from_slice(&(i as u32).to_le_bytes());
                let sha1_hex = hex::encode(Sha1::digest(&base_payload));
                let route = format!("/lib/{i:04}.jar");
                routes.insert(route.clone(), Arc::new(base_payload.clone()));
                specs.push((i, route, sha1_hex));
            }
            let addr = spawn_http_server(Arc::new(routes), Duration::from_millis(20), None).await;
            for (i, route, sha1_hex) in specs {
                artifacts.push(GameLibraryArtifact {
                    path: format!("bench/pkg/lib-{i:04}.jar").into(),
                    sha1: Some(sha1_hex.into()),
                    size: Some(size as u32),
                    url: format!("http://{addr}{route}").into(),
                });
            }
            let dir = std::env::temp_dir().join(format!("aurora-dl-bench-bulk-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            let tracker = ModalAction::default().push_tracker("Bulk".into());
            let t0 = Instant::now();
            do_libraries_load(&http, &gameplay, &artifacts, dir.clone().into(), &tracker)
                .await
                .unwrap();
            let dt = t0.elapsed();
            let mib = (count * size) as f64 / (1024.0 * 1024.0);
            println!(
                "BENCH bulk_240x32KiB_20ms_rtt: elapsed={:.1}ms throughput={:.2} MiB/s",
                dt.as_secs_f64() * 1000.0,
                mib / dt.as_secs_f64()
            );
            let _ = std::fs::remove_dir_all(&dir);
        }

        // ------------------------------------------------------------------
        // 3. Large single file 24 MiB @ 35ms RTT, 6 MiB/s per-connection cap
        //    (tests both launch do_libraries_load AND aurora::download::JarCache)
        // ------------------------------------------------------------------
        {
            let size = 24 * 1024 * 1024usize;
            let mut data = vec![0u8; size];
            for (i, chunk) in data.chunks_mut(4).enumerate() {
                chunk.copy_from_slice(&(i as u32).wrapping_mul(2654435761).to_le_bytes());
            }
            let sha1_hex = hex::encode(Sha1::digest(&data));
            let sha256: [u8; 32] = Sha256::digest(&data).into();
            let mut routes = HashMap::new();
            routes.insert("/client.jar".to_owned(), Arc::new(data));
            let addr = spawn_http_server(
                Arc::new(routes),
                Duration::from_millis(35),
                Some(6 * 1024 * 1024),
            )
            .await;

            // 3a. Launch do_libraries_load (client.jar)
            let dir = std::env::temp_dir().join(format!("aurora-dl-bench-large-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            let artifacts = [GameLibraryArtifact {
                path: "net/minecraft/1.21.4/client.jar".into(),
                sha1: Some(sha1_hex.into()),
                size: Some(size as u32),
                url: format!("http://{addr}/client.jar").into(),
            }];
            let tracker = ModalAction::default().push_tracker("Large".into());
            let t0 = Instant::now();
            do_libraries_load(&http, &gameplay, &artifacts, dir.clone().into(), &tracker)
                .await
                .unwrap();
            let dt = t0.elapsed();
            println!(
                "BENCH large_24MiB_launch_6MiBs_per_conn: elapsed={:.1}ms throughput={:.2} MiB/s",
                dt.as_secs_f64() * 1000.0,
                24.0 / dt.as_secs_f64()
            );
            let _ = std::fs::remove_dir_all(&dir);

            // 3b. Aurora JarCache::acquire (Aurora Client JAR)
            let jdir = std::env::temp_dir().join(format!("aurora-dl-bench-jar-{}", uuid::Uuid::new_v4()));
            let cache = aurora::download::JarCache::new(jdir.join("aurora").join("jars"))
                .with_gameplay(gameplay.clone());
            let asset = aurora::github::ReleaseAsset {
                file_name: "aurora-client.jar".into(),
                minecraft: Some("1.21.4".into()),
                url: format!("http://{addr}/client.jar"),
                sha256,
                size: size as u64,
            };
            let t1 = Instant::now();
            let jar = cache.acquire(&http, &asset).await.unwrap();
            let dt_jar = t1.elapsed();
            assert_eq!(jar.size, size as u64);
            println!(
                "BENCH large_24MiB_jarcache_6MiBs_per_conn: elapsed={:.1}ms throughput={:.2} MiB/s",
                dt_jar.as_secs_f64() * 1000.0,
                24.0 / dt_jar.as_secs_f64()
            );
            drop(jar);
            let _ = std::fs::remove_dir_all(&jdir);
        }

        // ------------------------------------------------------------------
        // 4. Java Runtime LZMA decompress + SHA-1 + write (8 MiB raw, ~5 MiB compressed)
        // ------------------------------------------------------------------
        {
            use std::io::{Read, Write};
            let raw_size = 8 * 1024 * 1024usize;
            let mut raw = vec![0u8; raw_size];
            // Semi-compressible mixed stream (~50% ratio, similar to JRE lib/modules bytecode)
            let mut state = 0x1234_5678_9ABC_DEF0u64;
            for (i, chunk) in raw.chunks_mut(16).enumerate() {
                if i % 3 == 0 {
                    chunk.fill(((i / 3) & 0xFF) as u8);
                } else {
                    state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    chunk[0..8].copy_from_slice(&state.to_le_bytes());
                    state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    chunk[8..16].copy_from_slice(&state.to_le_bytes());
                }
            }
            let expected_hash: [u8; 20] = Sha1::digest(&raw).into();
            let mut compressed = Vec::new();
            {
                let mut enc = lzma_rust2::LzmaWriter::new_use_header(
                    &mut compressed,
                    &lzma_rust2::LzmaOptions::with_preset(3),
                    Some(raw_size as u64),
                )
                .unwrap();
                enc.write_all(&raw).unwrap();
                enc.finish().unwrap();
            }
            let dir = std::env::temp_dir().join(format!("aurora-dl-bench-lzma-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            let out_path = dir.join("modules");

            let t0 = Instant::now();
            let mut reader = lzma_rust2::LzmaReader::new_mem_limit(std::io::Cursor::new(&compressed), u32::MAX, None).unwrap();
            let file = std::fs::File::create(&out_path).unwrap();
            let mut writer = std::io::BufWriter::with_capacity(256 * 1024, file);
            let mut hasher = Sha1::new();
            let mut buf = vec![0u8; 128 * 1024];
            let mut written = 0usize;
            loop {
                let n = reader.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                written += n;
                hasher.update(&buf[..n]);
                writer.write_all(&buf[..n]).unwrap();
            }
            writer.flush().unwrap();
            assert_eq!(written, raw_size);
            assert_eq!(*hasher.finalize(), expected_hash);
            let dt = t0.elapsed();
            println!(
                "BENCH lzma_8MiB_decompress_hash_write (lzma-rust2 streaming): compressed={} KiB elapsed={:.1}ms throughput={:.2} MiB/s",
                compressed.len() / 1024,
                dt.as_secs_f64() * 1000.0,
                8.0 / dt.as_secs_f64()
            );
            let _ = std::fs::remove_dir_all(&dir);
        }
    });
}
