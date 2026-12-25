//! Persistent settings.

use crate::sysstats::too_slow_for_every_station;
use magicdab_dab::consts::{canonical_channel, is_cable, is_virtual, BAND_III, CABLE, VIRTUAL};
use magicdab_dab::tii::TiiMode;
use magicdab_sdr::{DeviceConfig, GainMode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Location {
    pub lat: f64,
    pub lon: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct IdleScan {
    pub enabled: bool,
    /// Minutes without anyone listening before a scan starts.
    pub idle_minutes: u32,
    /// Minutes between scans while nobody listens; 0: one after another.
    pub interval_minutes: u32,
}

impl Default for IdleScan {
    fn default() -> Self {
        // (the band in a loop while the tuner is free: DX openings are caught)
        IdleScan { enabled: true, idle_minutes: 5, interval_minutes: 0 }
    }
}

/// Icecast style streams of the stations (icy.rs): /stream/<SId>, Ogg Opus.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct StreamSettings {
    pub enabled: bool,
    /// Stations streamed at once (each one decoded and encoded).
    pub max: u32,
    /// kbps
    pub bitrate: u32,
}

impl Default for StreamSettings {
    fn default() -> Self {
        StreamSettings { enabled: false, max: 2, bitrate: 128 }
    }
}

/// "Are you still listening?": a listener who did nothing for a while is
/// asked and, without an answer, disconnected (radio/presence.rs).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct IdleCheck {
    pub enabled: bool,
    /// Minutes without an action of the listener before the question.
    pub idle_minutes: u32,
    /// Seconds to answer it.
    pub answer_seconds: u32,
}

impl Default for IdleCheck {
    fn default() -> Self {
        IdleCheck { enabled: false, idle_minutes: 60, answer_seconds: 60 }
    }
}

/// Recordings of multiplexes heard on a channel for the first time (DX), as
/// ETI files in data/dxrec (dxrec.rs).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct DxRecordConfig {
    /// Off unless the admin switches it on: a minute is about 15 MB.
    pub enabled: bool,
    /// Longest recording.
    pub minutes: u32,
    /// The folder is kept under this; the oldest recordings go first.
    pub max_mb: u32,
    /// A scan also records every multiplex from farther than `far_km` (its
    /// nearest transmitter heard, radio/dxrec.rs); on unless switched off,
    /// also on installations from before it, but not in the Android app (the
    /// phone's storage).
    pub far: bool,
    pub far_km: u32,
}

impl Default for DxRecordConfig {
    fn default() -> Self {
        DxRecordConfig { enabled: false, minutes: 1, max_mb: 2048, far: !cfg!(target_os = "android"), far_km: 200 }
    }
}

/// A multiplex (ECC and EId, "E23ABC") or a service (SId, "1234") left out of
/// the change log, with its name as it was muted.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Muted {
    pub id: String,
    #[serde(default)]
    pub name: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NotifyMute {
    pub ensembles: Vec<Muted>,
    pub services: Vec<Muted>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub station_name: String,
    /// Server description (markdown), shown in the UI, link previews and /static_data.
    pub description: String,
    pub device: DeviceConfig,
    pub gain: GainMode,
    pub ppm: i32,
    /// Hash of the admin password (hash_password).
    pub admin_password_hash: Option<String>,
    /// When locked only the admin may change the multiplex.
    pub tuner_locked: bool,
    /// A receiver kept on one channel and on one station (hex SId), e.g. one
    /// whose stream another multiplex takes: set in the interface, or by
    /// --channel / --service.
    pub lock_channel: Option<String>,
    pub lock_service: Option<String>,
    /// The --channel / --service last applied ("12C/4A91"): a start with
    /// other ones applies those, with the same ones the settings stay as the
    /// admin left them.
    pub locks_from_args: Option<String>,
    /// Anyone may listen. Off (a private server): a visitor gives the admin
    /// or the tuning password first and gets nothing before (radio/gate.rs);
    /// the server is not listed on the public map.
    pub public_server: bool,
    /// Listeners who do nothing for a while are asked whether they still listen.
    pub idle_check: IdleCheck,
    pub location: Option<Location>,
    pub last_channel: Option<String>,
    pub last_service: Option<u32>,
    /// The station last chosen on each channel: it plays again when the
    /// receiver is tuned there by its channel (radio.rs `pick_after_tune`).
    pub channel_services: std::collections::BTreeMap<String, u32>,
    pub idle_scan: IdleScan,
    pub opus_bitrate: u32,
    pub tii_mode: TiiMode,
    pub tii_log: bool,
    pub scan_channels: Vec<String>,
    /// The cable channels (16A to 17D, consts::CABLE) too: tuned, scanned and
    /// listed in the interface; never on the server map (not over the air).
    pub cable_channels: bool,
    /// The station heard is followed to another multiplex when its own goes
    /// (muxfollow.rs, radio/follow.rs): for a receiver on the road. On in the
    /// Android app, off elsewhere (a DX listener on a weak multiplex keeps it).
    pub mux_follow: bool,
    /// The follower asks the server map where the station is near here
    /// (followhints.rs: the place rounded to about 10 km goes out); off by default.
    pub follow_map: bool,
    /// Maximum number of simultaneously decoded services (CPU protection).
    pub max_services: usize,
    /// Jitter buffer of ETI / EDI streams (ms; 0: none), as ODR-DabMod's
    /// delay: frames reach the receiver evenly however TCP brings them.
    pub eti_delay_ms: u32,
    /// Decode SPI (logos, service information) from the ensemble.
    pub spi: bool,
    /// Use the internet (RadioDNS) for logos and service information.
    pub internet: bool,
    /// Follow RadioVIS (slideshow over IP via RadioDNS) of the selected services.
    pub radio_vis: bool,
    /// RadioDNS only for the stations listened to, not for every station of
    /// the multiplex (mobile data): on in a new Android app (Settings::android);
    /// off elsewhere and where settings of an older version lack it.
    #[serde(default)]
    pub radiodns_playing_only: bool,
    /// The transmitter base of TII (Settings > TII): the MagicDAB list
    /// (txremote.rs) next to the admin's CSV, and which wins.
    pub txdb: TxdbConfig,
    /// Decode DLS and slideshow of all services in the background.
    pub background_pad: bool,
    /// The more sensitive demodulation (magicdab_dab::ofdm::set_sensitive):
    /// about 0.3 to 0.5 dB on weak signals, a fifth more work. Off by default.
    pub sensitive_demod: bool,
    /// An RTL-SDR that sends no samples even after being opened again is
    /// reset on USB, as if unplugged (Linux; InputDevice::reset_usb).
    pub usb_reset: bool,
    /// The computer was checked for background_pad (Store::load): too slow
    /// for it, it was turned off once; the admin may turn it on again.
    #[serde(default)]
    pub background_pad_checked: bool,
    /// Monitoring (monitor.rs): the sound of every station of the main
    /// receiver and of every multiplex mapped to a stream decoded and
    /// measured (loudness, silence, errors) for /api/v1/monitor.
    pub monitor_all: bool,
    /// Where the receiver's position comes from (gps.rs): its fixes set `location`.
    pub gps: crate::gps::GpsConfig,
    /// Around a place, others see no position or a made-up one (gps.rs).
    pub dead_zone: crate::gps::DeadZone,
    /// The REST API's reading (state, stations, monitoring) without a token
    /// (api.rs); tuning and the sources still need one.
    pub api_public_read: bool,
    /// Set since the tuner's filter is 1.6 MHz by default (0.3.52): an older
    /// settings file without it has a wide filter narrowed once (Store::load).
    #[serde(default)]
    pub filter_narrow_default: bool,
    /// Discord webhooks for ensemble change notifications, each with the
    /// language of its messages (e.g. one's own channel and one shared with
    /// others; at most changes::MAX_WEBHOOKS).
    pub discord_webhooks: Vec<Webhook>,
    /// The one webhook of a version before 0.3.56 and its language: the
    /// first of discord_webhooks (Store::load), never written again.
    #[serde(skip_serializing)]
    pub discord_webhook: String,
    #[serde(skip_serializing)]
    pub discord_lang: Option<String>,
    /// Telegram chats that get the same (at most telegram::MAX_CHATS).
    pub telegram_chats: Vec<TelegramChat>,
    /// Channels fed by ETI / EDI streams instead of the tuner.
    pub channel_maps: Vec<ChannelMap>,
    /// Listeners choose their own multiplex among the mapped channels: a
    /// receiver of its own (side slot) instead of moving the main one.
    pub listener_multiplex: bool,
    /// Side slots at once (recordings: at most two of them).
    pub listener_multiplex_limit: usize,
    /// Public tunnel (frp).
    pub tunnel: crate::tunnel::TunnelConfig,
    /// FM tuner (FM-DX-Tuner, e.g. the TEF668x headless USB tuner).
    pub fm: FmConfig,
    /// DAB/FM linking of the service heard.
    pub linking: LinkingConfig,
    /// Stations as Icecast style streams.
    pub streams: StreamSettings,
    /// Address of the update manifest (latest.json); empty: the one built in.
    pub update_url: String,
    /// Install updates by themselves when no one is listening.
    pub update_auto: bool,
    /// Open the web interface in the browser when the program starts (Windows).
    pub open_browser: bool,
    /// The port this installation listens on without --listen (default_port);
    /// 0 until the first start sets it.
    pub listen_port: u16,
    /// Keep search engines out: noindex/nofollow, robots.txt, crawlers refused.
    pub no_index: bool,
    /// Chat of the listeners (/chat, compatible with FM-DX-Webserver).
    pub chat_enabled: bool,
    /// Where the source code of this (possibly modified) version is (AGPL
    /// section 13: users over the network get it); empty: the built-in one.
    pub source_url: String,
    /// Multiplexes and services the change log does not report (Changes view).
    pub notify_mute: NotifyMute,
    /// ETI recordings of multiplexes heard for the first time (DX).
    pub dx_record: DxRecordConfig,
    /// Bans, refused networks, the tuning password and the channels of the listeners.
    pub access: AccessConfig,
    /// Listing on the public map of MagicDAB servers (off by default).
    pub server_map: crate::servermap::MapConfig,
    /// Picture behind the interface of every listener: an http(s) address, or
    /// one uploaded by the admin (`/background/<hash>.<ext>`, background.rs);
    /// empty: none.
    pub background_image: String,
    /// The first-run wizard has been neither finished nor skipped: only a new
    /// installation (no settings file) starts with it.
    pub setup_pending: bool,
}

