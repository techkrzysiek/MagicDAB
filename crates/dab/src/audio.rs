//! Audio service decoding: DAB+ (AAC) and DAB (MP2) including PAD.

use crate::dabplus::{AacFormat, DabPlusStats, SuperframeDecoder};
use crate::dls::{DlsDecoder, DynamicLabel};
use crate::mot::{MotDecoder, MotObject, ObjectProgress};
use crate::pad::{dabplus_pad, mp2_pad, PadDecoder, PadEvent};
use magicdab_codecs::{AacDecoder, Mp2Decoder, Resampler};
use serde::Serialize;

pub const OUTPUT_RATE: u32 = 48_000;

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AudioFormat {
    pub codec: String,
    pub sample_rate: u32,
    pub channels: u8,
    pub sbr: bool,
    pub ps: bool,
    pub stereo: bool,
}

/// Highest sample a decoded unit may hold (+18 dBFS): a corrupted unit decodes
/// to anything. Not much lower: a station sending an overdriven programme
/// decodes far above full scale all the time (one did with half of the units
/// above +6 dBFS, up to +9.3 dBFS), and radios clip that, not drop it.
const MAX_DECODED: f32 = 8.0;

/// A unit at least this loud (-6 dBFS) with most of its energy at the top of
/// the band (AudioDecoder::whistle) is a corrupted one: the SBR of HE-AAC
/// out of step after a bad unit plays a loud whistle there (about 10 kHz,
/// seen at full scale on weak stations, the units before and after it
/// beyond MAX_DECODED). Programme is far from it: loud units have under a
/// tenth of what the whistle has up there.
const WHISTLE_PEAK: f32 = 0.5;

/// How soon after a lost unit (in units) a whistling one is taken for a
/// corrupted one: the whistle is the SBR out of step after a bad unit. Clean
/// programme of some stations looks the same to the test (loud HE-AAC v2 at
/// 32 kbit/s, on a multiplex received without a single error): it was cut
/// out every minute or two.
const WHISTLE_AFTER_LOSS: u32 = 12;

/// The levels (from, to) of the copies that conceal lost access units in a
/// row (AudioDecoder::conceal); silence after the last.
const CONCEAL_STEPS: [(f32, f32); 3] = [(1.0, 0.7), (0.7, 0.4), (0.4, 0.0)];

/// The last sound put out (48 kHz stereo frames), kept to go on from where it
/// stopped when there is no sound for a while (AudioDecoder::bridge).
const TAIL_FRAMES: usize = 2400;
/// That going on fades out over 50 ms; silence after.
const BRIDGE_FADE: usize = 2400;

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioStats {
    pub frames: u64,
    pub frame_errors: u64,
    pub au_ok: u64,
    pub au_errors: u64,
    pub rs_corrected_bytes: u64,
    pub rs_corrected_bits: u64,
    pub rs_uncorrectable: u64,
    pub rs_codewords: u64,
    /// Access units read only thanks to erasure decoding (in au_ok), and
    /// codewords corrected with competing decodings of the Viterbi decoder.
    pub au_from_erasures: u64,
    pub rs_list_codewords: u64,
    /// Access units read only after a second Viterbi decoding with the bytes of
    /// the corrected codewords known (in au_ok), and codewords corrected by it.
    pub au_from_feedback: u64,
    pub rs_feedback_codewords: u64,
    pub superframes: u64,
    pub audio_bytes: u64,
    pub pad_bytes: u64,
    pub decode_errors: u64,
    /// Whole DLS labels received, repetitions included (the text still comes).
    pub dls_labels: u64,
}

/// Minimal MSB-first bit writer.
struct BitWriter {
    out: Vec<u8>,
    bits: u32,
    acc: u64,
}

impl BitWriter {
    fn new() -> Self {
        BitWriter { out: Vec::new(), bits: 0, acc: 0 }
    }

    fn put(&mut self, value: u32, n: u32) {
        for i in (0..n).rev() {
            self.acc = (self.acc << 1) | ((value >> i) & 1) as u64;
            self.bits += 1;
            if self.bits == 8 {
                self.out.push(self.acc as u8);
                self.acc = 0;
                self.bits = 0;
            }
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            let pad = 8 - self.bits;
            self.put(0, pad);
        }
        self.out
    }
}

/// Most of the energy of decoded samples (interleaved, `channels`) at the top
/// of the band: the differences of neighbouring samples carry more than the
/// samples themselves, 2 - 2 cos(2 pi f / rate) times a tone of f, which is
/// over 1 above a sixth of the rate (8 kHz at 48 kHz). Programme stays near
/// 0.1, the whistle of a corrupted HE-AAC unit near 1.7.
fn whistle(pcm: &[f32], channels: usize) -> bool {
    let ch = channels.max(1);
    let (mut energy, mut diff) = (0f64, 0f64);
    for i in ch..pcm.len() {
        energy += (pcm[i] * pcm[i]) as f64;
        let d = pcm[i] - pcm[i - ch];
        diff += (d * d) as f64;
    }
    energy > 0.0 && diff > energy
}

