//! REST API v1 (`/api/v1/…`, JSON) for scripts and other programs: the
//! receiver's state, multiplex, stations, slides and logos, tuning, the
//! sources of the channels. Described for Swagger UI in `openapi.json`
//! (`/api/v1/openapi.json`, the page `api-docs.html`).
//!
//! Callers bring a token (`Authorization: Bearer mdab_…`) that the admin made
//! in Settings > API, with one of three levels: read < tune < admin. The
//! program in front of an embedded MagicDAB (embed.rs) may use its proxy
//! secret instead: admin. Tokens are kept as SHA-256 of the secret only
//! (data/api-tokens.json): the secret is shown once, when it is made.

use crate::radio::{ApiReply, ApiRequest, Command};
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const FILE: &str = "api-tokens.json";
const TOKENS_MAX: usize = 50;
const NAME_MAX: usize = 60;
/// A token's last use is written down at most this often.
const USE_NOTE: i64 = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    Read,
    Tune,
    Admin,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Token {
    id: String,
    name: String,
    scope: Scope,
    /// SHA-256 (hex) of the whole secret.
    hash: String,
    created: i64,
    #[serde(default)]
    last_used: Option<i64>,
    #[serde(default)]
    last_address: Option<String>,
}

struct Store {
    path: PathBuf,
    tokens: RwLock<Vec<Token>>,
}

static STORE: OnceLock<Store> = OnceLock::new();
static STARTED: OnceLock<Instant> = OnceLock::new();
/// Settings > API > Read without a token (config.rs `api_public_read`).
static PUBLIC_READ: AtomicBool = AtomicBool::new(false);
/// The last call of a token that may tune (unix s). A program that steers the
/// tuner through the API (MagicDAB Monitor: a fixed multiplex or a rotation) polls
/// all the time; while it does, the idle background scan keeps away from the tuner.
static TUNER_CLIENT: AtomicI64 = AtomicI64::new(0);

/// A token that may tune was used within the last `within` seconds.
pub fn tuner_client_active(within: i64) -> bool {
    chrono::Utc::now().timestamp() - TUNER_CLIENT.load(Ordering::Relaxed) <= within
}

/// The reading of the API open to anyone, or not (from the settings).
pub fn set_public_read(on: bool) {
    if PUBLIC_READ.swap(on, Ordering::Relaxed) != on {
        log::info!("API: reading {}", if on { "open without a token" } else { "with a token only" });
    }
}

/// The tokens of the data folder, once at the start.
pub fn init(data_dir: &std::path::Path) {
    let _ = STARTED.set(Instant::now());
    let path = data_dir.join(FILE);
    let tokens: Vec<Token> = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    if !tokens.is_empty() {
        log::info!("API: {} token(s)", tokens.len());
    }
    let _ = STORE.set(Store { path, tokens: RwLock::new(tokens) });
}

/// Seconds since the program started.
pub fn uptime() -> u64 {
    STARTED.get().map(|s| s.elapsed().as_secs()).unwrap_or(0)
}

fn save(store: &Store, tokens: &[Token]) {
    match serde_json::to_vec_pretty(tokens) {
        Ok(data) => {
            if let Err(e) = crate::config::write_private(&store.path, &data) {
                log::warn!("API: cannot write {}: {e}", store.path.display());
            }
        }
        Err(e) => log::warn!("API: tokens not written: {e}"),
    }
}

