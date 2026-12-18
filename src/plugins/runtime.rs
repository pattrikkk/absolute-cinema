// SPDX-License-Identifier: GPL-3.0-only
//! QuickJS host for scraper plugins.
//!
//! Plugins are written for Nuvio's runtime: a CommonJS module exporting
//! `getStreams(tmdbId, mediaType, season, episode)`, with `fetch`, `URL`,
//! `CryptoJS`, `cheerio`, timers and settings provided by the host. The JS
//! side of that contract (polyfill.js, call.js) is Nuvio's code; the native
//! functions it calls are implemented here.
//!
//! Each run gets a fresh runtime on the calling thread. Network requests and
//! timers complete on other threads and resume the JS through a channel, so
//! a slow site never blocks other plugins.

use super::{crypto, dom::Dom};
use rquickjs::function::Rest;
use rquickjs::{Context, Ctx, Function, Object, Persistent, Promise, Runtime, Value};
use serde_json::{Map, Value as Json, json};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::OnceLock;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

const POLYFILL: &str = include_str!("polyfill.js");
const CALL: &str = include_str!("call.js");
const MAX_TIMER_MS: u64 = 60_000;
const MAX_HEADER_CHARS: usize = 8 * 1024;
const USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 AbsoluteCinema/0.1";

pub struct Job<'a> {
    pub scraper_id: &'a str,
    pub code: &'a str,
    pub settings_json: &'a str,
    pub tmdb_api_key: &'a str,
    pub tmdb_id: &'a str,
    pub media_type: &'a str,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    /// Set from another thread to abort the run (user left the page).
    pub cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

/// A fetch finished on a worker thread: (promise id, JSON response for the polyfill).
type Done = (u64, String);

struct Host {
    scraper_id: String,
    settings_json: String,
    tmdb_api_key: String,
    call_args: String,
    result: Option<String>,
    next_id: u64,
    pending: HashMap<u64, Persistent<Function<'static>>>,
    timers: Vec<(Instant, u64)>,
    done_tx: Sender<Done>,
    dom: Dom,
    log: bool,
}

/// Runs one scraper and returns the raw JSON array it produced.
pub fn run(job: &Job, timeout: Duration) -> Result<String, String> {
    let deadline = Instant::now() + timeout;
    let rt = Runtime::new().map_err(|e| e.to_string())?;
    rt.set_memory_limit(256 * 1024 * 1024);
    rt.set_max_stack_size(1024 * 1024);
    let cancel = job.cancel.clone();
    let cancelled = move || cancel.as_ref().is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed));
    let check = cancelled.clone();
    rt.set_interrupt_handler(Some(Box::new(move || Instant::now() > deadline || check())));
    let ctx = Context::full(&rt).map_err(|e| e.to_string())?;

    let (done_tx, done_rx) = channel::<Done>();
    let host = Rc::new(RefCell::new(Host {
        scraper_id: job.scraper_id.to_string(),
        settings_json: job.settings_json.to_string(),
        tmdb_api_key: job.tmdb_api_key.to_string(),
        call_args: json!({
            "tmdbId": job.tmdb_id,
            "mediaType": job.media_type,
            "season": job.season,
            "episode": job.episode,
        })
        .to_string(),
        result: None,
        next_id: 1,
        pending: HashMap::new(),
        timers: Vec::new(),
        done_tx,
        dom: Dom::default(),
        log: std::env::var_os("ACINEMA_PLUGIN_LOG").is_some(),
    }));

    let outcome = ctx.with(|ctx| -> Result<(), String> {
        register(&ctx, &host).map_err(|e| describe(&ctx, e))?;
        let module = format!(
            "var module = {{ exports: {{}} }};\nvar exports = module.exports;\n(function() {{\n{}\n}})();",
            job.code
        );
        for (name, src) in [("polyfill", POLYFILL), ("plugin", module.as_str()), ("call", CALL)] {
            ctx.eval::<(), _>(src).map_err(|e| format!("{name}: {}", describe(&ctx, e)))?;
        }
        Ok(())
    });
    let result = outcome.and_then(|_| event_loop(&rt, &ctx, &host, &done_rx, deadline, &cancelled));

    // Persistent handles must die before the runtime does.
    {
        let mut h = host.borrow_mut();
        h.pending.clear();
        h.timers.clear();
    }
    drop(ctx);
    drop(rt);
    result
}