/// Wrap an AAC access unit of DAB+ into a LOAS/LATM frame with explicit
/// AudioSpecificConfig (960 sample frames, SBR/PS signalled), playable by
/// common players.
pub fn loas_frame(fmt: &AacFormat, au: &[u8]) -> Vec<u8> {
    let core_sfi: u32 = match (fmt.dac_48k, fmt.sbr) {
        (true, true) => 6,
        (true, false) => 3,
        (false, true) => 8,
        (false, false) => 5,
    };
    let ext_sfi: u32 = if fmt.dac_48k { 3 } else { 5 };
    let channels: u32 = if fmt.stereo { 2 } else { 1 };
    let mut w = BitWriter::new();
    // AudioMuxElement(1): useSameStreamMux = 0, StreamMuxConfig
    w.put(0, 1); // useSameStreamMux
    w.put(0, 1); // audioMuxVersion
    w.put(1, 1); // allStreamsSameTimeFraming
    w.put(0, 6); // numSubFrames
    w.put(0, 4); // numProgram
    w.put(0, 3); // numLayer
                 // AudioSpecificConfig
    if fmt.sbr {
        w.put(if fmt.ps { 29 } else { 5 }, 5); // explicit hierarchical signalling
        w.put(core_sfi, 4);
        w.put(channels, 4);
        w.put(ext_sfi, 4);
        w.put(2, 5); // AAC LC
    } else {
        w.put(2, 5);
        w.put(core_sfi, 4);
        w.put(channels, 4);
    }
    w.put(1, 1); // frameLengthFlag: 960
    w.put(0, 1); // dependsOnCoreCoder
    w.put(0, 1); // extensionFlag
    w.put(0, 3); // frameLengthType
    w.put(0xFF, 8); // latmBufferFullness
    w.put(0, 1); // otherDataPresent
    w.put(0, 1); // crcCheckPresent
                 // PayloadLengthInfo
    let mut len = au.len();
    while len >= 255 {
        w.put(255, 8);
        len -= 255;
    }
    w.put(len as u32, 8);
    for &b in au {
        w.put(b as u32, 8);
    }
    let payload = w.finish();
    let mut out = Vec::with_capacity(payload.len() + 3);
    let l = payload.len() as u32;
    out.push(0x56);
    out.push(0xE0 | ((l >> 8) & 0x1F) as u8);
    out.push(l as u8);
    out.extend_from_slice(&payload);
    out
}

pub enum ServiceEvent {
    /// Original encoded audio for recording: LOAS/LATM AAC or an MP2 frame.
    Encoded {
        data: Vec<u8>,
        aac: bool,
    },
    /// 48 kHz interleaved stereo samples.
    Audio(Vec<f32>),
    Format(AudioFormat),
    Label(DynamicLabel),
    /// MOT object received via X-PAD (`app_type` = start X-PAD AppTy).
    XpadObject {
        app_type: u8,
        object: MotObject,
    },
    /// Journaline objects from X-PAD (journaline.rs): new or changed, IDs gone.
    Journaline {
        objects: Vec<crate::journaline::JmlObject>,
        removed: Vec<u16>,
    },
}

enum Kind {
    DabPlus { sf: SuperframeDecoder, aac: Option<AacDecoder>, format: Option<AacFormat> },
    Mp2 { buf: Vec<u8>, dec: Mp2Decoder },
}

pub struct AudioDecoder {
    kind: Kind,
    pad: PadDecoder,
    dls: DlsDecoder,
    mot: Vec<(u8, MotDecoder)>,
    /// Journaline by X-PAD AppTy.
    journaline: Vec<(u8, crate::journaline::JournalineDecoder)>,
    resampler: Option<(u32, Resampler)>,
    pcm: Vec<f32>,
    stereo: Vec<f32>,
    format: AudioFormat,
    pub stats: AudioStats,
    pad_events: Vec<PadEvent>,
    mute_frames: u32,
    fade_in: bool,
    /// The last unit played (stereo, at `last_rate`), lost units in a row,
    /// and what the concealment of the last one would go on with: the next
    /// good unit crossfades from it (AudioDecoder::conceal).
    last_good: Vec<f32>,
    last_rate: u32,
    lost_run: u32,
    conceal_tail: Vec<f32>,
    /// Units decoded since the last one lost (WHISTLE_AFTER_LOSS).
    since_lost: u32,
    /// Emit the original encoded audio (for recording).
    pub record: bool,
    /// Only PAD (DLS, slideshow) is decoded, no audio (background decoding).
    pub pad_only: bool,
    /// The format to be told again with the next sound (restart_frames: the
    /// bitrate the listeners see comes with it).
    announce_format: bool,
    /// The last sound put out (OUTPUT_RATE, stereo), how far the fade-out
    /// going on from it is (None: not fading), and whether any sound came yet.
    out_tail: Vec<f32>,
    faded: Option<usize>,
    played: bool,
    /// Its superframes were cut anew for the size the stream gave the
    /// sub-channel before the FIC told it (see push_dabplus).
    resized_early: bool,
}

