// SPDX-License-Identifier: GPL-3.0-only
//! End-to-end test of the source pipeline against a local HTTP server: plugin
//! repository install, scraper download and run, addon streams, aggregation.

use crate::{addons, plugins, sources, store::Settings};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

const SCRAPER: &str = r#"
async function getStreams(tmdbId, mediaType, season, episode) {
    var r = await fetch(BASE + '/api/' + tmdbId);
    var j = await r.json();
    return [{
        name: 'LocalTest', title: 'Test ' + mediaType + ' ' + tmdbId + ' s' + season + 'e' + episode,
        url: j.url, quality: '1080p', size: '1 GB',
        headers: { Referer: 'https://example.test/' },
        subtitles: [{ url: 'http://x/sub.srt', language: 'sk' }]
    }];
}
module.exports = { getStreams };
"#;

fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let b = base.clone();
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let base = b.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(conn.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                }
                let body = match path.as_str() {
                    "/repo/manifest.json" => r#"{"name":"Local repo","version":"1","scrapers":[
                        {"id":"local","name":"Local scraper","filename":"local.js","supportedTypes":["movie","tv"],"enabled":true},
                        {"id":"mobile","name":"Mobile only","filename":"local.js","supportedPlatforms":["android"]}]}"#.to_string(),
                    "/repo/local.js" => format!("var BASE = '{base}';\n{SCRAPER}"),
                    "/api/603" => r#"{"url":"https://cdn.example.test/movie.m3u8"}"#.to_string(),
                    "/addon/manifest.json" => r#"{"id":"test.addon","name":"Test addon","resources":["stream"],"types":["movie","series"],"idPrefixes":["tt"],"catalogs":[]}"#.to_string(),
                    "/addon/stream/movie/tt0133093.json" => r#"{"streams":[
                        {"name":"TA\n4K","description":"Matrix 2160p\nHDR","url":"https://cdn.example.test/a.mkv",
                         "behaviorHints":{"proxyHeaders":{"request":{"User-Agent":"UA-X"}}}},
                        {"name":"Torrent","infoHash":"abc"}]}"#.to_string(),
                    _ => String::new(),
                };
                let status = if body.is_empty() { "404 Not Found" } else { "200 OK" };
                let mut conn = conn;
                let _ = write!(conn, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            });
        }
    });
    base
}

#[test]
fn repo_addon_and_aggregation() {
    let dir = std::env::temp_dir().join(format!("acinema-test-{}", std::process::id()));
    // SAFETY: only this test touches APPDATA, before any thread reads it.
    unsafe { std::env::set_var("APPDATA", &dir) };
    let base = serve();

    let repo = plugins::fetch_repo(&format!("{base}/repo"), None).unwrap();
    assert_eq!(repo.name, "Local repo");
    assert_eq!(repo.scrapers.len(), 1, "android-only scraper must be filtered out");
    assert!(repo.scrapers[0].supports("series"));

    let addon = addons::install(&format!("{base}/addon/manifest.json")).unwrap();
    assert!(addon.supports("stream", "movie", "tt0133093"));
    assert!(!addon.supports("meta", "movie", "tt0133093"));

    let settings = Settings { addons: vec![addon], plugin_repos: vec![repo], ..Default::default() };
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    let (total, note) = sources::search(
        &settings,
        sources::Target {
            kind: "movie".into(),
            video_id: "tt0133093".into(),
            tmdb_id: Some("603".into()),
            season: None,
            episode: None,
        },
        Arc::new(AtomicBool::new(false)),
        move |ev| tx.lock().unwrap().send(ev).unwrap(),
    );
    assert_eq!((total, note), (2, None));
    let mut streams = vec![];
    let mut unsupported = 0;
    for _ in 0..total {
        match rx.recv_timeout(Duration::from_secs(20)).unwrap() {
            sources::Event::Found { streams: s, unsupported: u } => {
                streams.extend(s);
                unsupported += u;
            }
            sources::Event::Failed { source, error } => panic!("{source}: {error}"),
        }
    }
    streams.sort_by(|a, b| a.source.cmp(&b.source));
    for s in &streams {
        println!("{s:?}");
    }
    assert_eq!(unsupported, 1);
    assert_eq!(streams.len(), 2);
    let plugin = streams.iter().find(|s| s.source == "Local scraper").unwrap();
    assert_eq!(plugin.url, "https://cdn.example.test/movie.m3u8");
    assert_eq!(plugin.title, "1080p");
    assert!(plugin.detail.contains("Test movie 603"));
    assert_eq!(plugin.headers, vec![("Referer".to_string(), "https://example.test/".to_string())]);
    assert_eq!(plugin.subtitles, vec![("http://x/sub.srt".to_string(), "sk".to_string())]);
    let addon_stream = streams.iter().find(|s| s.source == "Test addon").unwrap();
    assert_eq!(addon_stream.title, "TA · 4K");
    assert_eq!(addon_stream.detail, "Matrix 2160p\nHDR");
    assert_eq!(addon_stream.headers, vec![("User-Agent".to_string(), "UA-X".to_string())]);
    let _ = std::fs::remove_dir_all(dir);
}