fn event_loop(
    rt: &Runtime,
    ctx: &Context,
    host: &Rc<RefCell<Host>>,
    done_rx: &Receiver<Done>,
    deadline: Instant,
    cancelled: &dyn Fn() -> bool,
) -> Result<String, String> {
    loop {
        if cancelled() {
            return Err("zrušené".into());
        }
        ctx.with(|ctx| {
            while let Err(e) = ctx.drain_jobs() {
                if host.borrow().log {
                    eprintln!("[plugin] job error: {e:?}");
                }
            }
        });
        if let Some(r) = host.borrow_mut().result.take() {
            return Ok(r);
        }
        let now = Instant::now();
        if now > deadline {
            return Err("časový limit pluginu vypršal".into());
        }
        let (idle, next_timer) = {
            let h = host.borrow();
            (h.pending.is_empty() && h.timers.is_empty() && !rt.is_job_pending(), h.timers.iter().map(|t| t.0).min())
        };
        if idle {
            return Err("plugin skončil bez výsledku".into());
        }
        let wait_until = next_timer.map_or(deadline, |t| t.min(deadline));
        // Wake up regularly so a cancelled run stops promptly.
        let wait = wait_until.saturating_duration_since(now).min(Duration::from_millis(250));
        match done_rx.recv_timeout(wait) {
            Ok((id, payload)) => ctx.with(|ctx| resolve(&ctx, host, id, Some(payload))),
            Err(RecvTimeoutError::Timeout) => {
                let due: Vec<u64> = {
                    let mut h = host.borrow_mut();
                    let now = Instant::now();
                    let (due, rest): (Vec<_>, Vec<_>) = h.timers.drain(..).partition(|t| t.0 <= now);
                    h.timers = rest;
                    due.into_iter().map(|t| t.1).collect()
                };
                ctx.with(|ctx| {
                    for id in due {
                        resolve(&ctx, host, id, None);
                    }
                });
            }
            Err(RecvTimeoutError::Disconnected) => return Err("plugin runtime disconnected".into()),
        }
    }
}

fn resolve(ctx: &Ctx, host: &Rc<RefCell<Host>>, id: u64, payload: Option<String>) {
    let Some(p) = host.borrow_mut().pending.remove(&id) else { return };
    if let Ok(f) = p.restore(ctx) {
        let _ = match payload {
            Some(s) => f.call::<_, ()>((s,)),
            None => f.call::<_, ()>(()),
        };
    }
}

fn describe(ctx: &Ctx, e: rquickjs::Error) -> String {
    if e.is_exception() {
        let ex = ctx.catch();
        if let Some(obj) = ex.as_object() {
            let msg: String = obj.get("message").unwrap_or_default();
            return msg;
        }
        return format!("{ex:?}");
    }
    e.to_string()
}

fn s(args: &Rest<Value>, i: usize) -> String {
    match args.0.get(i) {
        Some(v) if v.is_string() => v.as_string().and_then(|s| s.to_string().ok()).unwrap_or_default(),
        Some(v) if v.is_number() => {
            let n = v.as_number().unwrap_or(0.0);
            if n.fract() == 0.0 { format!("{}", n as i64) } else { n.to_string() }
        }
        Some(v) if v.is_bool() => v.as_bool().unwrap_or(false).to_string(),
        _ => String::new(),
    }
}

fn n(args: &Rest<Value>, i: usize, default: f64) -> f64 {
    args.0.get(i).and_then(|v| v.as_number()).unwrap_or(default)
}