/// The audio of a DAB+ superframe header.
fn aac_format(f: &AacFormat) -> AudioFormat {
    AudioFormat {
        codec: f.codec_name().to_string(),
        sample_rate: f.sample_rate(),
        channels: if f.stereo || f.ps { 2 } else { 1 },
        sbr: f.sbr,
        ps: f.ps,
        stereo: f.stereo || f.ps,
    }
}

const MP2_BITRATES_V1: [u32; 15] = [0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384];
const MP2_BITRATES_V2: [u32; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];

impl AudioDecoder {
    /// DAB+ (AAC in superframes) or DAB (MP2).
    pub fn is_dabplus(&self) -> bool {
        matches!(self.kind, Kind::DabPlus { .. })
    }

    pub fn new(dabplus: bool, bitrate: u16) -> Self {
        let kind = if dabplus {
            Kind::DabPlus { sf: SuperframeDecoder::new(bitrate), aac: None, format: None }
        } else {
            Kind::Mp2 { buf: Vec::new(), dec: Mp2Decoder::new() }
        };
        let mut d = AudioDecoder {
            kind,
            pad: PadDecoder::new(),
            dls: DlsDecoder::new(),
            mot: Vec::new(),
            journaline: Vec::new(),
            resampler: None,
            pcm: Vec::new(),
            stereo: Vec::new(),
            format: AudioFormat::default(),
            stats: AudioStats::default(),
            pad_events: Vec::new(),
            mute_frames: 2,
            fade_in: true,
            last_good: Vec::new(),
            last_rate: 0,
            lost_run: 0,
            conceal_tail: Vec::new(),
            since_lost: u32::MAX,
            record: false,
            pad_only: false,
            announce_format: false,
            out_tail: Vec::new(),
            faded: None,
            played: false,
            resized_early: false,
        };
        // MOT slideshow is almost always carried with X-PAD AppTy 12
        d.register_xpad_app(12);
        d
    }

    /// Journaline in X-PAD AppTy `app_type` (its data groups are not MOT).
    pub fn register_journaline_app(&mut self, app_type: u8, extended_header_len: u8) {
        if !self.journaline.iter().any(|(a, _)| *a == app_type) {
            self.pad.register_app(app_type);
            let mut d = crate::journaline::JournalineDecoder::new();
            d.set_extended_header_len(extended_header_len);
            self.journaline.push((app_type, d));
        }
    }

    /// The station's sub-channel changed (a reconfiguration: another bitrate,
    /// protection or place): its frames start anew, the decoder of the sound
    /// goes on. A fresh decoder would mute its first two access units (about
    /// 40 ms of silence heard at every reconfiguration, 08.12); this one keeps
    /// its AAC decoder while the format stays, so the sound carries on.
    /// Its superframes already cut for this bitrate by the stream (a
    /// sub-channel that shrank early, see push_dabplus) go on as they are.
    pub fn restart_frames(&mut self, bitrate: u16) {
        let early = std::mem::take(&mut self.resized_early);
        match &mut self.kind {
            Kind::DabPlus { sf, .. } => {
                if !(early && sf.bitrate() == bitrate) {
                    new_superframes(sf, bitrate);
                }
            }
            Kind::Mp2 { buf, .. } => buf.clear(),
        }
        self.announce_format = true;
    }

    /// Its format to the listeners again with the next sound (the bitrate of
    /// its sub-channel changed).
    pub fn announce(&mut self) {
        self.announce_format = true;
    }

    pub fn register_xpad_app(&mut self, app_type: u8) {
        if !self.mot.iter().any(|(a, _)| *a == app_type) {
            self.pad.register_app(app_type);
            self.mot.push((app_type, MotDecoder::new()));
        }
    }

    pub fn dls(&self) -> &DynamicLabel {
        self.dls.current()
    }

    pub fn dabplus_stats(&self) -> Option<DabPlusStats> {
        match &self.kind {
            Kind::DabPlus { sf, .. } => Some(sf.stats),
            _ => None,
        }
    }