/// A banned address or network.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Ban {
    /// Address or network (CIDR): 203.0.113.7, 2001:db8::/48.
    pub address: String,
    /// Why (for the admin; the banned client is not told).
    pub reason: String,
    /// Unix time of the ban.
    pub since: i64,
    /// Unix time it ends; none: until lifted.
    pub until: Option<i64>,
    /// Banned by the server itself (a flood of commands or chat messages).
    pub auto: bool,
}

impl Ban {
    pub fn active(&self, now: i64) -> bool {
        self.until.is_none_or(|u| now < u)
    }
}

/// Who may use the receiver, and what listeners may tune to.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct AccessConfig {
    pub bans: Vec<Ban>,
    /// Refuse Tor exit nodes.
    pub block_tor: bool,
    /// Refuse the addresses of these autonomous systems.
    pub blocked_asns: Vec<u32>,
    /// Hours of the automatic ban of a flooding client (0: none).
    pub auto_ban_hours: u32,
    /// Channels listeners may tune to (empty: all); the admin is not limited.
    pub allowed_channels: Vec<String>,
    /// Hash of the password with which listeners may tune while the tuner is
    /// locked (without becoming admin).
    pub tune_password_hash: Option<String>,
    /// A reverse proxy in this network (another computer, another container)
    /// stands in front of the program: the address it forwards is the
    /// listener's (access.rs: is_proxy). Off for a new installation; on for
    /// one from before the setting, where it always was so (Store::load).
    pub trust_local_proxies: bool,
    /// Every listener sees how many listen to each station (counts only, no
    /// one named; radio/listening.rs).
    pub show_station_listeners: bool,
}