fn register<'js>(ctx: &Ctx<'js>, host: &Rc<RefCell<Host>>) -> rquickjs::Result<()> {
    let g = ctx.globals();

    macro_rules! func {
        ($name:literal, |$args:ident, $h:ident| $body:expr) => {{
            let host = host.clone();
            g.set(
                $name,
                Function::new(ctx.clone(), move |$args: Rest<Value<'js>>| {
                    #[allow(unused_mut, unused_variables)]
                    let mut $h = host.borrow_mut();
                    #[allow(unused_variables)]
                    let $args = $args;
                    $body
                })?,
            )?;
        }};
    }

    // --- host / settings
    func!("__get_scraper_id", |a, h| h.scraper_id.clone());
    func!("__get_scraper_settings", |a, h| h.settings_json.clone());
    func!("__get_tmdb_api_key", |a, h| h.tmdb_api_key.clone());
    func!("__get_call_args", |a, h| h.call_args.clone());
    func!("__capture_result", |a, h| {
        h.result = Some(match s(&a, 0) {
            r if r.is_empty() => "[]".into(),
            r => r,
        });
    });

    // --- console
    let console = Object::new(ctx.clone())?;
    for level in ["log", "error", "warn", "info", "debug"] {
        let host = host.clone();
        console.set(
            level,
            Function::new(ctx.clone(), move |args: Rest<Value<'js>>| {
                let h = host.borrow();
                if h.log {
                    let parts: Vec<String> = (0..args.0.len()).map(|i| s(&args, i)).collect();
                    eprintln!("[plugin {}] {level}: {}", h.scraper_id, parts.join(" "));
                }
            })?,
        )?;
    }
    g.set("console", console)?;

    // --- async: fetch and timers
    {
        let host = host.clone();
        g.set(
            "__native_fetch",
            Function::new(ctx.clone(), move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> rquickjs::Result<Promise<'js>> {
                let (promise, resolve, _reject) = ctx.promise()?;
                let mut h = host.borrow_mut();
                let id = h.next_id;
                h.next_id += 1;
                h.pending.insert(id, Persistent::save(&ctx, resolve));
                let tx = h.done_tx.clone();
                let request = FetchRequest {
                    url: s(&args, 0),
                    method: Some(s(&args, 1)).filter(|m| !m.is_empty()).unwrap_or_else(|| "GET".into()),
                    headers_json: s(&args, 2),
                    body_kind: s(&args, 3),
                    body: s(&args, 4),
                    follow_redirects: args.0.get(5).and_then(|v| v.as_bool()).unwrap_or(true),
                };
                std::thread::spawn(move || {
                    let _ = tx.send((id, native_fetch(request)));
                });
                Ok(promise)
            })?,
        )?;
    }
    {
        let host = host.clone();
        g.set(
            "__plugin_sleep",
            Function::new(ctx.clone(), move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> rquickjs::Result<Promise<'js>> {
                let (promise, resolve, _reject) = ctx.promise()?;
                let ms = (n(&args, 0, 0.0).max(0.0) as u64).min(MAX_TIMER_MS);
                let mut h = host.borrow_mut();
                let id = h.next_id;
                h.next_id += 1;
                h.pending.insert(id, Persistent::save(&ctx, resolve));
                h.timers.push((Instant::now() + Duration::from_millis(ms), id));
                Ok(promise)
            })?,
        )?;
    }

    // --- URL
    func!("__parse_url", |a, h| parse_url(&s(&a, 0)));

    // --- crypto (hex transport)
    let hx = |r: crypto::CryptoResult<Vec<u8>>| -> rquickjs::Result<String> {
        r.map(hex::encode).map_err(|e| rquickjs::Error::new_from_js_message("crypto", "hex", e))
    };
    func!("__crypto_get_random_values_hex", |a, h| hex::encode(crypto::random(n(&a, 0, 0.0) as usize)));
    func!("__crypto_digest_hex_raw", |a, h| hx(crypto::digest(&s(&a, 0), &crypto::hex_to_bytes(&s(&a, 1)))));
    func!("__crypto_hmac_hex_raw", |a, h| hx(crypto::hmac(
        &s(&a, 0),
        &crypto::hex_to_bytes(&s(&a, 1)),
        &crypto::hex_to_bytes(&s(&a, 2)),
    )));
    func!("__crypto_pbkdf2_hex", |a, h| hx(crypto::pbkdf2(
        &crypto::hex_to_bytes(&s(&a, 0)),
        &crypto::hex_to_bytes(&s(&a, 1)),
        n(&a, 2, 1000.0) as u32,
        n(&a, 3, 256.0) as u32,
        &Some(s(&a, 4)).filter(|x| !x.is_empty()).unwrap_or_else(|| "SHA256".into()),
    )));
    func!("__crypto_aes_encrypt_hex", |a, h| hx(crypto::aes(
        true,
        &s(&a, 0),
        &crypto::hex_to_bytes(&s(&a, 1)),
        &crypto::hex_to_bytes(&s(&a, 2)),
        &crypto::hex_to_bytes(&s(&a, 3)),
    )));
    func!("__crypto_aes_decrypt_hex", |a, h| hx(crypto::aes(
        false,
        &s(&a, 0),
        &crypto::hex_to_bytes(&s(&a, 1)),
        &crypto::hex_to_bytes(&s(&a, 2)),
        &crypto::hex_to_bytes(&s(&a, 3)),
    )));
    func!("__crypto_sign_hex", |a, h| Err::<String, _>(rquickjs::Error::new_from_js_message(
        "crypto", "sign", "RSA/ECDSA signing is not supported yet"
    )));
    func!("__crypto_verify_hex", |a, h| Err::<bool, _>(rquickjs::Error::new_from_js_message(
        "crypto", "verify", "RSA/ECDSA verification is not supported yet"
    )));
    func!("__crypto_digest_hex", |a, h| crypto::digest(&s(&a, 0), s(&a, 1).as_bytes()).map(hex::encode).unwrap_or_default());
    func!("__crypto_hmac_hex", |a, h| {
        crypto::hmac(&s(&a, 0), s(&a, 1).as_bytes(), s(&a, 2).as_bytes()).map(hex::encode).unwrap_or_default()
    });
    func!("__crypto_base64_encode", |a, h| crypto::base64_encode(&s(&a, 0)));
    func!("__crypto_base64_decode", |a, h| crypto::base64_decode(&s(&a, 0)));
    func!("__crypto_utf8_to_hex", |a, h| hex::encode(s(&a, 0).as_bytes()));
    func!("__crypto_hex_to_utf8", |a, h| String::from_utf8_lossy(&crypto::hex_to_bytes(&s(&a, 0))).into_owned());

    // --- DOM (cheerio)
    func!("__cheerio_load", |a, h| h.dom.load(&s(&a, 0)));
    func!("__cheerio_select", |a, h| h.dom.select(&s(&a, 0), &s(&a, 1)));
    func!("__cheerio_find", |a, h| h.dom.find(&s(&a, 1), &s(&a, 2)));
    func!("__cheerio_text", |a, h| h.dom.text(&s(&a, 1)));
    func!("__cheerio_html", |a, h| h.dom.html(&s(&a, 0), &s(&a, 1)));
    func!("__cheerio_inner_html", |a, h| h.dom.html(&s(&a, 0), &s(&a, 1)));
    func!("__cheerio_attr", |a, h| h.dom.attr(&s(&a, 1), &s(&a, 2)));
    func!("__cheerio_next", |a, h| h.dom.sibling(&s(&a, 1), true));
    func!("__cheerio_prev", |a, h| h.dom.sibling(&s(&a, 1), false));
    Ok(())
}