    /// MOT objects being received via X-PAD: (X-PAD AppTy, progress).
    pub fn xpad_receiving(&self) -> Vec<(u8, ObjectProgress)> {
        self.mot.iter().filter_map(|(a, m)| m.receiving().map(|p| (*a, p))).collect()
    }

    fn emit_pcm(&mut self, rate: u32, channels: u8, out: &mut Vec<ServiceEvent>) {
        if self.pcm.is_empty() {
            return;
        }
        // to stereo
        self.stereo.clear();
        if channels == 1 {
            for &s in &self.pcm {
                self.stereo.push(s);
                self.stereo.push(s);
            }
        } else {
            let ch = channels as usize;
            for f in self.pcm.chunks_exact(ch) {
                self.stereo.push(f[0]);
                self.stereo.push(f[1]);
            }
        }
        self.pcm.clear();
        let mut muted = false;
        if self.mute_frames > 0 {
            self.mute_frames -= 1;
            self.stereo.iter_mut().for_each(|s| *s = 0.0);
            self.fade_in = true;
            self.conceal_tail.clear();
            muted = true;
        } else if self.lost_run == 0 && !self.conceal_tail.is_empty() && self.last_rate == rate {
            // back from a concealed unit: from what it would have gone on with
            // into the new sound, 5 ms (no click where the two meet)
            let k = (self.conceal_tail.len() / 2).min(self.stereo.len() / 2);
            for i in 0..k {
                let w = i as f32 / k as f32;
                self.stereo[2 * i] = self.stereo[2 * i] * w + self.conceal_tail[2 * i] * (1.0 - w);
                self.stereo[2 * i + 1] = self.stereo[2 * i + 1] * w + self.conceal_tail[2 * i + 1] * (1.0 - w);
            }
            self.fade_in = false;
        } else if self.fade_in {
            // smooth start after muted frames (avoids clicks)
            self.fade_in = false;
            let n = self.stereo.len() / 2;
            for i in 0..n {
                let g = i as f32 / n as f32;
                self.stereo[2 * i] *= g;
                self.stereo[2 * i + 1] *= g;
            }
        }
        if self.lost_run == 0 {
            self.conceal_tail.clear();
            self.last_good.clear();
            self.last_good.extend_from_slice(&self.stereo);
            self.last_rate = rate;
        }
        self.resample_out(rate, muted, out);
    }

    /// A lost access unit of `frames` samples at `rate`, concealed: the last
    /// good unit played again, backwards, forwards, backwards (each copy goes
    /// on from where the sound stopped, without a click) and fading out over
    /// the three (CONCEAL_STEPS), silence after. Units are lost one at a time
    /// or a superframe (2 to 6 units) at once at a weak signal; that is then a
    /// dip in the sound, not a hole with a click at its start.
    fn conceal(&mut self, rate: u32, frames: usize, out: &mut Vec<ServiceEvent>) {
        self.lost_run += 1;
        let usable = self.mute_frames == 0
            && self.last_rate == rate
            && self.last_good.len() == frames * 2
            && self.lost_run as usize <= CONCEAL_STEPS.len();
        if !usable {
            self.conceal_tail.clear();
            self.pcm.extend(std::iter::repeat_n(0.0, frames * 2));
            self.emit_pcm(rate, 2, out);
            self.fade_in = true;
            return;
        }
        let backwards = self.lost_run % 2 == 1;
        let (g0, g1) = CONCEAL_STEPS[self.lost_run as usize - 1];
        self.stereo.clear();
        for i in 0..frames {
            let j = if backwards { frames - 1 - i } else { i };
            let g = g0 + (g1 - g0) * i as f32 / frames as f32;
            self.stereo.push(self.last_good[2 * j] * g);
            self.stereo.push(self.last_good[2 * j + 1] * g);
        }
        // what would come after this copy: the unit the other way round
        self.conceal_tail.clear();
        if g1 > 0.0 {
            let k = (rate as usize / 200).min(frames);
            for i in 0..k {
                let j = if backwards { i } else { frames - 1 - i };
                self.conceal_tail.push(self.last_good[2 * j] * g1);
                self.conceal_tail.push(self.last_good[2 * j + 1] * g1);
            }
        }
        self.fade_in = g1 == 0.0;
        self.resample_out(rate, false, out);
    }