fn sha256_hex(s: &str) -> String {
    Sha256::digest(s.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

fn random_text(n: usize) -> String {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    (0..n).map(|_| CHARS[rand::random::<u32>() as usize % CHARS.len()] as char).collect()
}

/// The tokens for Settings > API (without their hashes).
pub fn list_json() -> Value {
    let Some(store) = STORE.get() else { return json!([]) };
    let list: Vec<Value> = store
        .tokens
        .read()
        .iter()
        .map(|t| json!({"id": t.id, "name": t.name, "scope": t.scope, "created": t.created, "lastUsed": t.last_used, "lastAddress": t.last_address}))
        .collect();
    json!(list)
}

/// A new token: its id and the secret, which nobody sees again.
pub fn create(name: &str, scope: Scope) -> Result<(String, String), &'static str> {
    let store = STORE.get().ok_or("api_tokens_unavailable")?;
    let name: String = name.trim().chars().filter(|c| !c.is_control()).take(NAME_MAX).collect();
    if name.is_empty() {
        return Err("api_token_name_needed");
    }
    let mut tokens = store.tokens.write();
    if tokens.len() >= TOKENS_MAX {
        return Err("api_tokens_full");
    }
    let id = loop {
        let id = random_text(8).to_ascii_lowercase();
        if !tokens.iter().any(|t| t.id == id) {
            break id;
        }
    };
    let secret = format!("mdab_{id}_{}", random_text(40));
    tokens.push(Token {
        id: id.clone(),
        name,
        scope,
        hash: sha256_hex(&secret),
        created: chrono::Utc::now().timestamp(),
        last_used: None,
        last_address: None,
    });
    save(store, &tokens);
    Ok((id, secret))
}

pub fn delete(id: &str) -> Option<String> {
    let store = STORE.get()?;
    let mut tokens = store.tokens.write();
    let i = tokens.iter().position(|t| t.id == id)?;
    let t = tokens.remove(i);
    save(store, &tokens);
    Some(t.name)
}

/// The caller with the proxy secret (embed.rs).
const FRONT: &str = "the program in front";

/// Who calls, with which level: the proxy secret (embed.rs) or a token.
fn caller(headers: &HeaderMap, address: &str) -> Option<(Scope, String)> {
    if crate::embed::proxy_admin(headers) {
        return Some((Scope::Admin, FRONT.into()));
    }
    let auth = headers.get(header::AUTHORIZATION)?.to_str().ok()?.trim();
    let secret = auth.strip_prefix("Bearer ").or_else(|| auth.strip_prefix("bearer "))?.trim();
    let id = secret.strip_prefix("mdab_")?.split('_').next()?;
    let store = STORE.get()?;
    let hash = sha256_hex(secret);
    let now = chrono::Utc::now().timestamp();
    let (scope, name, note) = {
        let tokens = store.tokens.read();
        let t = tokens.iter().find(|t| t.id == id)?;
        if !same(hash.as_bytes(), t.hash.as_bytes()) {
            return None;
        }
        let note = t.last_used.is_none_or(|u| now - u >= USE_NOTE) || t.last_address.as_deref() != Some(address);
        (t.scope, t.name.clone(), note)
    };
    if scope >= Scope::Tune {
        TUNER_CLIENT.store(now, Ordering::Relaxed);
    }
    if note {
        let mut tokens = store.tokens.write();
        if let Some(t) = tokens.iter_mut().find(|t| t.id == id) {
            t.last_used = Some(now);
            t.last_address = Some(address.to_string());
        }
        save(store, &tokens);
    }
    Some((scope, format!("token \"{name}\"")))
}

fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn json_error(code: StatusCode, message: &str) -> Response {
    (code, Json(json!({ "error": message }))).into_response()
}

#[derive(Clone)]
struct ApiState {
    radio: crossbeam_channel::Sender<Command>,
}

/// Why a call gets no answer of the receiver.
enum Denied {
    NoToken,
    Level,
    /// Over the budget of its token or address.
    TooMany,
    /// `WAITING_MAX` calls wait for the radio thread already.
    Busy,
    NotRunning,
    NoAnswer,
}

impl IntoResponse for Denied {
    fn into_response(self) -> Response {
        match self {
            Denied::NoToken => json_error(StatusCode::UNAUTHORIZED, "a token is needed: Authorization: Bearer mdab_… (Settings > API)"),
            Denied::Level => json_error(StatusCode::FORBIDDEN, "the token's level is too low for this"),
            Denied::TooMany => json_error(StatusCode::TOO_MANY_REQUESTS, "too many calls: at most 10 a second"),
            Denied::Busy => json_error(StatusCode::SERVICE_UNAVAILABLE, "the receiver is busy with other calls: try again in a moment"),
            Denied::NotRunning => json_error(StatusCode::SERVICE_UNAVAILABLE, "the receiver is not running"),
            Denied::NoAnswer => json_error(StatusCode::GATEWAY_TIMEOUT, "the receiver did not answer"),
        }
    }
}

/// The caller may do this (who it is, for the log), or why not.
fn allow(headers: &HeaderMap, address: &str, need: Scope) -> Result<(Scope, String), Denied> {
    match caller(headers, address) {
        Some((scope, who)) if scope >= need => Ok((scope, who)),
        Some(_) => Err(Denied::Level),
        // (Settings > API > Read without a token)
        None if need == Scope::Read && PUBLIC_READ.load(Ordering::Relaxed) => Ok((Scope::Read, "anyone".into())),
        None => Err(Denied::NoToken),
    }
}

/// The address of the caller (for the token list), as access.rs takes it.
fn address(headers: &HeaderMap, addr: std::net::SocketAddr) -> String {
    crate::client_addr(headers, addr).to_string()
}

/// Calls waiting for the radio thread at once; more get 503 at once, so that
/// its queue does not grow and the listeners keep their sound (48 parallel
/// calls without it took a third of a listener's packets).
const WAITING_MAX: usize = 4;
/// Calls a second for each token and each address, and the burst allowed.
const RATE: f64 = 10.0;
const BURST: f64 = 20.0;
/// Answers built of the whole multiplex are kept this long for the next caller.
const KEEP: Duration = Duration::from_secs(1);

static WAITING: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(WAITING_MAX);

/// The budget of a token or an address: whether one more call fits now.
fn spend(key: &str) -> bool {
    static BUCKETS: OnceLock<parking_lot::Mutex<HashMap<String, (f64, Instant)>>> = OnceLock::new();
    let mut b = BUCKETS.get_or_init(Default::default).lock();
    let now = Instant::now();
    if b.len() > 10_000 {
        b.retain(|_, (_, t)| now.duration_since(*t) < Duration::from_secs(10));
    }
    let (left, at) = b.entry(key.to_string()).or_insert((BURST, now));
    *left = (*left + now.duration_since(*at).as_secs_f64() * RATE).min(BURST);
    *at = now;
    if *left >= 1.0 {
        *left -= 1.0;
        true
    } else {
        false
    }
}

/// A refused call into the log, at most once a minute for an address (a
/// guessed or revoked token is seen, a flood does not fill the log).
fn note_refused(address: &str, why: &str) {
    static LAST: OnceLock<parking_lot::Mutex<HashMap<String, Instant>>> = OnceLock::new();
    let mut last = LAST.get_or_init(Default::default).lock();
    let now = Instant::now();
    if last.len() > 10_000 {
        last.retain(|_, t| now.duration_since(*t) < Duration::from_secs(60));
    }
    if last.get(address).is_none_or(|t| now.duration_since(*t) >= Duration::from_secs(60)) {
        last.insert(address.to_string(), now);
        log::warn!("API: {address} refused ({why}; once a minute in the log)");
    }
}

/// Answers kept for `KEEP`, by what was asked.
fn kept(key: &str) -> Option<ApiReply> {
    let c = cache().lock();
    c.get(key).filter(|(t, _)| t.elapsed() < KEEP).map(|(_, r)| r.clone())
}

fn keep(key: String, reply: &ApiReply) {
    let mut c = cache().lock();
    c.retain(|_, (t, _)| t.elapsed() < KEEP);
    c.insert(key, (Instant::now(), reply.clone()));
}

fn cache() -> &'static parking_lot::Mutex<HashMap<String, (Instant, ApiReply)>> {
    static CACHE: OnceLock<parking_lot::Mutex<HashMap<String, (Instant, ApiReply)>>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// Who calls, as allowed for this call.
struct Caller {
    scope: Scope,
    /// For the log: the token's name and the address.
    who: String,
}

/// Checks the caller and its budget: the caller, or the answer that refuses it.
fn admit(headers: &HeaderMap, ci: &Ci, need: Scope) -> Result<Caller, Denied> {
    let ip = address(headers, ci.0);
    let (scope, who) = match allow(headers, &ip, need) {
        Ok(c) => c,
        Err(d) => {
            note_refused(&ip, if matches!(d, Denied::NoToken) { "no valid token" } else { "level too low" });
            return Err(d);
        }
    };
    // (each token and each address its own budget: a token shared by many
    // addresses, or many tokens from one, are held up alike; the program in
    // front, with the users of its own behind one name, is held by
    // WAITING_MAX alone)
    let front = who == FRONT;
    if !front && (!spend(&format!("a {ip}")) || (who != "anyone" && !spend(&format!("t {who}")))) {
        return Err(Denied::TooMany);
    }
    Ok(Caller { scope, who: format!("{who} from {ip}") })
}

/// The answer of the radio thread, from the kept ones when `key` is given
/// and one is fresh.
async fn fetch(st: &ApiState, req: ApiRequest, key: Option<String>) -> Result<ApiReply, Denied> {
    if let Some(r) = key.as_deref().and_then(kept) {
        return Ok(r);
    }
    let Ok(_permit) = WAITING.try_acquire() else {
        return Err(Denied::Busy);
    };
    let (tx, rx) = tokio::sync::oneshot::channel();
    if st.radio.send(Command::Api(req, tx)).is_err() {
        return Err(Denied::NotRunning);
    }
    match tokio::time::timeout(Duration::from_secs(10), rx).await {
        Ok(Ok(r)) => {
            if let Some(k) = key {
                keep(k, &r);
            }
            Ok(r)
        }
        _ => Err(Denied::NoAnswer),
    }
}

async fn respond(r: ApiReply) -> Response {
    match r {
        ApiReply::Json(204, _) => StatusCode::NO_CONTENT.into_response(),
        ApiReply::Json(code, v) => (StatusCode::from_u16(code).unwrap_or(StatusCode::OK), Json(v)).into_response(),
        ApiReply::Bytes(mime, data) => ([(header::CONTENT_TYPE, mime)], data.to_vec()).into_response(),
        // (read here, not in the radio thread)
        ApiReply::File(mime, path) => match tokio::fs::read(&path).await {
            Ok(data) => ([(header::CONTENT_TYPE, mime)], data).into_response(),
            Err(_) => json_error(StatusCode::NOT_FOUND, "no logo of this service"),
        },
    }
}

/// A call: the caller and its budget checked, the radio thread asked (or a
/// kept answer taken).
async fn call(
    st: &ApiState,
    headers: &HeaderMap,
    ci: &Ci,
    need: Scope,
    req: impl FnOnce(&Caller) -> ApiRequest,
    key: Option<String>,
) -> Response {
    let c = match admit(headers, ci, need) {
        Ok(c) => c,
        Err(d) => return d.into_response(),
    };
    finish(st, req(&c), key).await
}

async fn finish(st: &ApiState, req: ApiRequest, key: Option<String>) -> Response {
    match fetch(st, req, key).await {
        Ok(r) => respond(r).await,
        Err(d) => d.into_response(),
    }
}

/// Whether the multiplex received now carries the station (`wide`: or the
/// station list knows it), from the kept answers: an SId made up for each
/// call does not reach the radio thread.
async fn known(st: &ApiState, sid: u32, wide: bool) -> Result<bool, Denied> {
    let has = |v: &Value| v.as_array().is_some_and(|l| l.iter().any(|s| s["sid"].as_u64() == Some(u64::from(sid))));
    if let ApiReply::Json(_, v) = fetch(st, ApiRequest::Services { all: false }, Some("services false".into())).await? {
        if has(&v) {
            return Ok(true);
        }
    }
    if wide {
        if let ApiReply::Json(_, v) = fetch(st, ApiRequest::Services { all: true }, Some("services true".into())).await? {
            return Ok(v["ensembles"].as_array().is_some_and(|l| l.iter().any(|e| has(&e["services"]))));
        }
    }
    Ok(false)
}

/// An SId as the interface writes it (hex, "4C7E" or "0x4C7E").
fn sid(s: &str) -> Option<u32> {
    let s = s.trim();
    let s = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).unwrap_or(s);
    if s.is_empty() || s.len() > 8 {
        return None;
    }
    u32::from_str_radix(s, 16).ok()
}