fn parse_url(input: &str) -> String {
    match url::Url::parse(input) {
        Ok(u) => {
            let hostname = u.host_str().unwrap_or("").to_string();
            let port = u.port().map(|p| p.to_string()).unwrap_or_default();
            json!({
                "protocol": format!("{}:", u.scheme()),
                "host": if port.is_empty() { hostname.clone() } else { format!("{hostname}:{port}") },
                "hostname": hostname,
                "port": port,
                "pathname": if u.path().is_empty() { "/" } else { u.path() },
                "search": u.query().map(|q| format!("?{q}")).unwrap_or_default(),
                "hash": u.fragment().map(|f| format!("#{f}")).unwrap_or_default(),
            })
            .to_string()
        }
        Err(_) => json!({
            "protocol": "", "host": "", "hostname": "", "port": "",
            "pathname": "/", "search": "", "hash": ""
        })
        .to_string(),
    }
}

struct FetchRequest {
    url: String,
    method: String,
    headers_json: String,
    body_kind: String,
    body: String,
    follow_redirects: bool,
}

fn agents() -> &'static (ureq::Agent, ureq::Agent) {
    static AGENTS: OnceLock<(ureq::Agent, ureq::Agent)> = OnceLock::new();
    AGENTS.get_or_init(|| {
        let make = |redirects: u32| -> ureq::Agent {
            ureq::Agent::config_builder()
                .http_status_as_error(false)
                .max_redirects(redirects)
                .max_redirects_will_error(false)
                .allow_non_standard_methods(true)
                .timeout_global(Some(Duration::from_secs(30)))
                .build()
                .into()
        };
        (make(10), make(0))
    })
}