    /// `muted`: the units a new decoder starts with: instead of their silence
    /// the sound before them fading out (a new codec of the station at a
    /// reconfiguration is no hole of 40 to 85 ms then).
    fn resample_out(&mut self, rate: u32, muted: bool, out: &mut Vec<ServiceEvent>) {
        let need_new = !matches!(&self.resampler, Some((r, _)) if *r == rate);
        if need_new {
            self.resampler = Some((rate, Resampler::new(rate, OUTPUT_RATE)));
        }
        let mut res = Vec::with_capacity(self.stereo.len() * 2);
        self.resampler.as_mut().unwrap().1.process(&self.stereo, &mut res);
        if muted {
            res = self.going_on(res.len() / 2);
        } else {
            self.out_tail.extend_from_slice(&res);
            let over = self.out_tail.len().saturating_sub(TAIL_FRAMES * 2);
            self.out_tail.drain(..over);
            self.faded = None;
            self.played = true;
        }
        out.push(ServiceEvent::Audio(res));
    }

    /// `frames` of the last sound going on from where it stopped: played
    /// backwards from its end (and forwards again when short), so the two
    /// meet without a click, fading out over BRIDGE_FADE; silence after.
    fn going_on(&mut self, frames: usize) -> Vec<f32> {
        let l = self.out_tail.len() / 2;
        let start = self.faded.unwrap_or(0);
        let mut v = Vec::with_capacity(frames * 2);
        for k in 0..frames {
            let p = start + k;
            if l == 0 || p >= BRIDGE_FADE {
                v.extend_from_slice(&[0.0, 0.0]);
                continue;
            }
            let m = p % (2 * l);
            let i = if m < l { l - 1 - m } else { m - l };
            let g = 1.0 - p as f32 / BRIDGE_FADE as f32;
            v.push(self.out_tail[2 * i] * g);
            v.push(self.out_tail[2 * i + 1] * g);
        }
        self.faded = Some(start + frames);
        v
    }

    /// No sound from the station for a while (a sub-channel out of the
    /// stream, the time interleaving of a new one, a lost superframe sync):
    /// `frames` (OUTPUT_RATE) of it going on, fading out, then silence, so
    /// the players' buffers do not run dry; the sound coming back fades in.
    pub fn bridge(&mut self, frames: usize, out: &mut Vec<ServiceEvent>) {
        let v = self.going_on(frames);
        self.fade_in = true;
        self.conceal_tail.clear();
        out.push(ServiceEvent::Audio(v));
    }

    /// Whether the station has put out sound (bridge only after that).
    pub fn has_played(&self) -> bool {
        self.played
    }

    /// A new decoder of the station (another codec at a reconfiguration)
    /// goes on from the sound of the one before: its muted start and any
    /// frames without sound fade that out.
    pub fn go_on_from(&mut self, before: &mut AudioDecoder) {
        self.out_tail = std::mem::take(&mut before.out_tail);
        self.faded = before.faded;
        self.played = before.played;
    }

    fn handle_pad(&mut self, xpad: &[u8], exact: bool, fpad: [u8; 2], out: &mut Vec<ServiceEvent>) {
        self.pad_events.clear();
        let mut events = std::mem::take(&mut self.pad_events);
        self.pad.process(xpad, exact, fpad, &mut events);
        // (MP2: the X-PAD the field took, not the window it was looked for in)
        self.stats.pad_bytes += self.pad.used as u64 + 2;
        for ev in events.drain(..) {
            match ev {
                PadEvent::Dls(dg) => {
                    let label = self.dls.process(&dg);
                    self.stats.dls_labels = self.dls.complete;
                    if let Some(label) = label {
                        out.push(ServiceEvent::Label(label));
                    }
                }
                PadEvent::DataGroup { app_type, data } => {
                    if std::env::var("MOTDEBUG").is_ok() {
                        let dg = crate::mot::parse_data_group(&data);
                        eprintln!(
                            "XPAD DG app {} len {} parsed {:?}",
                            app_type,
                            data.len(),
                            dg.map(|d| (d.dg_type, d.segment, d.last, d.transport_id, d.data.len()))
                        );
                    }
                    if let Some((_, jml)) = self.journaline.iter_mut().find(|(a, _)| *a == app_type) {
                        let ids = jml.push(&data);
                        if !ids.is_empty() {
                            let objects = ids.iter().filter_map(|id| jml.object(*id).cloned()).collect();
                            let removed = ids.iter().copied().filter(|id| jml.object(*id).is_none()).collect();
                            out.push(ServiceEvent::Journaline { objects, removed });
                        }
                    } else if let Some((_, mot)) = self.mot.iter_mut().find(|(a, _)| *a == app_type) {
                        let mut objs = Vec::new();
                        mot.process(&data, &mut objs);
                        for object in objs {
                            out.push(ServiceEvent::XpadObject { app_type, object });
                        }
                    }
                }
            }
        }
        self.pad_events = events;
    }