impl Default for AccessConfig {
    fn default() -> Self {
        AccessConfig {
            bans: Vec::new(),
            block_tor: false,
            blocked_asns: Vec::new(),
            auto_ban_hours: 24,
            allowed_channels: Vec::new(),
            tune_password_hash: None,
            trust_local_proxies: false,
            show_station_listeners: true,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct LinkingConfig {
    pub enabled: bool,
    pub mode: crate::linking::Mode,
    /// Longest delay between FM and DAB the FM buffer absorbs (ms).
    pub max_delay_ms: u32,
    /// FM brought to the loudness of DAB (off: as the tuner gives it).
    pub match_level: bool,
}

impl Default for LinkingConfig {
    fn default() -> Self {
        LinkingConfig { enabled: true, mode: Default::default(), max_delay_ms: 5000, match_level: true }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct FmConfig {
    pub enabled: bool,
    /// Serial port ("" finds the tuner).
    pub port: String,
    /// ALSA capture device of the tuner's audio ("" = the tuner's USB audio).
    pub audio: String,
    /// Last frequency (kHz).
    pub khz: u32,
    /// Antennas on the tuner's antenna switch (1-4).
    pub antennas: u8,
    /// Last antenna.
    pub antenna: u8,
    /// Set since the tuner is off by default (0.3.23): an older settings file
    /// without it gets the tuner turned off once (Store::load).
    #[serde(default)]
    pub off_by_default: bool,
}

impl Default for FmConfig {
    fn default() -> Self {
        // (off until the admin turns it on: it would look for the tuner on every serial port)
        FmConfig { enabled: false, port: String::new(), audio: String::new(), khz: 0, antennas: 1, antenna: 0, off_by_default: true }
    }
}

/// A Discord webhook of the change notifications (changes.rs).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Webhook {
    /// https://discord.com/api/webhooks/... (changes::webhook_ok)
    pub url: String,
    /// The language of its messages (changes::LANGS: "pl", "en", "de"…); none:
    /// English (the interface sets its own with a new webhook).
    pub lang: Option<String>,
}

/// A Telegram chat of the change notifications (telegram.rs).
#[derive(Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct TelegramChat {
    /// The bot that writes to it (telegram::token_ok): a secret, as a password.
    pub token: String,
    /// Its number, or the @name of a public one (telegram::chat_ok).
    pub chat: String,
    /// The language of its messages, as of a webhook.
    pub lang: Option<String>,
}

/// (printed without the token)
impl std::fmt::Debug for TelegramChat {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "TelegramChat({}, {:?})", self.chat, self.lang)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ChannelMap {
    pub channel: String,
    /// edi+tcp://host:port or eti+tcp://host:port, or file:///path/recording.uff
    /// (raw IQ, played in a loop as the tuner of this channel)
    pub url: String,
}

impl ChannelMap {
    /// Path of a raw IQ recording mapped to the channel.
    pub fn file(&self) -> Option<&str> {
        let p = self.url.strip_prefix("file://").or_else(|| self.url.strip_prefix("file:"))?;
        (!p.is_empty()).then_some(p)
    }
}

/// The channel maps as the interface or the API sends them: known channels with
/// an address. A file goes when `recording` does not take it, or on a virtual
/// channel (a recording plays as the tuner of its channel); true when one did.
pub fn channel_maps_from(maps: Vec<ChannelMap>, recording: impl Fn(&str) -> bool) -> (Vec<ChannelMap>, bool) {
    let mut maps: Vec<ChannelMap> = maps
        .into_iter()
        .filter_map(|m| Some(ChannelMap { channel: canonical_channel(&m.channel)?.into(), url: m.url.trim().into() }))
        .filter(|m| !m.url.is_empty())
        .collect();
    let n = maps.len();
    maps.retain(|m| m.file().is_none_or(|path| !is_virtual(&m.channel) && recording(path)));
    let refused = maps.len() != n;
    (maps, refused)
}

/// The transmitter base of TII: the MagicDAB list, asked of the server map for
/// the codes heard (txremote.rs), next to the admin's CSV (txdb.rs).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct TxdbConfig {
    /// Ask the server map for the transmitters of the TII codes heard. On by
    /// default on a new installation, off where settings of an older version
    /// lack it (Store::txdb_as_before).
    pub magicdab: bool,
    /// Which list wins where both know a code (the MagicDAB list by default).
    pub prefer: TxdbPrefer,
}

impl Default for TxdbConfig {
    fn default() -> Self {
        TxdbConfig { magicdab: true, prefer: TxdbPrefer::Magicdab }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum TxdbPrefer {
    /// The admin's CSV.
    Csv,
    /// The MagicDAB list (the default: its sources are checked, the CSV is whatever was imported).
    #[default]
    Magicdab,
}

impl Default for Settings {
    fn default() -> Self {
        let s = Settings {
            station_name: "MagicDAB".into(),
            description: String::new(),
            device: DeviceConfig::default(),
            gain: GainMode::Software,
            ppm: 0,
            admin_password_hash: None,
            // (everyone may change the multiplex until the admin locks it)
            tuner_locked: false,
            lock_channel: None,
            lock_service: None,
            locks_from_args: None,
            public_server: true,
            idle_check: IdleCheck::default(),
            location: None,
            last_channel: None,
            last_service: None,
            channel_services: Default::default(),
            idle_scan: IdleScan::default(),
            opus_bitrate: 192_000,
            tii_mode: TiiMode::Sensitive,
            tii_log: false,
            scan_channels: BAND_III.iter().map(|(n, _)| n.to_string()).collect(),
            cable_channels: false,
            mux_follow: false,
            follow_map: false,
            max_services: 8,
            eti_delay_ms: 1000,
            spi: true,
            internet: true,
            radio_vis: true,
            radiodns_playing_only: false,
            txdb: TxdbConfig::default(),
            background_pad: true,
            sensitive_demod: false,
            usb_reset: true,
            background_pad_checked: false,
            monitor_all: false,
            api_public_read: false,
            gps: Default::default(),
            dead_zone: Default::default(),
            filter_narrow_default: true,
            discord_webhooks: Vec::new(),
            discord_webhook: String::new(),
            discord_lang: None,
            telegram_chats: Vec::new(),
            channel_maps: Vec::new(),
            listener_multiplex: true,
            listener_multiplex_limit: 4,
            tunnel: Default::default(),
            fm: Default::default(),
            linking: Default::default(),
            streams: Default::default(),
            // packages may come with their address built in
            update_url: String::new(),
            update_auto: false,
            open_browser: true,
            listen_port: 0,
            no_index: false,
            chat_enabled: true,
            source_url: String::new(),
            notify_mute: NotifyMute::default(),
            dx_record: DxRecordConfig::default(),
            access: Default::default(),
            server_map: Default::default(),
            background_image: String::new(),
            // (settings of older versions lack the field: no wizard for them)
            setup_pending: false,
        };
        if cfg!(target_os = "android") {
            return Settings::android(s);
        }
        s
    }
}

impl Settings {
    /// The Android app: one listener on a phone with a battery, DAB only.
    /// Scans while idle and the DLS and slides of every station (the whole
    /// multiplex decoded) cost battery, the chat has no one to talk to, DX
    /// recordings take the phone's storage (DxRecordConfig::default; all can
    /// be switched on in the settings), RadioDNS for every station of the
    /// multiplex takes mobile data (the stations listened to only), there is
    /// no FM tuner.
    fn android(s: Settings) -> Settings {
        let mut s = Settings {
            idle_scan: IdleScan { enabled: false, ..s.idle_scan },
            background_pad: false,
            radiodns_playing_only: true,
            mux_follow: true,
            ..s
        };
        s.phone_only(true);
        s
    }

    /// The Android app (`phone`): a receiver of its own for the one person
    /// holding the phone, with the RTL-SDR stick on its USB and the interface
    /// only on the phone itself. Nothing is made public (no tunnel, no listing
    /// on the map of servers, no chat), there is no other input (no rtl_tcp,
    /// ETI/EDI streams or FM tuner) and no first-run wizard. Applied to the
    /// settings as loaded and to every change of them; true when it changed
    /// something.
    pub fn phone_only(&mut self, phone: bool) -> bool {
        if !phone {
            return false;
        }
        let before = serde_json::to_value(&*self).ok();
        // (a test build of the app may use an rtl_tcp server: the emulator,
        // Android Auto's test head unit; ServerProcess.kt, files/rtltcp)
        let test_rtltcp = std::env::var_os("MAGICDAB_TEST_RTLTCP").is_some() && matches!(self.device, DeviceConfig::RtlTcp { .. });
        if !matches!(self.device, DeviceConfig::RtlSdr { .. }) && !test_rtltcp {
            self.device = DeviceConfig::default();
        }
        // (the tunnel and the server map stay: a receiver on the road, its
        // position from the phone's GPS; frpc comes with the app)
        self.chat_enabled = false;
        self.channel_maps.clear();
        // (no serial port or gpsd on a phone)
        if matches!(self.gps.source, crate::gps::GpsSource::Serial | crate::gps::GpsSource::Gpsd) {
            self.gps.source = crate::gps::GpsSource::Phone;
        }
        self.listener_multiplex = false;
        self.fm.enabled = false;
        self.linking.enabled = false;
        self.update_auto = false;
        self.setup_pending = false;
        serde_json::to_value(&*self).ok() != before
    }

    /// Whether the receiver may go to a channel: to a cable one when they are
    /// on, to a virtual one while a stream is mapped to it.
    pub fn has_channel(&self, channel: &str) -> bool {
        let Some(c) = canonical_channel(channel) else { return false };
        if is_virtual(c) {
            let stream = |m: &ChannelMap| crate::etiinput::Source::parse(&m.url).is_some();
            return self.channel_maps.iter().any(|m| m.channel.eq_ignore_ascii_case(c) && stream(m));
        }
        self.cable_channels || !is_cable(c)
    }

    /// The channels to choose from, in their order, with the frequency (kHz;
    /// none: a virtual one).
    pub fn channels(&self) -> Vec<(&'static str, Option<u32>)> {
        let band = BAND_III.iter().chain(CABLE).map(|&(n, f)| (n, Some(f)));
        band.chain(VIRTUAL.iter().map(|&n| (n, None))).filter(|(n, _)| self.has_channel(n)).collect()
    }

    /// The position others may see (listeners, the server map, reports):
    /// none or a made-up one inside the dead zone (gps.rs).
    pub fn public_location(&self) -> Option<Location> {
        self.dead_zone.public(self.location.as_ref())
    }

    /// Inside another program (embed.rs, `MAGICDAB_EMBEDDED`): that program
    /// sets it up, shows it and updates it, so no setup wizard, server map,
    /// chat, tunnel or updates of its own. Whether something changed.
    pub fn embedded(&mut self, embedded: bool) -> bool {
        if !embedded {
            return false;
        }
        let before = serde_json::to_value(&*self).ok();
        self.tunnel.enabled = false;
        self.server_map.enabled = false;
        self.follow_map = false;
        self.chat_enabled = false;
        self.update_auto = false;
        self.setup_pending = false;
        serde_json::to_value(&*self).ok() != before
    }
}

/// A background picture address as given in the settings: http(s), or a
/// picture uploaded to this server (`/background/<hash>.<ext>`), and nothing
/// that could end the CSS `url("…")` it is put in. `Some("")` clears it.
pub fn background_url(v: &str) -> Option<String> {
    let v = v.trim();
    if v.is_empty() {
        return Some(String::new());
    }
    if let Some(name) = v.strip_prefix(crate::background::URL_PREFIX) {
        return crate::background::is_file_name(name).then(|| v.to_string());
    }
    let lower = v.to_ascii_lowercase();
    let rest = lower.strip_prefix("https://").or_else(|| lower.strip_prefix("http://"))?;
    let host_ok = rest.split(['/', '?', '#']).next().is_some_and(|h| !h.is_empty() && !h.starts_with(':'));
    let chars_ok = v.chars().all(|c| !c.is_whitespace() && !c.is_control() && !matches!(c, '"' | '\'' | '\\' | '<' | '>' | '`'));
    (host_ok && chars_ok && v.len() <= 2048).then(|| v.to_string())
}

/// A file the interface may make the receiver's input (Settings > Receiver:
/// a raw IQ recording as the tuner, or mapped to a channel): a file that is
/// one by its name. Its samples can be recorded and downloaded again, so any
/// other file (the settings with their tokens, a key of the user) is not
/// taken; nor is a link leading to one.
pub fn recording_path_ok(path: &str) -> bool {
    const KINDS: [&str; 7] = ["uff", "raw", "iq", "s16", "cu8", "cs16", "bin"];
    let Ok(real) = std::fs::canonicalize(path) else { return false };
    let kind = real.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase());
    real.is_file() && kind.is_some_and(|k| KINDS.contains(&k.as_str()))
}

/// The serial port of the FM tuner as the interface may set it: a serial
/// device, not any file (the tuner's commands are written to it). Empty: found
/// by the program.
pub fn serial_port_ok(port: &str) -> bool {
    if port.is_empty() {
        return true;
    }
    if cfg!(windows) {
        let name = port.strip_prefix(r"\\.\").unwrap_or(port);
        return name.strip_prefix("COM").is_some_and(|n| !n.is_empty() && n.len() <= 3 && n.bytes().all(|b| b.is_ascii_digit()));
    }
    let path = Path::new(port);
    if !path.starts_with("/dev") || path.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        // (not plugged in now: nothing to open; else a character device, where a link leads too)
        std::fs::metadata(path).map_or(true, |m| m.file_type().is_char_device())
    }
    #[cfg(not(unix))]
    true
}

/// The sound device of the FM tuner as the interface may set it. ALSA takes
/// more than a device for a name (`tee:` and `file:` write what is captured
/// into a file): a hardware device only. Empty: the tuner's own.
pub fn capture_name_ok(name: &str) -> bool {
    if cfg!(windows) || name.is_empty() {
        return true;
    }
    (name.starts_with("hw:") || name.starts_with("plughw:"))
        && name.len() <= 80
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'=' | b',' | b'_' | b'-' | b'.'))
}

/// The shortest password the settings take.
pub const PASSWORD_MIN: usize = 8;
/// The longest one, in bytes of UTF-8: bcrypt takes no more than 72 with
/// the 0 at the end, and a longer one is refused, not cut.
pub const PASSWORD_MAX_BYTES: usize = 71;

/// Cost of bcrypt for a password (2^12 rounds): whoever gets the settings
/// file (a backup, a copy) must not find a short password in minutes. About
/// 0.2 s on a PC, more on a small ARM board, so passwords are checked off the
/// radio thread (radio/login.rs).
const BCRYPT_COST: u32 = 12;
/// A file must not ask for more (a check would take the processor for long).
const BCRYPT_COST_MAX: u32 = 15;
/// PBKDF2-HMAC-SHA256 of earlier versions, still checked.
const PBKDF2_ROUNDS_MAX: u32 = 5_000_000;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if text.len() % 2 != 0 || !text.is_ascii() {
        return None;
    }
    (0..text.len() / 2).map(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok()).collect()
}