type Ci = axum::extract::ConnectInfo<std::net::SocketAddr>;

fn yes(v: Option<&str>) -> bool {
    v.is_some_and(|v| matches!(v, "1" | "true" | "yes"))
}

macro_rules! read_endpoint {
    ($name:ident, $req:expr, $key:expr) => {
        async fn $name(State(st): State<ApiState>, ci: Ci, headers: HeaderMap) -> Response {
            call(&st, &headers, &ci, Scope::Read, |_| $req, Some($key.into())).await
        }
    };
}

read_endpoint!(status, ApiRequest::Status, "status");
read_endpoint!(channels, ApiRequest::Channels, "channels");
read_endpoint!(ensemble, ApiRequest::Ensemble, "ensemble");
read_endpoint!(signal, ApiRequest::Signal, "signal");
/// The transmitters heard: distances and bearings from the position others may
/// see (the dead zone); from the receiver's own for admins only. (Each its own
/// cache entry: an admin's answer never goes to another caller.)
async fn tii(State(st): State<ApiState>, ci: Ci, headers: HeaderMap) -> Response {
    let c = match admit(&headers, &ci, Scope::Read) {
        Ok(c) => c,
        Err(d) => return d.into_response(),
    };
    let admin = c.scope >= Scope::Admin;
    finish(&st, ApiRequest::Tii { admin }, Some(if admin { "tii admin" } else { "tii" }.into())).await
}

