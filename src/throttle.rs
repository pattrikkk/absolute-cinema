// SPDX-License-Identifier: GPL-3.0-only
//! Download speed limit. mpv (ffmpeg) has no rate limit of its own, so the
//! player's HTTP goes through this small local proxy: plain HTTP requests are
//! forwarded, HTTPS goes through a CONNECT tunnel (still encrypted end to
//! end). What comes back to the player is paced by one shared token bucket.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Bytes per second; 0 = no limit.
static RATE: AtomicU64 = AtomicU64::new(0);
static BUCKET: Mutex<Option<(f64, Instant)>> = Mutex::new(None);
static PORT: OnceLock<Option<u16>> = OnceLock::new();

/// The proxy's address for mpv's `http-proxy`, starting it on first use.
pub fn proxy_url() -> Option<String> {
    PORT.get_or_init(start).map(|p| format!("http://127.0.0.1:{p}"))
}

pub fn current_rate() -> u64 {
    RATE.load(Ordering::Relaxed)
}

pub fn set_rate(bytes_per_sec: u64) {
    RATE.store(bytes_per_sec, Ordering::Relaxed);
}

/// The cache size and speed limit from the settings, for the player.
pub fn apply_settings() {
    let (limit, kbps, cache) = {
        let s = crate::store::get();
        (s.download_limit, s.download_kbps, if s.cache_mb == 0 { 160 } else { s.cache_mb })
    };
    set_rate(if limit == 2 { kbps * 1000 / 8 } else { 0 });
    if let Some(p) = crate::ready_player() {
        p.set_property("demuxer-max-bytes", &format!("{cache}MiB"));
        p.set_property("demuxer-max-back-bytes", &format!("{}MiB", (cache / 4).max(10)));
    }
}

/// The `http-proxy` value for the next file: through the pacing proxy
/// while a limit is on.
pub fn proxy_for_playback() -> String {
    if crate::store::get().download_limit == 0 {
        return String::new();
    }
    proxy_url().unwrap_or_default()
}

/// "Save bandwidth": full speed until a minute is buffered, then a bit
/// faster than the video plays (1.5× its bitrate, at least 2 Mbit/s).
pub fn on_buffer(ahead_secs: f64) {
    if crate::store::get().download_limit != 1 {
        return;
    }
    let bitrate = crate::ready_player()
        .map(|p| {
            let n = |k: &str| p.get(k).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
            n("video-bitrate") + n("audio-bitrate")
        })
        .unwrap_or(0.0);
    if ahead_secs < 45.0 || bitrate <= 0.0 {
        set_rate(0);
    } else if ahead_secs > 60.0 {
        set_rate(((bitrate * 1.5 / 8.0) as u64).max(250_000));
    }
}

fn start() -> Option<u16> {
    let listener = TcpListener::bind("127.0.0.1:0").ok()?;
    let port = listener.local_addr().ok()?.port();
    std::thread::spawn(move || {
        for client in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let _ = serve(client);
            });
        }
    });
    Some(port)
}

/// Waits until `n` bytes may pass. The bucket may go into debt and the
/// wait pays it back: Windows sleeps in ~15 ms steps, so waiting for every
/// 16 kB chunk on its own would cap the speed far below the limit.
fn take(n: usize) {
    let rate = RATE.load(Ordering::Relaxed) as f64;
    if rate <= 0.0 {
        return;
    }
    let wait = {
        let mut b = BUCKET.lock().unwrap();
        let now = Instant::now();
        let (tokens, last) = b.get_or_insert((rate / 4.0, now));
        // Refilled by the real time passed; at most a quarter second of burst.
        *tokens = (*tokens + now.duration_since(*last).as_secs_f64() * rate).min(rate / 4.0);
        *last = now;
        *tokens -= n as f64;
        if *tokens < 0.0 { -*tokens / rate } else { 0.0 }
    };
    if wait > 0.0 {
        std::thread::sleep(Duration::from_secs_f64(wait.min(1.0)));
    }
}

fn serve(mut client: TcpStream) -> std::io::Result<()> {
    client.set_nodelay(true)?;
    // The request head (up to the blank line).
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if client.read(&mut byte)? == 0 || head.len() > 64 * 1024 {
            return Ok(());
        }
        head.push(byte[0]);
    }
    let text = String::from_utf8_lossy(&head).to_string();
    let first = text.lines().next().unwrap_or("").to_string();
    let mut parts = first.split_whitespace();
    let (method, target, version) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next().unwrap_or("HTTP/1.1"));

    if std::env::var_os("ACINEMA_NET_LOG").is_some() {
        eprintln!("[net] {method} {target} (limit {} kB/s)", RATE.load(Ordering::Relaxed) / 1000);
    }
    let mut server;
    if method.eq_ignore_ascii_case("CONNECT") {
        server = TcpStream::connect(target)?;
        client.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")?;
    } else {
        // "GET http://host[:port]/path HTTP/1.1" → origin form to that host.
        let Some(rest) = target.strip_prefix("http://") else {
            client.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n")?;
            return Ok(());
        };
        let (host, path) = rest.split_once('/').map(|(h, p)| (h, format!("/{p}"))).unwrap_or((rest, "/".into()));
        let addr = if host.contains(':') { host.to_string() } else { format!("{host}:80") };
        server = TcpStream::connect(addr)?;
        let mut out = format!("{method} {path} {version}\r\n").into_bytes();
        out.extend_from_slice(&head[first.len() + 2..]);
        server.write_all(&out)?;
    }
    server.set_nodelay(true)?;

    // Player → server as is; server → player paced.
    let mut up_from = client.try_clone()?;
    let mut up_to = server.try_clone()?;
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut up_from, &mut up_to);
        let _ = up_to.shutdown(Shutdown::Write);
    });
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        let n = server.read(&mut buf)?;
        if n == 0 {
            break;
        }
        take(n);
        client.write_all(&buf[..n])?;
    }
    let _ = client.shutdown(Shutdown::Both);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paces_a_download_through_the_proxy() {
        // A tiny origin server sending 400 kB.
        let origin = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = origin.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut s, _) = origin.accept().unwrap();
            let mut head = Vec::new();
            let mut b = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                s.read_exact(&mut b).unwrap();
                head.push(b[0]);
            }
            assert!(String::from_utf8_lossy(&head).starts_with("GET /file HTTP/1.1"));
            let body = vec![7u8; 4_000_000];
            s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len()).as_bytes()).unwrap();
            s.write_all(&body).unwrap();
        });
        let proxy = proxy_url().unwrap().trim_start_matches("http://").to_string();
        set_rate(4_000_000);
        let started = Instant::now();
        let mut c = TcpStream::connect(proxy).unwrap();
        c.write_all(format!("GET http://127.0.0.1:{port}/file HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").as_bytes()).unwrap();
        let mut got = Vec::new();
        c.read_to_end(&mut got).unwrap();
        set_rate(0);
        assert!(got.len() > 4_000_000);
        // 4 MB at 4 MB/s with a 1 MB burst: about 0.75 s. It must reach the
        // limit (not crawl in sleep steps) and not exceed it.
        let t = started.elapsed();
        assert!(t >= Duration::from_millis(600) && t <= Duration::from_millis(1500), "{t:?}");
    }
}