/// `a` equal to `b`, in a time that tells nothing of where they differ.
pub fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

/// The bcrypt hash of a password ("$2b$12$..."); `None` for one longer than
/// PASSWORD_MAX_BYTES.
pub fn hash_password(password: &str) -> Option<String> {
    bcrypt::non_truncating_hash(password, BCRYPT_COST).ok()
}

/// The hash of a password from the settings, or why they do not take it
/// ("password_short", "password_long": notices the page knows).
pub fn hash_new_password(password: &str) -> Result<String, &'static str> {
    if password.chars().count() < PASSWORD_MIN {
        return Err("password_short");
    }
    hash_password(password).ok_or("password_long")
}

/// The cost of a bcrypt hash, `None` for a hash of another kind.
fn bcrypt_cost(hash: &str) -> Option<u32> {
    hash.starts_with("$2").then(|| hash.parse::<bcrypt::HashParts>().ok()).flatten().map(|p| p.get_cost())
}

/// The hash of earlier versions ("salt$sha256hex", one round).
fn digest(salt: &str, password: &str) -> String {
    let mut h = Sha256::new();
    h.update(salt.as_bytes());
    h.update(password.as_bytes());
    hex(&h.finalize())
}

/// A hash of an earlier kind (one round of SHA-256, PBKDF2, bcrypt of a
/// lower cost): made anew at the next login with its password.
pub fn hash_outdated(hash: &str) -> bool {
    bcrypt_cost(hash).is_none_or(|c| c < BCRYPT_COST)
}

pub fn verify_password(hash: &str, password: &str) -> bool {
    if hash.starts_with("$2") {
        return bcrypt_cost(hash).is_some_and(|c| c <= BCRYPT_COST_MAX) && bcrypt::non_truncating_verify(password, hash).unwrap_or(false);
    }
    if let Some(rest) = hash.strip_prefix("pbkdf2$") {
        let mut parts = rest.split('$');
        let rounds =
            parts.next().and_then(|r| r.parse::<u32>().ok()).filter(|r| *r <= PBKDF2_ROUNDS_MAX).and_then(std::num::NonZeroU32::new);
        let (Some(rounds), Some(salt), Some(want), None) =
            (rounds, parts.next().and_then(unhex), parts.next().and_then(unhex), parts.next())
        else {
            return false;
        };
        return ring::pbkdf2::verify(ring::pbkdf2::PBKDF2_HMAC_SHA256, rounds, &salt, password.as_bytes(), &want).is_ok();
    }
    match hash.split_once('$') {
        Some((salt, d)) => same(digest(salt, password).as_bytes(), d.as_bytes()),
        None => false,
    }
}