/// The data services and their carousels, of the main multiplex or (`?channel=`) a side receiver's.
async fn data(State(st): State<ApiState>, ci: Ci, headers: HeaderMap, Query(q): Query<ChannelQuery>) -> Response {
    let channel = q.channel.map(|c| c.trim().to_uppercase()).filter(|c| !c.is_empty());
    // (a channel no receiver decodes never reaches the radio thread: each made-up
    // one would be a call of its own past the cache)
    if let Some(ch) = &channel {
        if let Err(d) = admit(&headers, &ci, Scope::Read) {
            return d.into_response();
        }
        match decoded_on(&st, ch, None).await {
            Ok(true) => {}
            Ok(false) => return json_error(StatusCode::NOT_FOUND, "no multiplex decoded now on this channel"),
            Err(d) => return d.into_response(),
        }
    }
    let key = format!("data {}", channel.as_deref().unwrap_or("-"));
    call(&st, &headers, &ci, Scope::Read, move |_| ApiRequest::Data { channel: channel.clone() }, Some(key)).await
}

#[derive(Deserialize)]
struct FlagQuery {
    #[serde(default)]
    all: Option<String>,
    #[serde(default)]
    history: Option<String>,
}

async fn monitor(State(st): State<ApiState>, ci: Ci, headers: HeaderMap, Query(q): Query<FlagQuery>) -> Response {
    let history = yes(q.history.as_deref());
    call(&st, &headers, &ci, Scope::Read, |_| ApiRequest::Monitor { history }, Some(format!("monitor {history}"))).await
}

/// The monitoring data (monitor.rs) as Prometheus text: one line per
/// multiplex or station and value, nothing for what is not known.
async fn metrics(State(st): State<ApiState>, ci: Ci, headers: HeaderMap) -> Response {
    if let Err(d) = admit(&headers, &ci, Scope::Read) {
        return d.into_response();
    }
    match fetch(&st, ApiRequest::Monitor { history: false }, Some("monitor false".into())).await {
        Ok(ApiReply::Json(200, v)) => {
            ([(header::CONTENT_TYPE, "text/plain; version=0.0.4; charset=utf-8")], prometheus(&v)).into_response()
        }
        Ok(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "no monitoring data"),
        Err(d) => d.into_response(),
    }
}

fn label_value(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n")
}

fn prometheus(v: &Value) -> String {
    use std::fmt::Write;
    // (name, help, kind) and the lines of each, in this order
    let mut families: Vec<(&str, &str, &str, Vec<String>)> = Vec::new();
    let mut add = |name: &'static str, help: &'static str, kind: &'static str, labels: &str, value: Option<f64>| {
        let Some(value) = value.filter(|x| x.is_finite()) else { return };
        let line = if labels.is_empty() { format!("{name} {value}") } else { format!("{name}{{{labels}}} {value}") };
        match families.iter_mut().find(|f| f.0 == name) {
            Some(f) => f.3.push(line),
            None => families.push((name, help, kind, vec![line])),
        }
    };
    add("magicdab_up", "1 while MagicDAB answers", "gauge", "", Some(1.0));
    add(
        "magicdab_monitor_all",
        "1 when every station is decoded (Settings > Receiver > Monitoring)",
        "gauge",
        "",
        Some(if v["monitorAll"].as_bool() == Some(true) { 1.0 } else { 0.0 }),
    );
    for m in v["multiplexes"].as_array().into_iter().flatten() {
        let ch = m["channel"].as_str().unwrap_or("");
        let ens = m["ensemble"]["label"].as_str().unwrap_or("");
        let mux = format!(
            "channel=\"{}\",receiver=\"{}\",source=\"{}\",ensemble=\"{}\"",
            label_value(ch),
            m["receiver"].as_str().unwrap_or(""),
            m["source"].as_str().unwrap_or(""),
            label_value(ens.trim())
        );
        let b = |x: &Value| x.as_bool().map(|b| if b { 1.0 } else { 0.0 });
        add("magicdab_connected", "1 while the input of the multiplex delivers (tuner, stream)", "gauge", &mux, b(&m["connected"]));
        add("magicdab_synced", "1 while the receiver is synchronised to the multiplex", "gauge", &mux, b(&m["signal"]["synced"]));
        add(
            "magicdab_snr_db",
            "Signal to noise ratio (dB, tuners and recordings)",
            "gauge",
            &mux,
            m["signal"]["snr"].as_f64().filter(|_| m["source"] == "tuner" || m["source"] == "file"),
        );
        let rf = m["source"] == "tuner" || m["source"] == "file";
        add(
            "magicdab_mer_db",
            "Modulation error ratio of the FIC symbols (dB, tuners and recordings)",
            "gauge",
            &mux,
            m["signal"]["mer"].as_f64().filter(|_| rf),
        );
        // (a second multiplex on the channel: the SNR is then capped by the MER)
        let second = m["signal"]["interference"].as_bool().map(|i| i || m["signal"]["cochannel"].as_array().is_some_and(|l| !l.is_empty()));
        add(
            "magicdab_second_multiplex",
            "1 while a second multiplex on the channel spoils the reception (tuners and recordings)",
            "gauge",
            &mux,
            second.filter(|_| rf).map(|b| if b { 1.0 } else { 0.0 }),
        );
        add("magicdab_fic_error_ratio", "Share of FIC blocks with errors", "gauge", &mux, m["signal"]["fibErrorRate"].as_f64());
        add("magicdab_services", "Stations of the multiplex", "gauge", &mux, m["services"].as_array().map(|l| l.len() as f64));
        let q = &m["quality"];
        add("magicdab_snr_min60_db", "Lowest SNR of the last minute (dB)", "gauge", &mux, q["snrMin60"].as_f64());
        add("magicdab_snr_mean60_db", "Mean SNR of the last minute (dB)", "gauge", &mux, q["snrMean60"].as_f64());
        add(
            "magicdab_fic_error_percent60",
            "FIC blocks with errors in the last minute (%)",
            "gauge",
            &mux,
            q["ficErrorPercent60"].as_f64(),
        );
        add("magicdab_unsynced_seconds60", "Seconds without sync in the last minute", "gauge", &mux, q["unsyncedSeconds60"].as_f64());
        add(
            "magicdab_mux_au_error_percent60",
            "Audio units lost in the last minute, all stations of the multiplex (%)",
            "gauge",
            &mux,
            q["auErrorPercent60"].as_f64(),
        );
        for s in m["services"].as_array().into_iter().flatten() {
            let sv = format!(
                "{mux},sid=\"{}\",service=\"{}\"",
                s["sid"].as_str().unwrap_or(""),
                label_value(s["label"].as_str().unwrap_or("").trim())
            );
            let a = &s["audio"];
            add("magicdab_loudness_momentary_lufs", "Momentary loudness (400 ms, BS.1770, LUFS)", "gauge", &sv, a["momentary"].as_f64());
            add("magicdab_loudness_short_term_lufs", "Short-term loudness (3 s, LUFS)", "gauge", &sv, a["shortTerm"].as_f64());
            add("magicdab_loudness_mean60_lufs", "Mean loudness of the last minute (LUFS, ungated)", "gauge", &sv, a["mean60"].as_f64());
            add("magicdab_loudness_max60_lufs", "Highest momentary loudness of the last minute (LUFS)", "gauge", &sv, a["max60"].as_f64());
            add("magicdab_peak60_dbfs", "Sample peak of the last minute (dBFS)", "gauge", &sv, a["peak60"].as_f64());
            add(
                "magicdab_silent_seconds",
                "How long the station has been silent (momentary under -55 LUFS)",
                "gauge",
                &sv,
                a["silentSeconds"].as_f64(),
            );
            let e = &s["errors"];
            add("magicdab_au_error_percent", "Audio units lost in the last minute (%)", "gauge", &sv, e["auErrorPercent"].as_f64());
            add("magicdab_au_errors_total", "Audio units lost since decoding began", "counter", &sv, e["totals"]["auErrors"].as_f64());
            add(
                "magicdab_rs_uncorrectable_total",
                "Reed-Solomon words that could not be corrected since decoding began",
                "counter",
                &sv,
                e["totals"]["rsUncorrectable"].as_f64(),
            );
        }
    }
    let mut out = String::new();
    for (name, help, kind, lines) in families {
        let _ = writeln!(out, "# HELP {name} {help}\n# TYPE {name} {kind}");
        for l in lines {
            let _ = writeln!(out, "{l}");
        }
    }
    out
}