    /// A decoder of the background (PAD only) taken for listening, or the other
    /// way round: the sub-channel and its superframes stay in step, the audio
    /// starts as after a new decoder (fade in; a fresh AAC decoder, the frames
    /// skipped meanwhile not being in its state; the format told again).
    pub fn set_pad_only(&mut self, pad_only: bool) {
        if self.pad_only == pad_only {
            return;
        }
        self.pad_only = pad_only;
        if !pad_only {
            if let Kind::DabPlus { aac, format, .. } = &mut self.kind {
                *aac = None;
                *format = None;
            }
            self.format = AudioFormat::default();
            self.mute_frames = 2;
            self.fade_in = true;
            self.lost_run = 0;
            self.conceal_tail.clear();
            self.last_good.clear();
        }
    }

    /// Feed one decoded logical frame of the sub-channel.
    pub fn push(&mut self, frame: &[u8], out: &mut Vec<ServiceEvent>) {
        self.push_soft(frame, None, None, None, out);
    }

    /// `push` with how sure the Viterbi decoder was of each byte and its
    /// competing decodings (DAB+: what Reed-Solomon cannot correct otherwise
    /// is tried with erasures and with those), and with the soft bits of the
    /// last frames for a second decoding of what is still wrong then.
    pub fn push_soft(
        &mut self,
        frame: &[u8],
        margins: Option<&[u16]>,
        fixes: Option<&[crate::dabplus::ByteFix]>,
        soft: Option<&mut crate::msc::SoftHistory>,
        out: &mut Vec<ServiceEvent>,
    ) {
        self.stats.frames += 1;
        match &mut self.kind {
            Kind::DabPlus { .. } => self.push_dabplus(frame, margins, fixes, soft, out),
            Kind::Mp2 { .. } => self.push_mp2(frame, out),
        }
    }

    /// DAB+ uses the margins of the Viterbi decoder.
    pub fn wants_margins(&self) -> bool {
        matches!(self.kind, Kind::DabPlus { .. })
    }