/// A file only its user reads (password hashes, tokens), written whole: first
/// next to it, then in its place.
pub fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let _ = std::fs::remove_file(&tmp);
    let mut open = std::fs::OpenOptions::new();
    open.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
    open.open(&tmp).and_then(|mut f| {
        f.write_all(data)?;
        f.sync_all()
    })?;
    std::fs::rename(&tmp, path)
}

/// The port of a new installation: 3222, DAB+ on a phone's keys (D 3, A 2,
/// B 2, plus a 2); 8080 is FM-DX-Webserver's, often on the same computer.
pub const DEFAULT_PORT: u16 = 3222;
/// The port of the installations from before 0.3.23 (their address stays in
/// bookmarks and port forwards).
pub const OLD_DEFAULT_PORT: u16 = 8080;

/// The port to listen on without --listen: the one the installation uses
/// (settings), 8080 for one from before 0.3.23, DEFAULT_PORT for a new one.
pub fn default_port(dir: &Path) -> u16 {
    match std::fs::read_to_string(dir.join("settings.json")) {
        Ok(s) => serde_json::from_str::<serde_json::Value>(&s)
            .ok()
            .and_then(|v| v["listenPort"].as_u64())
            .and_then(|p| u16::try_from(p).ok())
            .filter(|p| *p > 0)
            .unwrap_or(OLD_DEFAULT_PORT),
        Err(_) => DEFAULT_PORT,
    }
}

pub struct Store {
    path: PathBuf,
}

impl Store {
    pub fn new(dir: &Path) -> Self {
        Store { path: dir.join("settings.json") }
    }