async fn services(State(st): State<ApiState>, ci: Ci, headers: HeaderMap, Query(q): Query<FlagQuery>) -> Response {
    let all = yes(q.all.as_deref());
    call(&st, &headers, &ci, Scope::Read, |_| ApiRequest::Services { all }, Some(format!("services {all}"))).await
}

macro_rules! service_endpoint {
    ($name:ident, $make:expr, $what:expr, $wide:expr) => {
        async fn $name(State(st): State<ApiState>, ci: Ci, headers: HeaderMap, Path(id): Path<String>) -> Response {
            if let Err(d) = admit(&headers, &ci, Scope::Read) {
                return d.into_response();
            }
            let Some(sid) = sid(&id) else { return json_error(StatusCode::BAD_REQUEST, "an SId in hex, e.g. 4C7E") };
            match known(&st, sid, $wide).await {
                Ok(true) => finish(&st, ($make)(sid), Some(format!("{} {sid:X}", $what))).await,
                Ok(false) => json_error(StatusCode::NOT_FOUND, "no such service on the multiplex received now"),
                Err(d) => d.into_response(),
            }
        }
    };
}

service_endpoint!(service, |sid| ApiRequest::Service { sid }, "service", false);

/// A station's audio as broadcast, nothing decoded or encoded for it
/// (rawaudio.rs): LOAS/LATM AAC of DAB+ (`audio/MP4A-LATM`, ffmpeg `-f loas`),
/// MPEG Layer II of DAB (`audio/mpeg`). With `?channel=` one of a side receiver
/// (Monitoring). Only a station a receiver decodes now; with a token only (not
/// "Read without a token": it is every station's sound).
async fn raw(State(st): State<ApiState>, ci: Ci, headers: HeaderMap, Path(id): Path<String>, Query(q): Query<ChannelQuery>) -> Response {
    use crate::rawaudio::{Refused, RAW};
    if let Err(d) = admit(&headers, &ci, Scope::Read) {
        return d.into_response();
    }
    let ip = address(&headers, ci.0);
    if caller(&headers, &ip).is_none() {
        return json_error(StatusCode::UNAUTHORIZED, "raw audio needs a token: Authorization: Bearer mdab_… (Settings > API)");
    }
    let Some(sid) = sid(&id) else { return json_error(StatusCode::BAD_REQUEST, "an SId in hex, e.g. 4C7E") };
    let channel = q.channel.map(|c| c.trim().to_uppercase()).filter(|c| !c.is_empty());
    // (only a channel and SId a receiver decodes now, as for slides)
    let found = match &channel {
        Some(ch) => decoded_on(&st, ch, Some(sid)).await,
        None => known(&st, sid, false).await,
    };
    match found {
        Ok(true) => {}
        Ok(false) => return json_error(StatusCode::NOT_FOUND, "no such service on a multiplex decoded now"),
        Err(d) => return d.into_response(),
    }
    let Some(channel) = channel.or_else(|| RAW.main()) else {
        return json_error(StatusCode::SERVICE_UNAVAILABLE, "no multiplex received now");
    };
    let (mut rx, slot) = match RAW.subscribe(&channel, sid, &ip) {
        Ok(x) => x,
        Err(Refused::Full) => return json_error(StatusCode::SERVICE_UNAVAILABLE, "too many raw listeners on this receiver"),
        Err(Refused::Address) => return json_error(StatusCode::TOO_MANY_REQUESTS, "too many raw listeners from this address"),
    };
    // (the type is known with the first frame; none for a while: not decoded)
    let first = match tokio::time::timeout(Duration::from_secs(15), rx.recv()).await {
        Ok(Ok(f)) => f,
        _ => return json_error(StatusCode::NOT_FOUND, "no audio of this station now (is it decoded?)"),
    };
    let kind = if first.aac { "audio/MP4A-LATM" } else { "audio/mpeg" };
    // (the place goes with the stream: given back when the response ends; a
    // listener behind the shared ring is cut off)
    let body = futures_util::stream::unfold((Some(first), rx, slot), |(first, mut rx, slot)| async move {
        let f = match first {
            Some(f) => f,
            None => rx.recv().await.ok()?,
        };
        Some((Ok::<_, std::io::Error>(axum::body::Bytes::copy_from_slice(&f.data)), (None, rx, slot)))
    });
    Response::builder()
        .header(header::CONTENT_TYPE, kind)
        .header(header::CACHE_CONTROL, "no-cache, no-store")
        .header("x-magicdab-channel", channel)
        .body(axum::body::Body::from_stream(body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// Whether /monitor shows the channel (and with `sid` that station on it):
/// a receiver decodes it now.
async fn decoded_on(st: &ApiState, ch: &str, sid: Option<u32>) -> Result<bool, Denied> {
    let hex = sid.map(|s| format!("{s:04X}"));
    match fetch(st, ApiRequest::Monitor { history: false }, Some("monitor false".into())).await? {
        ApiReply::Json(_, v) => Ok(v["multiplexes"].as_array().is_some_and(|l| {
            l.iter().any(|m| {
                m["channel"].as_str() == Some(ch)
                    && hex
                        .as_deref()
                        .is_none_or(|h| m["services"].as_array().is_some_and(|s| s.iter().any(|s| s["sid"].as_str() == Some(h))))
            })
        })),
        _ => Ok(false),
    }
}

#[derive(Deserialize)]
struct ChannelQuery {
    #[serde(default)]
    channel: Option<String>,
}

/// The slide of a station; with `?channel=` one of a side receiver (with
/// Monitoring, every multiplex mapped to a stream), known from /monitor.
async fn slide(State(st): State<ApiState>, ci: Ci, headers: HeaderMap, Path(id): Path<String>, Query(q): Query<ChannelQuery>) -> Response {
    if let Err(d) = admit(&headers, &ci, Scope::Read) {
        return d.into_response();
    }
    let Some(sid) = sid(&id) else { return json_error(StatusCode::BAD_REQUEST, "an SId in hex, e.g. 4C7E") };
    let channel = q.channel.map(|c| c.trim().to_uppercase()).filter(|c| !c.is_empty());
    let Some(ch) = channel else {
        return match known(&st, sid, false).await {
            Ok(true) => finish(&st, ApiRequest::Slide { sid, channel: None }, Some(format!("slide {sid:X}"))).await,
            Ok(false) => json_error(StatusCode::NOT_FOUND, "no such service on the multiplex received now"),
            Err(d) => d.into_response(),
        };
    };
    // (only a channel and SId /monitor shows reach the radio thread)
    let on = match decoded_on(&st, &ch, Some(sid)).await {
        Ok(on) => on,
        Err(d) => return d.into_response(),
    };
    if !on {
        return json_error(StatusCode::NOT_FOUND, "no such service on a multiplex decoded now");
    }
    finish(&st, ApiRequest::Slide { sid, channel: Some(ch.clone()) }, Some(format!("slide {sid:X} {ch}"))).await
}
// (a logo also of a station of another multiplex heard before)
service_endpoint!(logo, |sid| ApiRequest::Logo { sid }, "logo", true);

async fn sources(State(st): State<ApiState>, ci: Ci, headers: HeaderMap) -> Response {
    call(&st, &headers, &ci, Scope::Admin, |_| ApiRequest::Sources, None).await
}

#[derive(Deserialize)]
struct SourceBody {
    url: String,
}

async fn set_source(
    State(st): State<ApiState>,
    ci: Ci,
    headers: HeaderMap,
    Path(channel): Path<String>,
    body: Result<Json<SourceBody>, JsonRejection>,
) -> Response {
    // (the caller first: a refused one learns nothing of the body, and is counted)
    let c = match admit(&headers, &ci, Scope::Admin) {
        Ok(c) => c,
        Err(d) => return d.into_response(),
    };
    let Ok(Json(body)) = body else { return json_error(StatusCode::BAD_REQUEST, "a body {\"url\": \"edi+tcp://host:port\"} is needed") };
    finish(&st, ApiRequest::SetSource { channel, url: body.url, who: c.who }, None).await
}

async fn remove_source(State(st): State<ApiState>, ci: Ci, headers: HeaderMap, Path(channel): Path<String>) -> Response {
    call(&st, &headers, &ci, Scope::Admin, |c| ApiRequest::RemoveSource { channel, who: c.who.clone() }, None).await
}

#[derive(Deserialize)]
struct TuneBody {
    #[serde(default)]
    channel: Option<String>,
    /// hex text ("4C7E") or a number
    #[serde(default)]
    sid: Option<Value>,
}

async fn tune(State(st): State<ApiState>, ci: Ci, headers: HeaderMap, body: Result<Json<TuneBody>, JsonRejection>) -> Response {
    let c = match admit(&headers, &ci, Scope::Tune) {
        Ok(c) => c,
        Err(d) => return d.into_response(),
    };
    let Ok(Json(body)) = body else {
        return json_error(StatusCode::BAD_REQUEST, "a body {\"channel\": \"11D\", \"sid\": \"4C7E\"} is needed");
    };
    let sid = match &body.sid {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => match sid(s) {
            Some(v) => Some(v),
            None => return json_error(StatusCode::BAD_REQUEST, "an SId in hex, e.g. \"4C7E\""),
        },
        Some(Value::Number(n)) => match n.as_u64().and_then(|v| u32::try_from(v).ok()) {
            Some(v) => Some(v),
            None => return json_error(StatusCode::BAD_REQUEST, "an SId in hex, e.g. \"4C7E\""),
        },
        Some(_) => return json_error(StatusCode::BAD_REQUEST, "an SId in hex, e.g. \"4C7E\""),
    };
    let admin = c.scope == Scope::Admin;
    finish(&st, ApiRequest::Tune { channel: body.channel, sid, who: c.who, admin }, None).await
}

/// The settings a monitoring program needs (the `settings` of /status), changed:
/// `{"monitorAll": true, "backgroundPad": true, "tunerLocked": true,
/// "idleScan": false, "streams": {"enabled": true, "max": 20}}`, any of them.
/// Level: admin. Nothing else of the settings can be changed this way.
async fn settings(State(st): State<ApiState>, ci: Ci, headers: HeaderMap, body: Result<Json<Value>, JsonRejection>) -> Response {
    let c = match admit(&headers, &ci, Scope::Admin) {
        Ok(c) => c,
        Err(d) => return d.into_response(),
    };
    let Ok(Json(Value::Object(body))) = body else {
        return json_error(StatusCode::BAD_REQUEST, "a JSON object of settings is needed, e.g. {\"monitorAll\": true}");
    };
    const KNOWN: [&str; 5] = ["monitorAll", "backgroundPad", "tunerLocked", "idleScan", "streams"];
    if let Some(k) = body.keys().find(|k| !KNOWN.contains(&k.as_str())) {
        return json_error(StatusCode::BAD_REQUEST, &format!("{k}: not one of {}", KNOWN.join(", ")));
    }
    let bools = ["monitorAll", "backgroundPad", "tunerLocked", "idleScan"];
    if bools.iter().any(|k| body.get(*k).is_some_and(|v| !v.is_boolean())) {
        return json_error(StatusCode::BAD_REQUEST, "monitorAll, backgroundPad, tunerLocked, idleScan: true or false");
    }
    if let Some(v) = body.get("streams") {
        let ok = v.as_object().is_some_and(|o| {
            o.keys().all(|k| k == "enabled" || k == "max")
                && o.get("enabled").is_none_or(|x| x.is_boolean())
                && o.get("max").is_none_or(|x| x.as_u64().is_some_and(|n| (1..=32).contains(&n)))
        });
        if !ok {
            return json_error(StatusCode::BAD_REQUEST, "streams: {\"enabled\": true, \"max\": 1..32}");
        }
    }
    finish(&st, ApiRequest::Settings { patch: Value::Object(body), who: c.who }, None).await
}

#[derive(Deserialize)]
struct ScanBody {
    action: String,
    /// What the scan is to do (radio/scan.rs ScanPlan::asked).
    #[serde(flatten)]
    plan: serde_json::Map<String, Value>,
}

/// What is wrong with the choices for a scan: nothing is guessed for a program.
fn scan_choices(plan: &serde_json::Map<String, Value>) -> Result<(), &'static str> {
    let one_of = |key: &str, names: &[&str]| plan.get(key).is_none_or(|v| v.as_str().is_some_and(|s| names.contains(&s)));
    if !one_of("mode", &["fast", "normal", "precise"]) {
        return Err("mode: fast, normal or precise");
    }
    if !one_of("order", &["band", "random"]) {
        return Err("order: band or random");
    }
    if plan.get("passes").is_some_and(|v| v.as_u64().is_none()) {
        return Err("passes: a number, 0 to go on until it is stopped");
    }
    let known = |v: &Value| v.as_str().and_then(magicdab_dab::consts::canonical_channel).is_some();
    if plan.get("channels").is_some_and(|v| !v.as_array().is_some_and(|a| !a.is_empty() && a.iter().all(known))) {
        return Err("channels: a list of channels like 5A");
    }
    Ok(())
}

async fn scan(State(st): State<ApiState>, ci: Ci, headers: HeaderMap, body: Result<Json<ScanBody>, JsonRejection>) -> Response {
    let c = match admit(&headers, &ci, Scope::Tune) {
        Ok(c) => c,
        Err(d) => return d.into_response(),
    };
    let start = match body.as_ref().ok().map(|b| b.0.action.as_str()) {
        Some("start") => true,
        Some("stop") => false,
        _ => return json_error(StatusCode::BAD_REQUEST, "a body {\"action\": \"start\"} or {\"action\": \"stop\"} is needed"),
    };
    let plan = body.map(|b| b.0.plan).unwrap_or_default();
    if let Err(e) = scan_choices(&plan) {
        return json_error(StatusCode::BAD_REQUEST, e);
    }
    let admin = c.scope == Scope::Admin;
    finish(&st, ApiRequest::Scan { start, plan: Value::Object(plan), who: c.who, admin }, None).await
}

/// The description for Swagger UI and other tools, with this version.
async fn openapi() -> Response {
    let spec = include_str!("openapi.json").replace("\"version\": \"0\"", &format!("\"version\": \"{}\"", crate::radio::VERSION));
    ([(header::CONTENT_TYPE, "application/json")], spec).into_response()
}

/// The routes under /api/v1.
pub fn router(radio: crossbeam_channel::Sender<Command>) -> Router {
    Router::new()
        .route("/openapi.json", get(openapi))
        // (relative: the page may be under a path of a proxy, embed.rs)
        .route("/docs", get(|| async { Redirect::to("../../api-docs.html") }))
        .route("/status", get(status))
        .route("/channels", get(channels))
        .route("/sources", get(sources))
        .route("/sources/{channel}", put(set_source).delete(remove_source))
        .route("/ensemble", get(ensemble))
        .route("/services", get(services))
        .route("/services/{sid}", get(service))
        .route("/services/{sid}/slide", get(slide))
        .route("/services/{sid}/raw", get(raw))
        .route("/services/{sid}/logo", get(logo))
        .route("/signal", get(signal))
        .route("/tii", get(tii))
        .route("/data", get(data))
        .route("/monitor", get(monitor))
        .route("/metrics", get(metrics))
        .route("/tune", post(tune))
        .route("/scan", post(scan))
        .route("/settings", axum::routing::patch(settings))
        .fallback(|| async { json_error(StatusCode::NOT_FOUND, "no such endpoint (see /api/v1/openapi.json)") })
        .with_state(ApiState { radio })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scan_is_started_only_with_choices_that_exist() {
        let of = |v: Value| scan_choices(v.as_object().unwrap());
        assert!(of(serde_json::json!({})).is_ok());
        assert!(of(serde_json::json!({"mode": "fast", "order": "random", "passes": 0, "channels": ["5a", "12D"]})).is_ok());
        for bad in [
            serde_json::json!({"mode": "auto"}),
            serde_json::json!({"mode": 1}),
            serde_json::json!({"order": "up"}),
            serde_json::json!({"passes": -1}),
            serde_json::json!({"channels": []}),
            serde_json::json!({"channels": ["5A", "99Z"]}),
            serde_json::json!({"channels": "5A"}),
        ] {
            assert!(of(bad.clone()).is_err(), "{bad}");
        }
    }

    #[test]
    fn sids_are_hex() {
        assert_eq!(sid("4C7E"), Some(0x4C7E));
        assert_eq!(sid("0x4c7e"), Some(0x4C7E));
        assert_eq!(sid("E1C2D3F4"), Some(0xE1C2D3F4));
        assert_eq!(sid(""), None);
        assert_eq!(sid("123456789"), None);
        assert_eq!(sid("zz"), None);
    }

    #[test]
    fn reading_without_a_token_when_the_settings_open_it() {
        let h = HeaderMap::new();
        assert!(matches!(allow(&h, "192.0.2.1", Scope::Read), Err(Denied::NoToken)));
        set_public_read(true);
        assert!(allow(&h, "192.0.2.1", Scope::Read).is_ok());
        assert!(matches!(allow(&h, "192.0.2.1", Scope::Tune), Err(Denied::NoToken)));
        assert!(matches!(allow(&h, "192.0.2.1", Scope::Admin), Err(Denied::NoToken)));
        set_public_read(false);
        assert!(matches!(allow(&h, "192.0.2.1", Scope::Read), Err(Denied::NoToken)));
    }

    #[test]
    fn a_burst_then_ten_a_second() {
        let key = "test budget";
        let ok = (0..30).filter(|_| spend(key)).count();
        assert_eq!(ok, BURST as usize);
        std::thread::sleep(Duration::from_millis(250));
        // (a quarter of a second: two or three more)
        let more = (0..10).filter(|_| spend(key)).count();
        assert!((2..=3).contains(&more), "{more}");
    }

    #[test]
    fn levels_are_ordered() {
        assert!(Scope::Admin > Scope::Tune && Scope::Tune > Scope::Read);
        assert_eq!(serde_json::to_value(Scope::Tune).unwrap(), json!("tune"));
    }

    #[test]
    fn metrics_in_prometheus_text() {
        let v = json!({"monitorAll": true, "multiplexes": [{
            "channel": "5D", "receiver": "main", "source": "tuner", "connected": true,
            "ensemble": {"label": "Test \"Mux\""},
            "signal": {"synced": true, "snr": 12.5, "mer": 11.8, "fibErrorRate": 0.0, "interference": false, "cochannel": ["1A2B", "1A2C"]},
            "services": [{"sid": "4C7E", "label": "Radio A ", "audio": {"momentary": -23.1, "silentSeconds": 0}, "errors": null}],
        }]});
        let t = prometheus(&v);
        assert!(t.contains("magicdab_up 1\n"));
        assert!(t.contains("# TYPE magicdab_snr_db gauge\nmagicdab_snr_db{channel=\"5D\",receiver=\"main\",source=\"tuner\",ensemble=\"Test \\\"Mux\\\"\"} 12.5\n"));
        assert!(t.contains("magicdab_mer_db{channel=\"5D\",receiver=\"main\",source=\"tuner\",ensemble=\"Test \\\"Mux\\\"\"} 11.8\n"));
        assert!(
            t.contains("magicdab_second_multiplex{channel=\"5D\",receiver=\"main\",source=\"tuner\",ensemble=\"Test \\\"Mux\\\"\"} 1\n")
        );
        assert!(t.contains("sid=\"4C7E\",service=\"Radio A\"} -23.1\n"));
        assert!(t.contains("magicdab_silent_seconds{"));
        // (unknown values: no line)
        assert!(!t.contains("magicdab_au_error_percent{"));
    }

    #[test]
    fn the_spec_is_json() {
        let v: Value = serde_json::from_str(include_str!("openapi.json")).unwrap();
        assert_eq!(v["openapi"].as_str().map(|s| &s[..2]), Some("3."));
        assert_eq!(v["info"]["version"], json!("0"));
    }
}