    fn push_dabplus(
        &mut self,
        frame: &[u8],
        margins: Option<&[u16]>,
        fixes: Option<&[crate::dabplus::ByteFix]>,
        soft: Option<&mut crate::msc::SoftHistory>,
        out: &mut Vec<ServiceEvent>,
    ) {
        let mut aus: Vec<(AacFormat, Vec<u8>, bool)> = Vec::new();
        if let Kind::DabPlus { sf, .. } = &mut self.kind {
            // A stream (ETI, EDI) carries the sub-channel at the size it has
            // now, the FIC may still tell the old one: a sub-channel that
            // gets smaller takes its new codewords 15 CIFs before the change
            // (EN 300 401 clause 6.5). Dropped as frames of a wrong size,
            // they were 0.4 s of silence at every such change.
            let len = frame.len();
            if len != sf.bitrate() as usize * 3 && len > 0 && len % 24 == 0 {
                new_superframes(sf, (len / 3) as u16);
                self.resized_early = true;
            }
            sf.push_soft(frame, margins, fixes, soft, |fmt, au| aus.push((fmt, au.data.to_vec(), au.crc_ok)));
            let st = sf.stats;
            self.stats.au_ok = st.au_ok;
            self.stats.au_errors = st.au_errors;
            self.stats.rs_corrected_bytes = st.rs_corrected_bytes;
            self.stats.rs_corrected_bits = st.rs_corrected_bits;
            self.stats.rs_uncorrectable = st.rs_uncorrectable;
            self.stats.rs_codewords = st.rs_codewords;
            self.stats.au_from_erasures = st.au_from_erasures;
            self.stats.rs_list_codewords = st.rs_list_codewords;
            self.stats.au_from_feedback = st.au_from_feedback;
            self.stats.rs_feedback_codewords = st.rs_feedback_codewords;
            self.stats.superframes = st.superframes;
        }
        if self.pad_only {
            // (its format from the superframe header, no AAC decoder needed:
            // the service list shows the codec of every station)
            if let (Some(&(fmt, _, _)), Kind::DabPlus { format, .. }) = (aus.first(), &mut self.kind) {
                if *format != Some(fmt) {
                    *format = Some(fmt);
                    self.format = aac_format(&fmt);
                    out.push(ServiceEvent::Format(self.format.clone()));
                }
            }
            for (_, au, ok) in aus {
                if ok {
                    if let Some((xpad, fpad)) = dabplus_pad(&au) {
                        let xpad = xpad.to_vec();
                        self.handle_pad(&xpad, true, fpad, out);
                    }
                }
            }
            return;
        }
        for (fmt, au, ok) in aus {
            // (re)create the AAC decoder on format change
            let mut new_format = None;
            if let Kind::DabPlus { aac, format, .. } = &mut self.kind {
                if *format != Some(fmt) || aac.is_none() {
                    match AacDecoder::new(&fmt.audio_specific_config()) {
                        Ok(d) => {
                            // (a new decoder of the same format: nothing for
                            // the listeners' players to start again)
                            if *format != Some(fmt) {
                                new_format = Some(fmt);
                            }
                            *aac = Some(d);
                            *format = Some(fmt);
                            self.mute_frames = 2;
                        }
                        Err(e) => {
                            log::warn!("AAC decoder init failed: {e}");
                            continue;
                        }
                    }
                }
            }
            if let Some(f) = new_format {
                self.format = aac_format(&f);
                out.push(ServiceEvent::Format(self.format.clone()));
                self.announce_format = false;
            } else if self.announce_format {
                self.announce_format = false;
                out.push(ServiceEvent::Format(self.format.clone()));
            }
            // (a superframe is 120 ms)
            let samples = fmt.sample_rate() as usize * 120 / 1000 / fmt.num_aus();
            if !ok {
                // Concealed for the access unit's duration: a continuous timeline
                // keeps the players from running dry and re-buffering.
                self.since_lost = 0;
                self.conceal(fmt.sample_rate(), samples, out);
                continue;
            }
            if self.record {
                out.push(ServiceEvent::Encoded { data: loas_frame(&fmt, &au), aac: true });
            }
            if let Some((xpad, fpad)) = dabplus_pad(&au) {
                let xpad = xpad.to_vec();
                self.handle_pad(&xpad, true, fpad, out);
            }
            self.stats.audio_bytes += au.len() as u64;
            if let Ok(path) = std::env::var("MAGICDAB_DUMP_AU") {
                use std::io::Write;
                if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                    let _ = f.write_all(&(au.len() as u16).to_be_bytes());
                    let _ = f.write_all(&au);
                }
            }
            let before = self.pcm.len();
            let res = if let Kind::DabPlus { aac: Some(dec), .. } = &mut self.kind { Some(dec.decode(&au, &mut self.pcm)) } else { None };
            match res {
                Some(Ok(info)) => {
                    // a unit decoded far above full scale, or loud and all
                    // whistle, is a corrupted one that got past the checks
                    // (+25 dBFS was seen on a listener's meter): concealed like
                    // a bad one, not played as a bang
                    let unit = &self.pcm[before.min(self.pcm.len())..];
                    let peak = unit.iter().fold(0f32, |m, &v| m.max(v.abs()));
                    let after_loss = self.since_lost < WHISTLE_AFTER_LOSS;
                    if peak > MAX_DECODED || (peak > WHISTLE_PEAK && after_loss && whistle(unit, info.channels as usize)) {
                        self.pcm.truncate(before);
                        self.stats.decode_errors += 1;
                        self.since_lost = 0;
                        log::debug!("AAC: a unit decoded to {:+.1} dBFS, concealed", 20.0 * peak.log10());
                        self.conceal(fmt.sample_rate(), samples, out);
                        // the decoder's state is off for the next units too (they
                        // whistle on): a new one, which starts as at the start
                        if let Kind::DabPlus { aac, .. } = &mut self.kind {
                            *aac = None;
                        }
                        self.mute_frames = self.mute_frames.max(1);
                        self.fade_in = true;
                        continue;
                    }
                    self.since_lost = self.since_lost.saturating_add(1);
                    if info.channels > 0 && !self.pcm.is_empty() {
                        self.lost_run = 0;
                        self.emit_pcm(info.sample_rate, info.channels, out);
                    }
                }
                Some(Err(e)) => {
                    self.stats.decode_errors += 1;
                    self.since_lost = 0;
                    self.pcm.clear();
                    log::debug!("AAC decode error: {e}");
                    self.conceal(fmt.sample_rate(), samples, out);
                }
                None => {}
            }
        }
    }

    fn push_mp2(&mut self, frame: &[u8], out: &mut Vec<ServiceEvent>) {
        let mut frames: Vec<Vec<u8>> = Vec::new();
        if let Kind::Mp2 { buf, .. } = &mut self.kind {
            buf.extend_from_slice(frame);
            loop {
                // find a Layer II header
                let mut i = 0;
                while i + 4 <= buf.len() && !(buf[i] == 0xFF && (buf[i + 1] & 0xF6) == 0xF4) {
                    i += 1;
                }
                if i > 0 {
                    buf.drain(..i);
                }
                if buf.len() < 4 {
                    break;
                }
                let mpeg1 = buf[1] & 0x08 != 0;
                let br_idx = (buf[2] >> 4) as usize;
                let sr_idx = ((buf[2] >> 2) & 0x03) as usize;
                let padding = ((buf[2] >> 1) & 1) as usize;
                if br_idx == 0 || br_idx == 15 || sr_idx == 3 {
                    buf.drain(..1);
                    continue;
                }
                let br = if mpeg1 { MP2_BITRATES_V1[br_idx] } else { MP2_BITRATES_V2[br_idx] };
                let sr = if mpeg1 { [44100, 48000, 32000][sr_idx] } else { [22050, 24000, 16000][sr_idx] };
                let len = (144 * br * 1000 / sr) as usize + padding;
                if buf.len() < len {
                    break;
                }
                frames.push(buf[..len].to_vec());
                buf.drain(..len);
            }
        }
        for f in frames {
            let mpeg1 = f[1] & 0x08 != 0;
            let br_idx = (f[2] >> 4) as usize;
            let mono = (f[3] >> 6) == 3;
            let br = if mpeg1 { MP2_BITRATES_V1[br_idx] } else { MP2_BITRATES_V2[br_idx] };
            let scf_crc = if mpeg1 && br < if mono { 56 } else { 112 } { 2 } else { 4 };
            if self.record {
                out.push(ServiceEvent::Encoded { data: f.clone(), aac: false });
            }
            if let Some((xpad, fpad)) = mp2_pad(&f, scf_crc) {
                let xpad = xpad.to_vec();
                self.handle_pad(&xpad, false, fpad, out);
            }
            self.stats.audio_bytes += f.len() as u64;
            if self.pad_only {
                continue;
            }
            let info = if let Kind::Mp2 { dec, .. } = &mut self.kind { dec.decode(&f, &mut self.pcm) } else { None };
            match info {
                Some(info) => {
                    let fmt = AudioFormat {
                        codec: "MP2".into(),
                        sample_rate: info.sample_rate,
                        channels: info.channels,
                        sbr: false,
                        ps: false,
                        stereo: info.channels == 2,
                    };
                    if fmt != self.format || self.announce_format {
                        self.announce_format = false;
                        self.format = fmt.clone();
                        out.push(ServiceEvent::Format(fmt));
                    }
                    self.stats.au_ok += 1;
                    self.emit_pcm(info.sample_rate, info.channels, out);
                }
                None => {
                    self.stats.au_errors += 1;
                    self.stats.decode_errors += 1;
                }
            }
        }
    }
}