/// Performs a plugin's HTTP request; never fails, errors become `ok: false`.
fn native_fetch(r: FetchRequest) -> String {
    match try_fetch(&r) {
        Ok(v) => v.to_string(),
        Err(e) => json!({
            "ok": false, "status": 0, "statusText": e, "url": r.url,
            "body": "", "bodyBase64": "", "headers": {}
        })
        .to_string(),
    }
}

fn try_fetch(r: &FetchRequest) -> Result<Json, String> {
    use base64::Engine;
    use ureq::ResponseExt;
    let b64 = base64::engine::general_purpose::STANDARD;

    let headers: Map<String, Json> = serde_json::from_str(&r.headers_json).unwrap_or_default();
    let mut builder = ureq::http::Request::builder().method(r.method.as_str()).uri(r.url.as_str());
    let mut has_ua = false;
    for (k, v) in &headers {
        if let Some(v) = v.as_str() {
            has_ua |= k.eq_ignore_ascii_case("user-agent");
            builder = builder.header(k.as_str(), v);
        }
    }
    if !has_ua {
        builder = builder.header("User-Agent", USER_AGENT);
    }
    let body: Option<Vec<u8>> = match r.body_kind.as_str() {
        "text" => Some(r.body.clone().into_bytes()),
        "base64" => Some(b64.decode(r.body.as_bytes()).map_err(|e| e.to_string())?),
        _ => None,
    };
    let (with_redirects, without) = agents();
    let agent = if r.follow_redirects { with_redirects } else { without };
    let mut resp = match body {
        Some(b) => agent.run(builder.body(b).map_err(|e| e.to_string())?),
        None => agent.run(builder.body(ureq::SendBody::none()).map_err(|e| e.to_string())?),
    }
    .map_err(|e| e.to_string())?;

    let status = resp.status();
    let final_url = resp.get_uri().to_string();
    let mut out_headers = Map::new();
    for (k, v) in resp.headers() {
        let key = k.as_str().to_lowercase();
        let mut val = String::from_utf8_lossy(v.as_bytes()).into_owned();
        if let Some(Json::String(prev)) = out_headers.get(&key) {
            val = format!("{prev}, {val}");
        }
        if val.len() > MAX_HEADER_CHARS {
            val.truncate(MAX_HEADER_CHARS);
        }
        out_headers.insert(key, Json::String(val));
    }
    let bytes = resp
        .body_mut()
        .with_config()
        .limit(32 * 1024 * 1024)
        .read_to_vec()
        .map_err(|e| e.to_string())?;
    Ok(json!({
        "ok": status.is_success(),
        "status": status.as_u16(),
        "statusText": status.canonical_reason().unwrap_or(""),
        "url": final_url,
        "body": String::from_utf8_lossy(&bytes),
        "bodyBase64": b64.encode(&bytes),
        "headers": out_headers,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_code(code: &str) -> Result<String, String> {
        run(
            &Job {
                scraper_id: "test",
                code,
                settings_json: r#"{"quality":"1080p"}"#,
                tmdb_api_key: "",
                tmdb_id: "603",
                media_type: "movie",
                season: None,
                episode: None,
                cancel: None,
            },
            Duration::from_secs(20),
        )
    }

    #[test]
    fn host_functions() {
        let code = r#"
            async function getStreams(id, type) {
                await new Promise(r => setTimeout(r, 30));
                var $ = cheerio.load('<ul><li class="a" data-x="1">One</li><li>Two <b>bold</b></li><li>Three</li></ul>');
                var u = new URL('https://example.com:8080/a/b?q=1#h');
                var md5 = CryptoJS.MD5('abc').toString();
                var sha = CryptoJS.SHA256('abc').toString();
                var key = CryptoJS.enc.Utf8.parse('0123456789abcdef');
                var iv = CryptoJS.enc.Utf8.parse('fedcba9876543210');
                var enc = CryptoJS.AES.encrypt('secret text', key, { iv: iv });
                var dec = CryptoJS.AES.decrypt(enc, key, { iv: iv }).toString(CryptoJS.enc.Utf8);
                return [{
                    url: 'https://x/' + id, title: type,
                    li: $('li').length, first: $('li.a').attr('data-x'), text: $('li').eq(1).text(),
                    contains: $('li:contains("Three")').length, next: $('li.a').next().text(),
                    host: u.hostname, port: u.port, path: u.pathname, search: u.search,
                    md5: md5, sha: sha, dec: dec, b64: btoa('hi'), setting: SCRAPER_SETTINGS.quality,
                }];
            }
            module.exports = { getStreams };
        "#;
        let out: Json = serde_json::from_str(&run_code(code).unwrap()).unwrap();
        let r = &out[0];
        println!("{r:#}");
        assert_eq!(r["url"], "https://x/603");
        assert_eq!(r["li"], 3);
        assert_eq!(r["first"], "1");
        assert_eq!(r["text"], "Two bold");
        assert_eq!(r["contains"], 1);
        assert_eq!(r["next"], "Two bold");
        assert_eq!(r["host"], "example.com");
        assert_eq!(r["port"], "8080");
        assert_eq!(r["search"], "?q=1");
        assert_eq!(r["md5"], "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(r["sha"], "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(r["dec"], "secret text");
        assert_eq!(r["b64"], "aGk=");
        assert_eq!(r["setting"], "1080p");
    }

    #[test]
    fn fetch_works() {
        let code = r#"
            module.exports.getStreams = async function() {
                var r = await fetch('https://v3-cinemeta.strem.io/manifest.json');
                var j = await r.json();
                return [{ url: 'u', status: r.status, ok: r.ok, id: j.id, ct: r.headers.get('Content-Type') }];
            };
        "#;
        let out: Json = serde_json::from_str(&run_code(code).unwrap()).unwrap();
        println!("{:#}", out[0]);
        assert_eq!(out[0]["status"], 200);
        assert_eq!(out[0]["id"], "com.linvo.cinemeta");
    }

    #[test]
    fn timeout_and_errors() {
        assert!(run_code("throw new Error('boom')").is_err());
        let out = run_code("module.exports.getStreams = function(){ throw new Error('x') }").unwrap();
        assert_eq!(out, "[]");
        let start = Instant::now();
        let r = run(
            &Job { scraper_id: "t", code: "module.exports.getStreams = function(){ while(true){} }", settings_json: "{}",
                   tmdb_api_key: "", tmdb_id: "1", media_type: "movie", season: None, episode: None, cancel: None },
            Duration::from_secs(1),
        );
        assert!(r.is_err() && start.elapsed() < Duration::from_secs(5));
    }
}