    pub fn load(&self) -> Settings {
        // (a file of an older version, readable by everyone, until it is saved again)
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if std::fs::metadata(&self.path).is_ok_and(|m| m.permissions().mode() & 0o077 != 0) {
                let _ = std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(0o600));
            }
        }
        match std::fs::read_to_string(&self.path) {
            Ok(s) => {
                serde_json::from_str(&s)
                    .map(Self::fm_off_once)
                    .map(Self::filter_narrow_once)
                    .map(Self::webhook_into_list)
                    .map(|settings| Self::proxies_as_before(settings, &s))
                    .map(|settings| Self::txdb_as_before(settings, &s))
                    .map(|settings| Self::background_pad_once(settings, too_slow_for_every_station))
                    .unwrap_or_else(|e| {
                        // (kept aside: the next save would overwrite the passwords and
                        // the tunnel token in it)
                        let aside = self.path.with_extension(format!("json.invalid-{}", chrono::Local::now().format("%Y%m%d-%H%M%S")));
                        let _ = std::fs::rename(&self.path, &aside);
                        log::warn!("settings.json invalid ({e}), using defaults; the file is kept as {}", aside.display());
                        Settings::default()
                    })
            }
            // a new installation: the admin is walked through the setup
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Settings { setup_pending: true, ..Self::background_pad_once(Settings::default(), too_slow_for_every_station) }
            }
            Err(_) => Settings::default(),
        }
    }

    /// The FM tuner is off by default since 0.3.23, also where an older version
    /// left it on: once, the admin turns it on again in Settings > FM.
    fn fm_off_once(mut s: Settings) -> Settings {
        if !s.fm.off_by_default {
            if s.fm.enabled {
                log::info!("FM tuner: off by default from this version on (Settings > FM and linking turns it on)");
            }
            s.fm.enabled = false;
            s.fm.off_by_default = true;
        }
        s
    }

    /// The tuner's filter is 1.6 MHz by default since 0.3.52, also where an
    /// older version left it wide: once, the admin can make it wide again in
    /// Settings > Receiver.
    fn filter_narrow_once(mut s: Settings) -> Settings {
        if !s.filter_narrow_default {
            if let DeviceConfig::RtlSdr { bandwidth, .. } = &mut s.device {
                if *bandwidth == 0 {
                    log::info!("RTL-SDR: tuner filter 1.6 MHz by default from this version on (Settings > Receiver)");
                    *bandwidth = magicdab_sdr::DEFAULT_BANDWIDTH;
                }
            }
            s.filter_narrow_default = true;
        }
        s
    }

    /// The one Discord webhook of a version before 0.3.56: the first of the
    /// list, in its language.
    fn webhook_into_list(mut s: Settings) -> Settings {
        let url = std::mem::take(&mut s.discord_webhook);
        let lang = s.discord_lang.take();
        if !url.is_empty() && !s.discord_webhooks.iter().any(|w| w.url == url) {
            s.discord_webhooks.insert(0, Webhook { url, lang });
        }
        s
    }

    /// The texts and slides of every station need the whole multiplex decoded
    /// all the time, more than a Raspberry Pi 3 or a computer as slow can do
    /// next to the station heard (sysstats::too_slow_for_every_station): there
    /// they are off, once, also where an older version left them on; the
    /// admin may turn them on again in Settings > Decoding.
    fn background_pad_once(mut s: Settings, too_slow: impl FnOnce() -> Option<String>) -> Settings {
        if !s.background_pad_checked {
            if s.background_pad && !cfg!(target_os = "android") {
                if let Some(why) = too_slow() {
                    log::info!("texts and slides of every station: off on this computer ({why}), Settings > Decoding turns them on");
                    s.background_pad = false;
                }
            }
            s.background_pad_checked = true;
        }
        s
    }

    /// Settings of a version before the MagicDAB list: it stays off there (the
    /// admin turns it on in Settings > TII); a new installation (the setup
    /// still to do, install.sh) has it on.
    fn txdb_as_before(mut s: Settings, text: &str) -> Settings {
        let set = serde_json::from_str::<serde_json::Value>(text).is_ok_and(|v| v.get("txdb").is_some());
        if !set && !s.setup_pending {
            s.txdb.magicdab = false;
        }
        s
    }

    /// Settings of a version before `trust_local_proxies`: a reverse proxy of
    /// the network was always believed, and an installation that has one
    /// goes on as it did (the admin turns it off in Settings > Access).
    fn proxies_as_before(mut s: Settings, text: &str) -> Settings {
        let set = serde_json::from_str::<serde_json::Value>(text).is_ok_and(|v| v.pointer("/access/trustLocalProxies").is_some());
        if !set && !cfg!(target_os = "android") {
            s.access.trust_local_proxies = true;
        }
        s
    }

    pub fn save(&self, s: &Settings) {
        let tmp = self.path.with_extension("json.tmp");
        match serde_json::to_string_pretty(s) {
            Ok(txt) => {
                // on the disk before it replaces the old file: a power cut must
                // not leave an empty settings file (Windows does not see to that)
                // (only its user reads it: the passwords' hashes, the tunnel's token)
                let _ = std::fs::remove_file(&tmp);
                let mut open = std::fs::OpenOptions::new();
                open.write(true).create_new(true);
                #[cfg(unix)]
                std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
                let written = open.open(&tmp).and_then(|mut f| {
                    use std::io::Write;
                    f.write_all(txt.as_bytes())?;
                    f.sync_all()
                });
                match written.and_then(|_| std::fs::rename(&tmp, &self.path)) {
                    Ok(()) => {}
                    Err(e) => log::warn!("cannot save settings: {e}"),
                }
            }
            Err(e) => log::warn!("cannot serialise settings: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(channel: &str, url: &str) -> ChannelMap {
        ChannelMap { channel: channel.into(), url: url.into() }
    }

    #[test]
    fn streams_go_on_any_channel_recordings_on_those_of_the_band() {
        let recording = |path: &str| path.ends_with(".uff");
        let taken = |maps: &[ChannelMap]| channel_maps_from(maps.to_vec(), recording);
        // written as in the band plan, the address trimmed; no channel or no address: left out
        let sent = [map("n2", " edi+tcp://mux:9000 "), map("10c", "eti+tcp://mux:9001"), map("N20", "edi+tcp://mux:9002"), map("N3", " ")];
        assert_eq!(taken(&sent), (vec![map("N2", "edi+tcp://mux:9000"), map("10C", "eti+tcp://mux:9001")], false));
        // a recording plays as the tuner of its channel: not on a virtual one
        assert_eq!(taken(&[map("5A", "file:///a.uff")]), (vec![map("5A", "file:///a.uff")], false));
        assert_eq!(taken(&[map("N1", "file:///a.uff"), map("N2", "edi+tcp://mux:9000")]), (vec![map("N2", "edi+tcp://mux:9000")], true));
        assert_eq!(taken(&[map("5A", "file:///settings.json")]), (vec![], true));
    }

    #[test]
    fn a_virtual_channel_is_there_while_a_stream_is_on_it() {
        let mut s = Settings { channel_maps: Vec::new(), cable_channels: false, ..Default::default() };
        let names = |s: &Settings| s.channels().iter().map(|(n, _)| *n).collect::<Vec<_>>();
        assert_eq!(names(&s), BAND_III.iter().map(|(n, _)| *n).collect::<Vec<_>>());
        assert!(s.has_channel("5a") && !s.has_channel("16A") && !s.has_channel("N1") && !s.has_channel("14A"));
        // (a file there, written into the settings by hand, is no stream)
        s.channel_maps = vec![
            map("N10", "edi+tcp://mux:9000"),
            map("N2", "eti+tcp://mux:9001"),
            map("N3", "file:///a.uff"),
            map("5B", "edi+tcp://mux:9002"),
        ];
        s.cable_channels = true;
        assert!(s.has_channel("n10") && s.has_channel("16A") && !s.has_channel("N1") && !s.has_channel("N3"));
        // after all the others, by number, without a frequency
        let list = s.channels();
        assert_eq!(list.len(), BAND_III.len() + CABLE.len() + 2);
        assert_eq!((list[0], list[list.len() - 3]), (("5A", Some(174_928)), ("17D", Some(264_064))));
        assert_eq!(list[list.len() - 2..], [("N2", None), ("N10", None)]);
    }

    #[test]
    fn files_and_devices_the_interface_may_name() {
        let dir = std::env::temp_dir().join(format!("magicdab-inputs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = |name: &str| {
            let p = dir.join(name);
            std::fs::write(&p, b"0123").unwrap();
            p.to_string_lossy().to_string()
        };
        assert!(
            recording_path_ok(&file("2026-01-01_120000_5A.uff"))
                && recording_path_ok(&file("capture.RAW"))
                && recording_path_ok(&file("a.iq"))
        );
        // the settings, a key, a file without a kind, a folder, a file that is not there
        for other in ["settings.json", "id_ed25519", "instance.token", "magicdab.log"] {
            assert!(!recording_path_ok(&file(other)), "{other}");
        }
        assert!(!recording_path_ok(&dir.to_string_lossy()) && !recording_path_ok(&dir.join("missing.uff").to_string_lossy()));
        assert!(!recording_path_ok("/proc/self/environ") && !recording_path_ok(""));
        // a link named like a recording leads to another file
        #[cfg(unix)]
        {
            let link = dir.join("link.uff");
            std::os::unix::fs::symlink(dir.join("settings.json"), &link).unwrap();
            assert!(!recording_path_ok(&link.to_string_lossy()));
        }
        let _ = std::fs::remove_dir_all(&dir);

        assert!(serial_port_ok(""));
        if cfg!(windows) {
            assert!(
                serial_port_ok("COM5") && serial_port_ok(r"\\.\COM12") && !serial_port_ok(r"C:\Users\x\file.txt") && !serial_port_ok("COM")
            );
        } else {
            // (a port of a tuner not plugged in now)
            assert!(serial_port_ok("/dev/serial/by-id/usb-Example_Tuner-if00") && serial_port_ok("/dev/hostdev/ttyACM7"));
            for bad in ["/etc/passwd", "/dev/../etc/passwd", "ttyACM0", "/data/settings.json", "/dev/shm/../../etc/hosts"] {
                assert!(!serial_port_ok(bad), "{bad}");
            }
            // a file below /dev is no serial device
            #[cfg(target_os = "linux")]
            assert!(serial_port_ok("/dev/null") && !serial_port_ok("/dev/shm"));
            assert!(capture_name_ok("") && capture_name_ok("plughw:CARD=Tuner,DEV=0") && capture_name_ok("hw:1,0"));
            for bad in
                ["tee:hw:1,'/data/settings.json',raw", "file:/tmp/x", "default", "plughw:CARD=Tuner,DEV=0 x", "plug:tee:hw:0,/tmp/x,raw"]
            {
                assert!(!capture_name_ok(bad), "{bad}");
            }
        }
    }

    #[test]
    fn passwords() {
        let h = hash_password("correct horse").unwrap();
        assert!(h.starts_with("$2b$12$") && h.len() == 60, "{h}");
        assert!(verify_password(&h, "correct horse"));
        assert!(!verify_password(&h, "correct horsf") && !verify_password(&h, ""));
        assert!(!hash_outdated(&h));
        // another salt each time
        assert_ne!(Some(h), hash_password("correct horse"));
        // bcrypt takes 71 bytes, a longer one is refused, not cut
        let long = "ż".repeat(35);
        assert_eq!(long.len(), 70);
        assert!(hash_password(&long).is_some_and(|h| verify_password(&h, &long)));
        assert!(hash_password(&format!("{long}ab")).is_none());
        assert!(hash_new_password(&format!("{long}a")).is_ok());
        assert_eq!(hash_new_password(&format!("{long}ab")), Err("password_long"));
        assert!(hash_new_password("ąćęłńóśź").is_ok());
        assert_eq!(hash_new_password("1234567"), Err("password_short"));
        // a hash of a version before (one round of SHA-256 over salt and password)
        let old = format!("0011223344556677${}", digest("0011223344556677", "battery staple"));
        assert!(verify_password(&old, "battery staple") && !verify_password(&old, "battery stapl"));
        assert!(hash_outdated(&old));
        // PBKDF2 of the versions up to 0.3.37: still checked, made anew at the next login
        let salt = [7u8; 16];
        let mut out = [0u8; 32];
        ring::pbkdf2::derive(ring::pbkdf2::PBKDF2_HMAC_SHA256, std::num::NonZeroU32::new(1000).unwrap(), &salt, b"pw", &mut out);
        let pbkdf2 = format!("pbkdf2$1000${}${}", hex(&salt), hex(&out));
        assert!(verify_password(&pbkdf2, "pw") && !verify_password(&pbkdf2, "pv") && hash_outdated(&pbkdf2));
        // bcrypt of a lower cost: still checked, made anew
        let cheap = bcrypt::non_truncating_hash("pw", 4).unwrap();
        assert!(verify_password(&cheap, "pw") && hash_outdated(&cheap));
        // nonsense in the file, or a cost that would take the processor for minutes
        let dear = format!("$2b$31${}", &cheap[7..]);
        for bad in [
            "",
            "pbkdf2$",
            "pbkdf2$0$00$00",
            "pbkdf2$x$00$00",
            "pbkdf2$1000$zz$00",
            "pbkdf2$1000$00$00$00",
            "pbkdf2$4000000000$00$00",
            "$2b$",
            "$2b$12$short",
            &dear,
            "nodollar",
        ] {
            assert!(!verify_password(bad, "pw"), "{bad}");
        }
        assert!(same(b"abc", b"abc") && !same(b"abc", b"abd") && !same(b"abc", b"ab") && same(b"", b""));
    }

    #[cfg(unix)]
    #[test]
    fn a_private_file_is_its_users() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("magicdab-private-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("sessions.json");
        write_private(&f, b"one").unwrap();
        write_private(&f, b"two").unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"two");
        assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(!dir.join("sessions.json.tmp").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_phone_has_its_stick_its_tunnel_and_its_gps() {
        let mut s = Settings {
            device: DeviceConfig::RtlTcp { host: "127.0.0.1".into(), port: 1234 },
            chat_enabled: true,
            setup_pending: true,
            ..Settings::default()
        };
        s.tunnel.enabled = true;
        s.server_map.enabled = true;
        s.gps.source = crate::gps::GpsSource::Gpsd;
        assert!(!s.clone().phone_only(false));
        assert!(s.phone_only(true));
        assert!(matches!(s.device, DeviceConfig::RtlSdr { .. }));
        assert!(!s.chat_enabled && !s.setup_pending);
        // (a receiver on the road: the tunnel, the map, the phone's GPS)
        assert!(s.tunnel.enabled && s.server_map.enabled);
        assert_eq!(s.gps.source, crate::gps::GpsSource::Phone);
        // (once is enough)
        assert!(!s.phone_only(true));
    }

    #[test]
    fn embedded_has_nothing_of_its_own() {
        let mut s = Settings { setup_pending: true, update_auto: true, chat_enabled: true, ..Default::default() };
        s.tunnel.enabled = true;
        s.server_map.enabled = true;
        assert!(!s.clone().embedded(false));
        assert!(s.embedded(true));
        assert!(!s.tunnel.enabled && !s.server_map.enabled && !s.chat_enabled && !s.update_auto && !s.setup_pending);
        assert!(!s.embedded(true));
    }

    #[test]
    fn a_new_installation_gets_the_new_port_an_old_one_keeps_8080() {
        let dir = std::env::temp_dir().join(format!("magicdab-port-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(default_port(&dir), DEFAULT_PORT);
        std::fs::write(dir.join("settings.json"), r#"{"stationName": "x"}"#).unwrap();
        assert_eq!(default_port(&dir), OLD_DEFAULT_PORT);
        std::fs::write(dir.join("settings.json"), r#"{"listenPort": 9123}"#).unwrap();
        assert_eq!(default_port(&dir), 9123);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn only_its_user_reads_the_settings() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("magicdab-mode-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::new(&dir);
        let mode = || std::fs::metadata(dir.join("settings.json")).unwrap().permissions().mode() & 0o777;
        // written by an older version: everyone could read it
        std::fs::write(dir.join("settings.json"), r#"{"stationName": "x"}"#).unwrap();
        std::fs::set_permissions(dir.join("settings.json"), std::fs::Permissions::from_mode(0o644)).unwrap();
        store.load();
        assert_eq!(mode(), 0o600);
        store.save(&Settings::default());
        assert_eq!(mode(), 0o600);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_one_webhook_of_an_older_version_is_the_first_of_the_list() {
        let dir = std::env::temp_dir().join(format!("magicdab-webhook-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::new(&dir);
        std::fs::write(dir.join("settings.json"), r#"{"discordWebhook": "https://discord.com/api/webhooks/1/a", "discordLang": "pl"}"#)
            .unwrap();
        let s = store.load();
        assert_eq!(s.discord_webhooks, vec![Webhook { url: "https://discord.com/api/webhooks/1/a".into(), lang: Some("pl".into()) }]);
        // (written as a list only: loaded again, still one)
        store.save(&s);
        let text = std::fs::read_to_string(dir.join("settings.json")).unwrap();
        assert!(!text.contains("discordWebhook\""));
        assert_eq!(store.load().discord_webhooks.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn telegram_chats_are_an_addition_to_the_settings_file() {
        let dir = std::env::temp_dir().join(format!("magicdab-telegram-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::new(&dir);
        // a file of an older version: none, the rest as it was
        std::fs::write(
            dir.join("settings.json"),
            r#"{"stationName": "x", "discordWebhooks": [{"url": "https://discord.com/api/webhooks/1/a", "lang": "pl"}]}"#,
        )
        .unwrap();
        let mut s = store.load();
        assert!(s.telegram_chats.is_empty());
        assert_eq!((s.station_name.as_str(), s.discord_webhooks.len()), ("x", 1));
        // written and loaded again
        let chat = |chat: &str, lang: Option<&str>| TelegramChat {
            token: crate::telegram::fake::TOKEN.into(),
            chat: chat.into(),
            lang: lang.map(String::from),
        };
        s.telegram_chats = vec![chat("-1001234567890", Some("pl")), chat("@example", None)];
        store.save(&s);
        assert_eq!(store.load().telegram_chats, s.telegram_chats);
        // (a version that does not know them skips a key as any other it does
        // not know, and what it does know is in the file as before)
        let text = std::fs::read_to_string(dir.join("settings.json")).unwrap();
        let old = text.replace("telegramChats", "ofALaterVersion");
        std::fs::write(dir.join("settings.json"), old).unwrap();
        let old = store.load();
        assert!(old.telegram_chats.is_empty());
        assert_eq!((old.station_name, old.discord_webhooks), (s.station_name.clone(), s.discord_webhooks.clone()));
        // the token is in no line that prints them
        let shown = format!("{s:?} {:?}", s.telegram_chats);
        assert!(shown.contains("-1001234567890") && !shown.contains("example-token"), "{shown}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_fm_tuner_goes_off_once_after_the_update() {
        let dir = std::env::temp_dir().join(format!("magicdab-fm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::new(&dir);
        // a file of an older version: the tuner on, no mark
        std::fs::write(dir.join("settings.json"), r#"{"fm": {"enabled": true, "port": "COM5", "khz": 98100}}"#).unwrap();
        let s = store.load();
        assert!(!s.fm.enabled && s.fm.off_by_default);
        assert_eq!((s.fm.port.as_str(), s.fm.khz), ("COM5", 98100));
        // turned on again by the admin: it stays on
        let mut s = s;
        s.fm.enabled = true;
        store.save(&s);
        assert!(store.load().fm.enabled);
        // a new installation: off
        assert!(!Settings::default().fm.enabled);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn radiodns_of_the_station_playing_only_in_a_new_android_app() {
        assert!(Settings::android(Settings::default()).radiodns_playing_only);
        // settings of an older version lack the field: RadioDNS as before
        let old: Settings = serde_json::from_str(r#"{"stationName": "Example"}"#).unwrap();
        assert!(!old.radiodns_playing_only);
    }

    #[test]
    fn the_magicdab_list_is_on_for_new_installations_only() {
        assert!(Settings::default().txdb.magicdab);
        assert_eq!(Settings::default().txdb.prefer, TxdbPrefer::Magicdab);
        // settings of an older version: off, as before
        let text = r#"{"stationName": "Example"}"#;
        let old = Store::txdb_as_before(serde_json::from_str(text).unwrap(), text);
        assert!(!old.txdb.magicdab);
        // install.sh's first settings (the setup still to do): on
        let text = r#"{"setupPending": true, "updateAuto": true, "listenPort": 3222}"#;
        let new = Store::txdb_as_before(serde_json::from_str(text).unwrap(), text);
        assert!(new.txdb.magicdab);
        // the admin's choice stays
        let text = r#"{"txdb": {"magicdab": true, "prefer": "magicdab"}}"#;
        let set = Store::txdb_as_before(serde_json::from_str(text).unwrap(), text);
        assert!(set.txdb.magicdab);
        assert_eq!(set.txdb.prefer, TxdbPrefer::Magicdab);
    }

    #[test]
    fn every_station_in_the_background_is_off_once_on_a_slow_computer() {
        let slow = || Some("Raspberry Pi 3 Model B Plus Rev 1.3".to_string());
        // an older version left it on: off once
        let s = Store::background_pad_once(Settings::default(), slow);
        assert!(!s.background_pad && s.background_pad_checked);
        // turned on again by the admin (saved checked): it stays on
        let again = Settings { background_pad: true, ..s };
        assert!(Store::background_pad_once(again, || panic!("not checked again")).background_pad);
        // a computer fast enough
        let s = Store::background_pad_once(Settings::default(), || None);
        assert!(s.background_pad && s.background_pad_checked);
    }

    #[test]
    fn a_wide_tuner_filter_is_narrowed_once_after_the_update() {
        let dir = std::env::temp_dir().join(format!("magicdab-filter-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::new(&dir);
        let bandwidth = |s: &Settings| match s.device {
            DeviceConfig::RtlSdr { bandwidth, .. } => bandwidth,
            _ => u32::MAX,
        };
        // a file of an older version: wide, no mark
        std::fs::write(dir.join("settings.json"), r#"{"device": {"type": "rtlSdr", "index": 1, "bandwidth": 0}}"#).unwrap();
        let s = store.load();
        assert_eq!(bandwidth(&s), 1_600_000);
        assert!(s.filter_narrow_default);
        // made wide again by the admin: it stays wide
        let mut s = s;
        s.device = DeviceConfig::RtlSdr { index: 1, ppm: 0, bias_tee: false, bandwidth: 0 };
        store.save(&s);
        assert_eq!(bandwidth(&store.load()), 0);
        // one chosen by an older version stays; a device without the field takes the default
        std::fs::write(dir.join("settings.json"), r#"{"device": {"type": "rtlSdr", "bandwidth": 1550000}}"#).unwrap();
        assert_eq!(bandwidth(&store.load()), 1_550_000);
        std::fs::write(dir.join("settings.json"), r#"{"filterNarrowDefault": true, "device": {"type": "rtlSdr"}}"#).unwrap();
        assert_eq!(bandwidth(&store.load()), 1_600_000);
        // a new installation
        assert_eq!(bandwidth(&Settings::default()), 1_600_000);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn background_addresses() {
        let ok = |v: &str| background_url(v);
        assert_eq!(ok(" https://example.net/files/station.jpg "), Some("https://example.net/files/station.jpg".into()));
        assert_eq!(ok("HTTP://example.org/a_(1).png?x=1#y"), Some("HTTP://example.org/a_(1).png?x=1#y".into()));
        // empty clears the picture
        assert_eq!(ok(""), Some(String::new()));
        assert_eq!(ok("  "), Some(String::new()));
        // a picture uploaded to this server (background.rs)
        assert_eq!(ok("/background/0123456789abcdef0123456789abcdef.jpg"), Some("/background/0123456789abcdef0123456789abcdef.jpg".into()));
        assert_eq!(
            ok(" /background/0123456789abcdef0123456789abcdef.webp "),
            Some("/background/0123456789abcdef0123456789abcdef.webp".into())
        );
        for bad in [
            "/background/",
            "/background/../settings.json",
            "/background/0123456789abcdef0123456789abcdef.svg",
            "/background/x.jpg",
            "/background/0123456789abcdef0123456789abcdef.jpg\")",
            "background/0123456789abcdef0123456789abcdef.jpg",
        ] {
            assert_eq!(ok(bad), None, "{bad:?}");
        }
        for bad in [
            "javascript:alert(1)",
            "data:image/png;base64,AAAA",
            "//example.org/a.jpg",
            "/files/a.jpg",
            "ftp://example.org/a.jpg",
            "https://",
            "https:///a.jpg",
            "https://:443/a.jpg",
            "https://a b/c.jpg",
            "https://x.org/a.jpg\"); background: red",
            "https://x.org/a.jpg'",
            "https://x.org/a\\.jpg",
            "https://x.org/<script>",
            "https://x.org/a\n.jpg",
        ] {
            assert_eq!(ok(bad), None, "{bad:?}");
        }
        assert_eq!(ok(&format!("https://x.org/{}", "a".repeat(3000))), None);
    }

    #[test]
    fn only_a_new_installation_starts_with_the_setup() {
        let dir = std::env::temp_dir().join(format!("magicdab-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::new(&dir);
        // no settings file: a new installation
        let mut s = store.load();
        assert!(s.setup_pending);
        // saved at the start, it stays pending until finished or skipped
        store.save(&s);
        assert!(store.load().setup_pending);
        s.setup_pending = false;
        store.save(&s);
        assert!(!store.load().setup_pending);
        // settings of an older version (without the field): set up long ago
        std::fs::write(dir.join("settings.json"), r#"{"stationName": "Example", "tunerLocked": false}"#).unwrap();
        let old = store.load();
        assert!(!old.setup_pending);
        assert_eq!(old.station_name, "Example");
        assert!(old.background_image.is_empty());
        // a public server, as every one was; the password of the tunnel's HTTP
        // authentication of earlier versions is dropped without complaint
        assert!(old.public_server && !old.idle_check.enabled);
        std::fs::write(
            dir.join("settings.json"),
            r#"{"tunerLocked": true, "tunnel": {"enabled": true, "httpUser": "dx", "httpPassword": "pw"}, "publicServer": false}"#,
        )
        .unwrap();
        let old = store.load();
        assert!(old.tunnel.enabled && old.tuner_locked && !old.public_server);
        store.save(&old);
        assert!(!std::fs::read_to_string(dir.join("settings.json")).unwrap().contains("httpUser"));
        // a reverse proxy of the network: believed where it always was, until
        // the admin says otherwise; not on a new installation
        assert!(old.access.trust_local_proxies);
        store.save(&Settings { access: AccessConfig { trust_local_proxies: false, ..old.access.clone() }, ..old.clone() });
        assert!(!store.load().access.trust_local_proxies);
        assert!(!Settings::default().access.trust_local_proxies);
        // a new installation leaves the tuner to everyone
        assert!(!Settings::default().tuner_locked);
        // nor is a damaged file a new installation; it is kept aside, not
        // overwritten by the next save
        std::fs::write(dir.join("settings.json"), "{").unwrap();
        assert!(!store.load().setup_pending);
        let aside: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with("settings.json.invalid-"))
            .collect();
        assert_eq!(aside.len(), 1);
        assert_eq!(std::fs::read_to_string(aside[0].path()).unwrap(), "{");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