/// Superframes cut for another bitrate; the counts go on (the page reads a
/// station with frames but no audio unit counted as one sending no audio).
fn new_superframes(sf: &mut SuperframeDecoder, bitrate: u16) {
    let stats = sf.stats;
    *sf = SuperframeDecoder::new(bitrate);
    sf.stats = stats;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One unit (1920 samples, stereo) of a tone of `f` Hz at 48 kHz.
    fn tone(f: f32, amplitude: f32) -> Vec<f32> {
        (0..1920)
            .flat_map(|i| {
                let v = amplitude * (2.0 * std::f32::consts::PI * f * i as f32 / 48_000.0).sin();
                [v, v]
            })
            .collect()
    }

    #[test]
    fn a_whistle_at_the_top_of_the_band_is_told_from_programme() {
        assert!(whistle(&tone(10_000.0, 0.9), 2));
        assert!(!whistle(&tone(1_000.0, 0.9), 2));
        // programme: most of it low, some of it bright
        let low = tone(150.0, 0.6);
        let mid = tone(2_500.0, 0.2);
        let top = tone(11_000.0, 0.1);
        let mix: Vec<f32> = (0..low.len()).map(|i| low[i] + mid[i] + top[i]).collect();
        assert!(!whistle(&mix, 2));
        assert!(!whistle(&[0.0; 3840], 2));
    }

    fn bitrate(a: &AudioDecoder) -> u16 {
        match &a.kind {
            Kind::DabPlus { sf, .. } => sf.bitrate(),
            Kind::Mp2 { .. } => 0,
        }
    }

    #[test]
    fn a_changed_sub_channel_keeps_the_audio_unit_counts() {
        let mut a = AudioDecoder::new(true, 96);
        if let Kind::DabPlus { sf, .. } = &mut a.kind {
            sf.stats.au_ok = 500;
            sf.stats.au_errors = 3;
        }
        a.restart_frames(64);
        assert_eq!(bitrate(&a), 64);
        let st = a.dabplus_stats().unwrap();
        assert_eq!((st.au_ok, st.au_errors), (500, 3));
    }

    #[test]
    fn a_stream_with_the_sub_channel_at_another_size_is_followed() {
        // 192 kbit/s by the FIC, 136 in the stream (shrunk 15 CIFs early)
        let mut a = AudioDecoder::new(true, 192);
        let mut out = Vec::new();
        a.push(&[0u8; 136 * 3], &mut out);
        assert_eq!(bitrate(&a), 136);
        a.push(&[0u8; 100], &mut out);
        assert_eq!(bitrate(&a), 136, "not a size of DAB+ frames");
        a.restart_frames(136);
        assert_eq!(bitrate(&a), 136);
    }
}
