//! OFDM demodulator for DAB transmission mode I.
//!
//! The demodulator pulls baseband samples from a [`SampleSource`], acquires
//! frame synchronisation using the null symbol, the phase reference symbol
//! (time and integer frequency offset) and the cyclic prefix (fractional
//! frequency offset), and produces soft bits of the FIC and the MSC for every
//! transmission frame.

use crate::consts::*;
use num_complex::Complex32;
use rustfft::{Fft, FftPlanner};
use std::f32::consts::PI;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Blocking source of baseband samples at 2.048 MS/s.
pub trait SampleSource {
    /// Fill `buf` completely; return `false` when the stream has ended.
    fn read(&mut self, buf: &mut [Complex32]) -> bool;
}

/// Output of one demodulated transmission frame.
pub struct Frame {
    /// FIC soft bits (3 symbols).
    pub fic: Vec<i8>,
    /// MSC soft bits (72 symbols = 4 CIFs).
    pub msc: Vec<i8>,
    /// FFT of the null symbol in bin order (used by the TII decoder).
    pub null_fft: Vec<Complex32>,
    pub snr_db: f32,
    /// The SNR of this frame as shown (`shown_noise`, at most `mer_db`), not smoothed.
    pub snr_shown_db: f32,
    /// The SNR the points of the FIC symbols show (`mer_db`).
    pub mer_db: f32,
    /// The SNR of the null symbol without its TII carriers (`shown_noise`).
    pub null_db: f32,
    pub freq_offset_hz: f32,
    /// Average power spectrum of the frame (bin order) if requested.
    pub spectrum: Option<Vec<f32>>,
    /// Power spectrum of the null symbol (bin order) if requested.
    pub null_spectrum: Option<Vec<f32>>,
    /// DQPSK points (differential products of a few symbols, normalised to
    /// their mean amplitude) if the spectrum was requested.
    pub constellation: Option<Vec<Complex32>>,
    /// Smoothed power delay profile (T_U taps from the start of the FFT
    /// window), the window advance and the noise power of one tap, if requested.
    pub impulse: Option<(Vec<f32>, usize, f32)>,
    /// The MSC symbols demodulated (MscSymbols): the others are zeros.
    pub msc_mask: [u64; 2],
}

/// The fourth powers (by carrier, -768..-1, 1..768) of carriers SRO_SPAN
/// apart, one times the other conjugated, summed: their phase is four times
/// the phase slope over SRO_SPAN carriers.
fn span_product(w: &[Complex32]) -> Complex32 {
    let mut acc = Complex32::new(0.0, 0.0);
    for (i, wi) in w.iter().enumerate().skip(SRO_SPAN) {
        let j = if !(K / 2..K / 2 + SRO_SPAN).contains(&i) {
            i - SRO_SPAN
        } else if i + 1 < K / 2 + SRO_SPAN {
            // (across the missing carrier 0: one closer in the list)
            i - SRO_SPAN + 1
        } else {
            // (its partner would be carrier 0)
            continue;
        };
        acc += wi * w[j].conj();
    }
    acc
}

/// Turns carrier k of a symbol by `step` times k (`active`: the bins of the
/// carriers -768..-1, 1..768 in this order).
fn derotate(y: &mut [Complex32], active: &[usize], step: f32) {
    let d = Complex32::from_polar(1.0, step);
    let mut r = Complex32::from_polar(1.0, -step * (K / 2) as f32);
    for (i, &bin) in active.iter().enumerate() {
        if i == K / 2 {
            // (no carrier 0)
            r *= d;
        }
        y[bin] *= r;
        r *= d;
    }
}

/// Symbols of the frame whose points make the constellation (MSC symbols);
/// every fourth carrier of them.
const CONSTELLATION_SYMBOLS: [usize; 3] = [5, 30, 60];

/// Which of the 72 MSC symbols of a frame are demodulated (Demodulator::msc_symbols).
pub struct MscSymbols([std::sync::atomic::AtomicU64; 2]);

impl MscSymbols {
    pub fn all() -> Self {
        MscSymbols([std::sync::atomic::AtomicU64::new(u64::MAX), std::sync::atomic::AtomicU64::new(u64::MAX)])
    }

    /// The symbols that carry the CUs of these sub-channels ((start, size) in
    /// CUs) in each of the four CIFs; `all`: every symbol (an ETI recording).
    pub fn set(&self, subchannels: impl Iterator<Item = (usize, usize)>, all: bool) {
        let mut m = [0u64; 2];
        if all {
            m = [u64::MAX; 2];
        } else {
            const PER_CIF: usize = MSC_SYMBOLS / CIFS_PER_FRAME;
            const CUS_PER_SYMBOL: usize = BITS_PER_SYMBOL / CU_BITS;
            for (start, size) in subchannels.filter(|&(_, n)| n > 0) {
                let (first, last) = (start / CUS_PER_SYMBOL, ((start + size - 1) / CUS_PER_SYMBOL).min(PER_CIF - 1));
                for c in 0..CIFS_PER_FRAME {
                    for s in first..=last {
                        let i = c * PER_CIF + s;
                        m[i / 64] |= 1 << (i % 64);
                    }
                }
            }
        }
        self.0[0].store(m[0], Ordering::Relaxed);
        self.0[1].store(m[1], Ordering::Relaxed);
    }

    /// All the symbols of a sub-channel were demodulated in a frame of this
    /// mask (a decoder started after it was made waits for the next frame).
    pub fn covers(mask: &[u64; 2], start: usize, size: usize) -> bool {
        const PER_CIF: usize = MSC_SYMBOLS / CIFS_PER_FRAME;
        const CUS_PER_SYMBOL: usize = BITS_PER_SYMBOL / CU_BITS;
        if size == 0 {
            return true;
        }
        let (first, last) = (start / CUS_PER_SYMBOL, ((start + size - 1) / CUS_PER_SYMBOL).min(PER_CIF - 1));
        (0..CIFS_PER_FRAME).all(|c| {
            (first..=last).all(|s| {
                let i = c * PER_CIF + s;
                (mask[i / 64] >> (i % 64)) & 1 == 1
            })
        })
    }

    /// Every symbol.
    pub fn is_all(mask: &[u64; 2]) -> bool {
        mask[0] == u64::MAX && mask[1] & ((1 << (MSC_SYMBOLS - 64)) - 1) == (1 << (MSC_SYMBOLS - 64)) - 1
    }

    fn load(&self) -> [u64; 2] {
        [self.0[0].load(Ordering::Relaxed), self.0[1].load(Ordering::Relaxed)]
    }
}

/// Events of the demodulator.
pub trait FrameSink {
    fn frame(&mut self, frame: &Frame);
    /// Synchronisation state changed. `signal` tells whether a null symbol was seen.
    fn sync_state(&mut self, synced: bool, signal: bool);
    /// Signal to noise ratio seen in the depth of the null symbol inside the
    /// channel, also without synchronisation (reported before `sync_state`
    /// while acquiring).
    fn null_depth(&mut self, _snr_db: f32) {}
    /// Called regularly when no frame could be produced, allows the caller to stop.
    fn idle(&mut self) {}
    /// Spectrum while not synchronised (empty channel, no DAB signal).
    fn spectrum(&mut self, _spectrum: &[f32], _freq_offset: f32) {}
}

/// Advance of the FFT window into the guard interval (protects against pre-echoes).
fn window_advance() -> usize {
    use std::sync::OnceLock;
    static V: OnceLock<usize> = OnceLock::new();
    *V.get_or_init(|| std::env::var("MAGICDAB_ADV").ok().and_then(|v| v.parse().ok()).unwrap_or(48))
}
/// Maximum integer carrier offset searched during acquisition (+-35 kHz).
const MAX_CARRIER_OFFSET: i32 = 35;
/// The frequency correction stays this close to the tuned frequency (a tuner
/// is off by tens of ppm, under 30 kHz in Band III). Without a limit, each
/// acquisition moved it by up to MAX_CARRIER_OFFSET more and the tracking
/// followed: on an empty channel it wandered off to a neighbouring multiplex
/// folded into the band (a HackRF at 2.048 MS/s shows the one 1.712 MHz up
/// at -336 kHz) and the channel got that ensemble.
const MAX_NCO_HZ: f32 = (MAX_CARRIER_OFFSET + 5) as f32 * CARRIER_SPACING;
/// Smoothing of the soft bit reference level (per symbol, about 8 frames).
const SOFT_REF_ALPHA: f32 = 1.0 / 600.0;
/// Weak multiplexes (weak_sync): the null symbol level against the frame's
/// accepted for acquisition (1 dB deep), and the strongest tap of the impulse
/// response over the median one that keeps the synchronisation without a null
/// symbol (noise alone: about 11; a multiplex at -10 dB SNR: about 150).
const NULL_WEAK: f32 = 0.8;
const SYNC_CIR_RATIO: f32 = 30.0;

/// Sample clock offset: the weight of a frame's measurement in the average
/// (a clock's offset hardly moves: about 5 s, which keeps the noise of a weak
/// signal and the walk of a single frequency network out), the offset from
/// which it is corrected and the one under which that stops again, the
/// agreement of the frames (length of their average against the average of
/// their lengths) needed for it and under which it stops, and the largest
/// offset corrected (300 ppm, in radians per carrier and symbol:
/// 2 pi T_S 300e-6 / T_U).
const SRO_AVG_GAIN: f32 = 0.02;
const SRO_ON_PPM: f32 = 20.0;
const SRO_OFF_PPM: f32 = 10.0;
const SRO_ON_AGREE: f32 = 0.95;
const SRO_OFF_AGREE: f32 = 0.9;
/// Frames under this SNR (dB) are not measured: a weak signal's phases are
/// mostly noise, and the vectors of its frames, as long as the good ones, turn
/// the average by tens of ppm before the agreement drops (a multiplex at 2 dB
/// SNR: the average went from -4 to +29 ppm at an agreement of 0.9). The
/// clock is the same on every channel: what a strong one measured stays.
const SRO_MIN_SNR_DB: f32 = 10.0;
/// Frames measured before the correction may start (about 5 s, the span of the average).
const SRO_SETTLE_FRAMES: u32 = 50;
const SRO_MAX: f32 = 2.0 * PI * T_S as f32 * 300e-6 / T_U as f32;
/// Carriers between the two of a pair the slope is measured over: the phase
/// between neighbours is far too small against the noise; at 300 ppm four
/// times the phase over 128 carriers is 1.2 radians, clear of pi.
const SRO_SPAN: usize = 128;

struct SampleBuffer {
    data: Vec<Complex32>,
    start: usize,
    end: usize,
    // numerically controlled oscillator for frequency correction
    phasor: Complex32,
    step: Complex32,
    nco_freq: f32,
    since_norm: usize,
    /// Time spent on the frequency correction (profile).
    mix_time: Duration,
}

impl SampleBuffer {
    fn new() -> Self {
        SampleBuffer {
            data: vec![Complex32::new(0.0, 0.0); 4 * T_F],
            start: 0,
            end: 0,
            phasor: Complex32::new(1.0, 0.0),
            step: Complex32::new(1.0, 0.0),
            nco_freq: 0.0,
            since_norm: 0,
            mix_time: Duration::ZERO,
        }
    }

    fn available(&self) -> usize {
        self.end - self.start
    }

    fn set_frequency(&mut self, hz: f32) {
        self.nco_freq = hz;
        let w = -2.0 * PI * hz / SAMPLE_RATE as f32;
        self.step = Complex32::new(w.cos(), w.sin());
    }

    /// Make sure at least `n` samples are buffered, reading from `src`.
    fn fill(&mut self, src: &mut dyn SampleSource, n: usize) -> bool {
        if self.available() >= n {
            return true;
        }
        if self.start + n > self.data.len() {
            self.data.copy_within(self.start..self.end, 0);
            self.end -= self.start;
            self.start = 0;
            if n > self.data.len() {
                self.data.resize(n, Complex32::new(0.0, 0.0));
            }
        }
        let need = n - self.available();
        let from = self.end;
        if !src.read(&mut self.data[from..from + need]) {
            return false;
        }
        // frequency correction
        let t = Instant::now();
        let mut ph = self.phasor;
        let step = self.step;
        for s in self.data[from..from + need].iter_mut() {
            *s *= ph;
            ph *= step;
            self.since_norm += 1;
            if self.since_norm >= 4096 {
                ph /= ph.norm();
                self.since_norm = 0;
            }
        }
        self.phasor = ph;
        self.end += need;
        self.mix_time += t.elapsed();
        true
    }

    fn slice(&self, offset: usize, len: usize) -> &[Complex32] {
        &self.data[self.start + offset..self.start + offset + len]
    }

    fn consume(&mut self, n: usize) {
        self.start = (self.start + n).min(self.end);
    }

    fn clear(&mut self) {
        self.start = 0;
        self.end = 0;
    }
}

/// Where the demodulator's time goes (MAGICDAB_PROFILE=1: a log line every
/// 10 s, MAGICDAB_PROFILE=N: every N s; in % of one processor), to find what
/// is too slow on small computers.
#[derive(Default)]
struct Profile {
    on: bool,
    /// Seconds between the log lines.
    every: u64,
    fft: Duration,
    setup: Duration,
    chest: Duration,
    symbols: Duration,
    tail: Duration,
    sink: Duration,
    track: Duration,
    acquire: Duration,
    frames: u32,
    acquisitions: u32,
    since: Option<Instant>,
}

impl Profile {
    fn report(&mut self, mix: &mut Duration) {
        let since = *self.since.get_or_insert_with(Instant::now);
        let wall = since.elapsed();
        if wall < Duration::from_secs(self.every) {
            return;
        }
        let pc = |d: Duration| 100.0 * d.as_secs_f64() / wall.as_secs_f64();
        log::info!(
            "OFDM profile, % of a processor: mix {:.1}, fft {:.1}, frame setup {:.1}, channel estimate {:.1}, symbols {:.1}, after symbols {:.1}, timing {:.1}, acquisition {:.1} ({} times); decoders {:.1}; {} frames",
            pc(*mix),
            pc(self.fft),
            pc(self.setup),
            pc(self.chest),
            pc(self.symbols),
            pc(self.tail),
            pc(self.track),
            pc(self.acquire),
            self.acquisitions,
            pc(self.sink),
            self.frames
        );
        *mix = Duration::ZERO;
        *self = Profile { on: true, every: self.every, since: Some(Instant::now()), ..Default::default() };
    }
}

pub struct OfdmDemodulator {
    prof: Profile,
    fft: Arc<dyn Fft<f32>>,
    ifft: Arc<dyn Fft<f32>>,
    scratch: Vec<Complex32>,
    prs: Vec<Complex32>,
    /// (QPSK symbol index n, FFT bin) of the frequency deinterleaving, in
    /// the order of the bins: the soft bits are computed walking the carriers
    /// in memory order (cache friendly, which small ARM cores need) and
    /// written to their deinterleaved place.
    deinterleave: Vec<(usize, usize)>,
    /// Active carrier bins.
    active: Vec<usize>,
    buf: SampleBuffer,
    synced: bool,
    lost_counter: u32,
    /// Frames since the synchronisation was acquired (tracking settles first).
    frames_synced: u32,
    /// SNR of the last frame alone (dB), `snr` is its smoothed value.
    frame_snr: f32,
    /// The powers of the bins of the null symbol (shown_noise's scratch).
    null_powers: Vec<f32>,
    snr: f32,
    soft_ref: f32,
    soft_mode: u8,
    snr_mode: u8,
    /// Smoothed received power per carrier (indexed by FFT bin).
    carrier_power: Vec<f32>,
    /// Smoothed noise power per carrier from the null symbol.
    noise_power: f32,
    /// Differential products of the current symbol (indexed by FFT bin).
    zbuf: Vec<Complex32>,
    /// Remove the common phase error of every symbol (tuner phase noise).
    cpe: bool,
    /// Correct the sample clock offset. A receiver whose clock is off by
    /// some ppm (a HackRF 58 ppm: 10.5 kHz at 180 MHz) takes its symbols
    /// a little earlier or later each time; the FFT turns the drift into a
    /// phase slope over the carriers that grows symbol by symbol (between
    /// two symbols +-20 degrees at the edges, the constellation smeared into
    /// arcs, and much more against the channel estimate late in a frame).
    sro: bool,
    /// The slope corrected (radians per carrier and symbol, symbol l of a
    /// frame turned by -l times it), the residual one of the frame (fourth
    /// powers of carriers SRO_SPAN apart, summed), the fourth powers of the
    /// symbol by carrier and the offset last logged (ppm).
    sro_slope: f32,
    /// The frames' measurements of the clock's slope (span products turned by
    /// the slope corrected), averaged over seconds, the average of their
    /// lengths, and whether it is corrected at all.
    sro_avg: Complex32,
    sro_len: f32,
    sro_frames: u32,
    sro_on: bool,
    /// A fixed correction (ppm, MAGICDAB_SRO_PPM) instead of the measured one, for comparisons.
    sro_fixed: Option<f32>,
    sro_acc: Complex32,
    sro_w4: Vec<Complex32>,
    sro_logged: f32,
    /// Channel impulse response of the current phase reference symbol.
    cir: Vec<Complex32>,
    /// Spectrum of the null symbol for the noise floor (the window of
    /// NOISE_BACK; the frame's `null_fft` is that of TII, null_window_back).
    null_noise: Vec<Complex32>,
    /// Smoothed power delay profile (aligned to the FFT window).
    pdp: Vec<f32>,
    pdp_frames: u32,
    /// Timing drift from symbol to symbol (radians per carrier and symbol,
    /// the sample clock against the transmitter's), learnt from the data
    /// symbols of coherent detection, and how many frames it is learnt from.
    trate: f32,
    trate_frames: u32,
    /// Frames in a row whose drift was far from the one learnt.
    trate_far: u32,
    /// Coherent outputs with their decided phases taken off (timing_residual).
    resid: Vec<Complex32>,
    /// Null symbol power of every carrier, averaged over frames, and the noise
    /// power of every carrier made of it (the shape across the band at the
    /// level of `noise_power`: interference or a filter edge on some carriers).
    cnoise: Vec<f32>,
    s2c: Vec<f32>,
    /// Window shift applied after the current frame (keeps `pdp` aligned).
    pdp_shift: i32,
    /// Power delay profile shown in the signal view: of every frame (`pdp`
    /// follows the channel estimate, coherent mode only), aligned the same way.
    view_pdp: Vec<f32>,
    view_frames: u32,
    view_shift: i32,
    /// Channel estimate per FFT bin from the phase reference symbol.
    hest: Vec<Complex32>,
    /// Matched filter outputs of the previous / current symbol (coherent mode).
    cprev: Vec<Complex32>,
    ccur: Vec<Complex32>,
    /// Phase of the phase reference symbol in multiples of pi/4 per FFT bin.
    prs_m: Vec<u8>,
    /// Symbols demodulated coherently / differentially (statistics).
    pub coherent_symbols: u64,
    pub differential_symbols: u64,
    pub spectrum_requested: Arc<AtomicBool>,
    /// The MSC symbols (bit i: symbol i of the 72) whose bits someone uses
    /// (the receiver's sub-channel decoders, receiver.rs): the others are
    /// not demodulated, their bits stay erased (zeros). All by default.
    pub msc_symbols: Arc<MscSymbols>,
    symbols: Vec<Vec<Complex32>>,
    frame: Frame,
    /// Short time spectra for the power envelope inside the channel (acquisition).
    env_fft: Arc<dyn Fft<f32>>,
    env_win: Vec<f32>,
    env_bins: Vec<usize>,
    env_buf: Vec<Complex32>,
    env_scratch: Vec<Complex32>,
}

/// Envelope of the power inside the channel: 256 point spectra every 64 samples.
const ENV_N: usize = 256;
const ENV_HOP: usize = 64;

impl Default for OfdmDemodulator {
    fn default() -> Self {
        Self::new()
    }
}

impl OfdmDemodulator {
    pub fn new() -> Self {
        let mut planner = FftPlanner::new();
        let fft = planner.plan_fft_forward(T_U);
        let ifft = planner.plan_fft_inverse(T_U);
        let scratch_len = fft.get_inplace_scratch_len().max(ifft.get_inplace_scratch_len());
        let env_fft = planner.plan_fft_forward(ENV_N);
        let env_scratch = vec![Complex32::new(0.0, 0.0); env_fft.get_inplace_scratch_len()];
        // bins of 8 kHz within ±768 kHz, without the DC offset of the tuner
        let edge = (K / 2 * ENV_N / T_U) as i32;
        let env_bins = (2..=edge).flat_map(|k| [k as usize, ENV_N - k as usize]).collect();
        let mut deinterleave: Vec<(usize, usize)> = frequency_interleaver().into_iter().map(carrier_bin).enumerate().collect();
        deinterleave.sort_by_key(|&(_, bin)| bin);
        let active = carriers().map(carrier_bin).collect();
        OfdmDemodulator {
            prof: {
                let n: u64 = std::env::var("MAGICDAB_PROFILE").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
                Profile { on: n > 0, every: if n > 1 { n } else { 10 }, ..Default::default() }
            },
            fft,
            ifft,
            scratch: vec![Complex32::new(0.0, 0.0); scratch_len],
            prs: prs_bins(),
            deinterleave,
            active,
            buf: SampleBuffer::new(),
            synced: false,
            lost_counter: 0,
            frames_synced: 0,
            frame_snr: 0.0,
            null_powers: Vec::new(),
            snr: 0.0,
            soft_ref: 0.0,
            snr_mode: std::env::var("MAGICDAB_SNRMODE").ok().and_then(|v| v.parse().ok()).unwrap_or(0),
            carrier_power: vec![0.0; T_U],
            noise_power: 0.0,
            zbuf: vec![Complex32::new(0.0, 0.0); T_U],
            cpe: std::env::var("MAGICDAB_CPE").map(|v| v != "0").unwrap_or(true),
            sro: std::env::var("MAGICDAB_SRO").map(|v| v != "0").unwrap_or(true),
            sro_slope: 0.0,
            sro_avg: Complex32::new(0.0, 0.0),
            sro_len: 0.0,
            sro_frames: 0,
            sro_fixed: std::env::var("MAGICDAB_SRO_PPM").ok().and_then(|v| v.parse().ok()),
            sro_on: false,
            sro_acc: Complex32::new(0.0, 0.0),
            sro_w4: vec![Complex32::new(0.0, 0.0); K],
            sro_logged: 0.0,
            soft_mode: std::env::var("MAGICDAB_SOFTMODE").ok().and_then(|v| v.parse().ok()).unwrap_or(3),
            cir: vec![Complex32::new(0.0, 0.0); T_U],
            null_noise: vec![Complex32::new(0.0, 0.0); T_U],
            pdp: vec![0.0; T_U],
            pdp_frames: 0,
            trate: 0.0,
            trate_frames: 0,
            trate_far: 0,
            resid: vec![Complex32::new(0.0, 0.0); T_U],
            cnoise: vec![0.0; T_U],
            s2c: vec![0.0; T_U],
            pdp_shift: 0,
            view_pdp: vec![0.0; T_U],
            view_frames: 0,
            view_shift: 0,
            hest: vec![Complex32::new(0.0, 0.0); T_U],
            cprev: vec![Complex32::new(0.0, 0.0); T_U],
            ccur: vec![Complex32::new(0.0, 0.0); T_U],
            prs_m: {
                let mut m = vec![0u8; T_U];
                for k in carriers() {
                    m[carrier_bin(k)] = (2 * prs_phase_quadrant(k)) as u8;
                }
                m
            },
            coherent_symbols: 0,
            differential_symbols: 0,
            spectrum_requested: Arc::new(AtomicBool::new(false)),
            msc_symbols: Arc::new(MscSymbols::all()),
            symbols: vec![vec![Complex32::new(0.0, 0.0); T_U]; 2],
            frame: Frame {
                fic: vec![0; FIC_BITS],
                msc: vec![0; MSC_SYMBOLS * BITS_PER_SYMBOL],
                null_fft: vec![Complex32::new(0.0, 0.0); T_U],
                msc_mask: [u64::MAX; 2],
                snr_db: 0.0,
                snr_shown_db: 0.0,
                mer_db: 0.0,
                null_db: 0.0,
                freq_offset_hz: 0.0,
                spectrum: None,
                null_spectrum: None,
                constellation: None,
                impulse: None,
            },
            env_fft,
            env_win: (0..ENV_N).map(|i| 0.5 - 0.5 * (2.0 * PI * i as f32 / ENV_N as f32).cos()).collect(),
            env_bins,
            env_buf: vec![Complex32::new(0.0, 0.0); ENV_N],
            env_scratch,
        }
    }

    pub fn frequency_offset(&self) -> f32 {
        self.buf.nco_freq
    }

    /// Reset synchronisation, e.g. after retuning.
    pub fn reset(&mut self) {
        self.synced = false;
        self.buf.clear();
        self.buf.set_frequency(0.0);
        self.lost_counter = 0;
        self.frames_synced = 0;
        self.snr = 0.0;
        self.soft_ref = 0.0;
        self.carrier_power.iter_mut().for_each(|p| *p = 0.0);
        self.noise_power = 0.0;
        self.pdp_frames = 0;
        self.pdp_shift = 0;
        self.view_frames = 0;
        // (the clock's average stays: the same clock on every channel)
        self.sro_acc = Complex32::new(0.0, 0.0);
    }

    /// Run until the source ends or `stop` is set.
    pub fn run(&mut self, src: &mut dyn SampleSource, sink: &mut dyn FrameSink, stop: &AtomicBool) {
        while !stop.load(Ordering::Relaxed) {
            let ok = if self.synced {
                self.process_frame(src, sink)
            } else {
                let t = Instant::now();
                let ok = self.acquire(src, sink);
                self.prof.acquire += t.elapsed();
                self.prof.acquisitions += 1;
                ok
            };
            if !ok {
                break;
            }
            if self.prof.on {
                self.prof.report(&mut self.buf.mix_time);
            }
        }
    }

    /// The residual phase slope of the frame into the average, and the average
    /// into the slope corrected.
    fn update_sro(&mut self, freq_offset_hz: f32) {
        let acc = std::mem::replace(&mut self.sro_acc, Complex32::new(0.0, 0.0));
        if let Some(ppm) = self.sro_fixed {
            self.sro_on = ppm != 0.0;
            self.sro_slope = 2.0 * PI * T_S as f32 * ppm * 1e-6 / T_U as f32;
            return;
        }
        if !self.sro || acc.norm() <= 0.0 || self.snr < SRO_MIN_SNR_DB {
            return;
        }
        // The clock's slope, measured: the one corrected this frame plus what is
        // left. Averaged as vectors over seconds, so a weak signal's frames, whose
        // phases are mostly noise, cancel out instead of walking it, and corrected
        // only for a clock clearly off (a HackRF: 58 ppm) the frames agree on.
        // Followed frame by frame (a strong single frequency network walked it by
        // +-15 ppm, a weak multiplex by far more), the later symbols of a frame
        // were turned against its start: a ring for a constellation, MER 6 dB
        // instead of 11 to 19 and the weak multiplex not decoded at all.
        let to_ppm = |slope: f32| slope * T_U as f32 / (2.0 * PI * T_S as f32) * 1e6;
        let span = (4 * SRO_SPAN) as f32;
        let total = acc * Complex32::from_polar(1.0, span * self.sro_slope);
        self.sro_avg += (total - self.sro_avg) * SRO_AVG_GAIN;
        self.sro_len += (total.norm() - self.sro_len) * SRO_AVG_GAIN;
        let slope = self.sro_avg.arg() / span;
        let ppm = to_ppm(slope);
        let agree = self.sro_avg.norm() / self.sro_len.max(1e-20);
        // (a few frames always agree: not before the average spans its seconds)
        self.sro_frames = self.sro_frames.saturating_add(1);
        self.sro_on = if self.sro_on {
            ppm.abs() >= SRO_OFF_PPM && agree >= SRO_OFF_AGREE
        } else {
            ppm.abs() >= SRO_ON_PPM && agree >= SRO_ON_AGREE && self.sro_frames >= SRO_SETTLE_FRAMES
        };
        self.sro_slope = if self.sro_on { slope.clamp(-SRO_MAX, SRO_MAX) } else { 0.0 };
        if std::env::var("SRODEBUG").is_ok() {
            eprintln!(
                "SRO frame {:+.1} avg {ppm:+.1} ppm agree {agree:.3} on {} offset {freq_offset_hz:+.0} Hz snr {:.1}",
                to_ppm(total.arg() / span),
                self.sro_on,
                self.snr
            );
        }
        let shown = if self.sro_on { ppm } else { 0.0 };
        if (shown - self.sro_logged).abs() >= 5.0 {
            self.sro_logged = shown;
            if self.sro_on {
                log::info!("sample clock off by about {ppm:+.0} ppm: corrected");
            } else {
                log::info!("sample clock correction off (within {SRO_OFF_PPM:.0} ppm or not measurable)");
            }
        }
    }

    fn fft_window(&mut self, offset: usize, out_idx: usize) {
        let t = Instant::now();
        let s = self.buf.slice(offset, T_U);
        let out = &mut self.symbols[out_idx];
        out.copy_from_slice(s);
        self.fft.process_with_scratch(out, &mut self.scratch);
        self.prof.fft += t.elapsed();
    }

    /// Search the null symbol, estimate integer frequency offset and timing.
    fn acquire(&mut self, src: &mut dyn SampleSource, sink: &mut dyn FrameSink) -> bool {
        let need = T_F + T_NULL + T_S;
        if !self.buf.fill(src, need) {
            return false;
        }
        if self.spectrum_requested.load(Ordering::Relaxed) {
            // average spectrum of the raw samples (channel without a DAB signal)
            const N: usize = 16;
            let mut acc = vec![0f32; T_U];
            for k in 0..N {
                self.fft_window(k * (need - T_U) / N, 1);
                for (a, v) in acc.iter_mut().zip(self.symbols[1].iter()) {
                    *a += v.norm_sqr() / N as f32;
                }
            }
            sink.spectrum(&acc, self.buf.nco_freq);
        }
        // Power inside the channel (±768 kHz): neighbouring channels and the
        // products of an overloaded tuner outside it do not fill the null symbol.
        let hops = (need - ENV_N) / ENV_HOP;
        let mut pw = vec![0f32; hops];
        let data = self.buf.slice(0, need);
        for (h, p) in pw.iter_mut().enumerate() {
            let s = &data[h * ENV_HOP..h * ENV_HOP + ENV_N];
            for ((o, v), w) in self.env_buf.iter_mut().zip(s).zip(&self.env_win) {
                *o = v * w;
            }
            self.env_fft.process_with_scratch(&mut self.env_buf, &mut self.env_scratch);
            *p = self.env_bins.iter().map(|&k| self.env_buf[k].norm_sqr()).sum();
        }
        let mean = pw.iter().sum::<f32>() / hops as f32;
        // windows of the spectra that fit into the null symbol (96 samples to spare)
        let wlen = (T_NULL - ENV_N) / ENV_HOP + 1;
        let spare = T_NULL - ((wlen - 1) * ENV_HOP + ENV_N);
        let search = (T_F / ENV_HOP).min(hops - wlen - (T_S / ENV_HOP) - 1);
        let mut acc: f32 = pw[..wlen].iter().sum();
        let mut best = (acc, 0usize);
        for i in 1..search {
            acc += pw[i + wlen - 1] - pw[i - 1];
            if acc < best.0 {
                best = (acc, i);
            }
        }
        let null_level = best.0 / wlen as f32;
        // (S + N) / N between the frame and its null symbol
        if null_level > 0.0 && mean > null_level {
            sink.null_depth(10.0 * (mean / null_level - 1.0).log10());
        } else {
            sink.null_depth(-30.0);
        }
        // A null symbol at least 3 dB deep; down to 1 dB (a multiplex at about
        // -6 dB SNR) when weak signals are acquired too, then the phase reference
        // symbol has to stand out more clearly below.
        let shallow = weak_sync() && null_level > 0.5 * mean;
        if mean <= 0.0 || null_level > if weak_sync() { NULL_WEAK } else { 0.5 } * mean {
            // no DAB signal (no null symbol)
            sink.sync_state(false, false);
            sink.idle();
            self.buf.consume(T_F);
            return true;
        }
        let null_start = (best.1 * ENV_HOP).saturating_sub(spare / 2);

        // PRS spectrum
        let prs_off = null_start + T_NULL + T_G - window_advance();
        self.fft_window(prs_off, 0);

        // integer carrier offset by differential correlation with the reference
        let y = &self.symbols[0];
        let mut best_m = 0i32;
        let mut best_c = 0f32;
        let mut sum_c = 0f32;
        for m in -MAX_CARRIER_OFFSET..=MAX_CARRIER_OFFSET {
            let mut c = Complex32::new(0.0, 0.0);
            for k in carriers() {
                if k == -1 || k == 768 {
                    continue;
                }
                let k2 = if k == -1 { 1 } else { k + 1 };
                let r = self.prs[carrier_bin(k2)] * self.prs[carrier_bin(k)].conj();
                let b1 = ((k + m).rem_euclid(T_U as i32)) as usize;
                let b2 = ((k2 + m).rem_euclid(T_U as i32)) as usize;
                let d = y[b2] * y[b1].conj();
                c += d * r.conj();
            }
            let v = c.norm();
            sum_c += v;
            if v > best_c {
                best_c = v;
                best_m = m;
            }
        }
        let avg_c = (sum_c - best_c) / (2 * MAX_CARRIER_OFFSET) as f32;
        if best_c < if shallow { 4.0 } else { 3.0 } * avg_c {
            sink.sync_state(false, true);
            sink.idle();
            self.buf.consume(T_F);
            return true;
        }
        if best_m != 0 {
            let f = self.buf.nco_freq + best_m as f32 * CARRIER_SPACING;
            // (not past what a tuner is off: the search starts again from the tuned frequency)
            self.buf.set_frequency(if f.abs() > MAX_NCO_HZ { 0.0 } else { f });
            // samples in the buffer were corrected with the old frequency
            self.buf.clear();
            return true;
        }

        // fine timing from the channel impulse response
        let tau = self.impulse_response_peak();
        let start = null_start as i64 + tau as i64 - window_advance() as i64;
        if start < 0 {
            self.buf.consume(T_F);
            return true;
        }
        self.buf.consume(start as usize);
        self.synced = true;
        self.lost_counter = 0;
        self.frames_synced = 0;
        self.pdp_frames = 0;
        self.pdp_shift = 0;
        self.view_frames = 0;
        sink.sync_state(true, true);
        true
    }

    /// Position (samples, may be negative) of the strongest path of the
    /// channel impulse response computed from `symbols[0]` (PRS spectrum).
    fn impulse_response_peak(&mut self) -> i32 {
        let mut h = std::mem::take(&mut self.cir);
        h.iter_mut().for_each(|v| *v = Complex32::new(0.0, 0.0));
        for &b in &self.active {
            h[b] = self.symbols[0][b] * self.prs[b].conj();
        }
        self.ifft.process_with_scratch(&mut h, &mut self.scratch);
        let mut best = (0f32, 0usize);
        for (i, v) in h.iter().enumerate() {
            let p = v.norm_sqr();
            if p > best.0 {
                best = (p, i);
            }
        }
        if std::env::var("CIRDEBUG").is_ok() {
            // strongest peaks (positions relative to the window start)
            let mut peaks: Vec<(f32, i32)> =
                h.iter().enumerate().map(|(i, v)| (v.norm_sqr(), if i >= T_U / 2 { i as i32 - T_U as i32 } else { i as i32 })).collect();
            peaks.sort_by(|a, b| b.0.total_cmp(&a.0));
            let mut shown: Vec<(f32, i32)> = Vec::new();
            for p in peaks {
                if shown.iter().all(|s| (s.1 - p.1).abs() > 6) {
                    shown.push(p);
                }
                if shown.len() == 4 {
                    break;
                }
            }
            eprintln!(
                "CIR {}",
                shown.iter().map(|(p, i)| format!("{}:{:.1}dB", i, 10.0 * (p / best.0).log10())).collect::<Vec<_>>().join(" ")
            );
        }
        self.cir = h;
        let i = best.1 as i32;
        if i >= T_U as i32 / 2 {
            i - T_U as i32
        } else {
            i
        }
    }

    /// Window shift (samples, positive = later) with the least intersymbol
    /// interference according to the smoothed power delay profile. A path at
    /// CIR index `a` (window relative) is free of interference for
    /// 0 <= a <= T_G; outside, its interference grows with the overlap. Among
    /// equally good positions the smallest shift wins, so a single path keeps
    /// the window advance.
    fn best_window_shift(&self, noise: f32) -> Option<i32> {
        best_window_shift(&self.pdp, noise)
    }

    /// Strongest tap of `self.cir` relative to the median tap power.
    fn cir_peak_ratio(&self) -> f32 {
        let mut p: Vec<f32> = self.cir.iter().map(|v| v.norm_sqr()).collect();
        let max = p.iter().cloned().fold(0.0, f32::max);
        let mid = p.len() / 2;
        p.select_nth_unstable_by(mid, |a, b| a.total_cmp(b));
        if p[mid] > 0.0 {
            max / p[mid]
        } else {
            f32::INFINITY
        }
    }

    /// Channel estimate from the phase reference symbol. The raw estimate is
    /// taken to the time domain (`self.cir`), taps that do not stand out of the
    /// noise in the smoothed power delay profile are removed (taps that do are
    /// Wiener weighted) and the result is taken back to the frequency domain.
    /// A few Papoulis-Gerchberg iterations extrapolate the estimate into the
    /// unused carriers, so the band edges are not biased by the truncation.
    fn estimate_channel(&mut self, noise: f32) {
        let n = T_U;
        if self.pdp_frames > 0 && self.pdp_shift != 0 {
            let s = self.pdp_shift.rem_euclid(n as i32) as usize;
            self.pdp.rotate_left(s);
        }
        let alpha = if self.pdp_frames == 0 { 1.0 } else { 0.15f32.max(1.0 / (self.pdp_frames + 1) as f32) };
        for (p, h) in self.pdp.iter_mut().zip(self.cir.iter()) {
            *p += (h.norm_sqr() - *p) * alpha;
        }
        self.pdp_frames += 1;
        // noise power of one tap of the unnormalised transform
        let floor = K as f32 * noise;
        let th = chest_th();
        let weights: Vec<f32> = self
            .pdp
            .iter()
            .map(|&p| {
                if th <= 0.0 {
                    1.0
                } else if p > th * floor {
                    1.0 - floor / p
                } else {
                    0.0
                }
            })
            .collect();
        let mut x = self.cir.clone();
        let mut est = vec![Complex32::new(0.0, 0.0); n];
        for it in 0..3 {
            if it > 0 {
                // known carriers keep the measurement, the others take the extrapolation
                for (i, v) in x.iter_mut().enumerate() {
                    *v = est[i];
                }
                for &b in &self.active {
                    x[b] = self.symbols[0][b] * self.prs[b].conj();
                }
                self.ifft.process_with_scratch(&mut x, &mut self.scratch);
            }
            for (v, w) in x.iter_mut().zip(weights.iter()) {
                *v *= *w / n as f32;
            }
            est.copy_from_slice(&x);
            self.fft.process_with_scratch(&mut est, &mut self.scratch);
        }
        for &b in &self.active {
            self.hest[b] = est[b];
        }
    }

    fn process_frame(&mut self, src: &mut dyn SampleSource, sink: &mut dyn FrameSink) -> bool {
        if !self.buf.fill(src, T_F + T_S) {
            return false;
        }
        let want_spectrum = self.spectrum_requested.load(Ordering::Relaxed);
        let adv = window_advance();
        let t_frame = Instant::now();
        let fft_before = self.prof.fft;

        // phase reference symbol and timing
        self.fft_window(T_NULL + T_G - adv, 0);
        let mut tau = self.impulse_response_peak();
        let mut timing_error = tau - adv as i32;
        // Offset of the frame in the buffer. A big timing jump (lost samples, a
        // different transmitter of the SFN becoming the strongest) is applied to
        // this frame right away instead of losing two or three frames.
        let mut base: isize = 0;
        if timing_error.abs() > REALIGN_MIN {
            // the smoothed power delay profile no longer matches
            self.pdp_frames = 0;
        }
        if timing_error.abs() > REALIGN_MIN && timing_error.abs() < (T_U / 2) as i32 - 100 {
            let d = timing_error as isize;
            if !self.buf.fill(src, T_F + T_S + d.max(0) as usize) {
                return false;
            }
            self.fft_window(((T_NULL + T_G - adv) as isize + d) as usize, 0);
            let tau2 = self.impulse_response_peak();
            if (tau2 - adv as i32).abs() <= 4 && self.cir_peak_ratio() > 100.0 {
                log::debug!("timing jump of {d} samples, frame realigned");
                base = d;
                tau = tau2;
                timing_error = tau2 - adv as i32;
            } else {
                self.fft_window(T_NULL + T_G - adv, 0);
                self.impulse_response_peak();
            }
        }
        let at = |x: usize| (x as isize + base) as usize;

        // null symbol level vs signal level, null symbol spectrum (TII, noise
        // floor); skipped when a realignment moved the null symbol out of the buffer
        let null_valid = base >= -((T_NULL - T_U - NOISE_BACK) as isize);
        if null_valid {
            let s = self.buf.slice(at(T_NULL - T_U - NOISE_BACK), T_U);
            self.null_noise.copy_from_slice(s);
            self.fft.process_with_scratch(&mut self.null_noise, &mut self.scratch);
            // TII from a window clear of the phase reference symbol of early
            // paths and of the symbol before from late ones, where the buffer has it
            let back = null_window_back(&self.cir, adv as i32);
            if back != NOISE_BACK && base >= -((T_NULL - T_U - back) as isize) {
                let s = self.buf.slice(at(T_NULL - T_U - back), T_U);
                self.frame.null_fft.copy_from_slice(s);
                self.fft.process_with_scratch(&mut self.frame.null_fft, &mut self.scratch);
            } else {
                self.frame.null_fft.copy_from_slice(&self.null_noise);
            }
        }

        // fractional frequency offset from the cyclic prefix
        let mut cp = Complex32::new(0.0, 0.0);
        for l in 0..L {
            let s0 = at(T_NULL + l * T_S);
            let g = self.buf.slice(s0 + T_G / 2, T_G / 2 - adv);
            let u = self.buf.slice(s0 + T_G / 2 + T_U, T_G / 2 - adv);
            for (a, b) in g.iter().zip(u.iter()) {
                cp += a * b.conj();
            }
        }
        let fine_offset = -cp.arg() / (2.0 * PI) * CARRIER_SPACING;

        // noise floor from the null symbol (median of active carriers, TII carriers are a minority)
        let mut noise: Vec<f32> = self.active.iter().map(|&b| self.null_noise[b].norm_sqr()).collect();
        let mid = noise.len() / 2;
        noise.select_nth_unstable_by(mid, |a, b| a.total_cmp(b));
        let noise_pw = noise[mid] / std::f32::consts::LN_2;
        // the null symbol against the phase reference symbol inside the channel
        let (null_pw, sig_pw) = if null_valid {
            (noise_pw, self.active.iter().map(|&b| self.symbols[0][b].norm_sqr()).sum::<f32>() / self.active.len() as f32)
        } else {
            (0.0, 1.0)
        };
        if self.noise_power <= 0.0 {
            self.noise_power = noise_pw;
        } else {
            self.noise_power += (noise_pw - self.noise_power) * 0.2;
        }
        if carrier_noise() && null_valid {
            let first = self.cnoise[self.active[0]] <= 0.0;
            for &b in &self.active {
                let p = self.null_noise[b].norm_sqr();
                self.cnoise[b] = if first { p } else { self.cnoise[b] + (p - self.cnoise[b]) * 0.1 };
            }
            // median of the neighbours (TII carriers of the null symbol are few)
            let n = self.active.len();
            let mut all: Vec<f32> = self.active.iter().map(|&b| self.cnoise[b]).collect();
            let mut w = Vec::with_capacity(2 * CNOISE_SPAN + 1);
            let mut local = vec![0f32; n];
            for (i, v) in local.iter_mut().enumerate() {
                w.clear();
                w.extend_from_slice(&all[i.saturating_sub(CNOISE_SPAN)..(i + CNOISE_SPAN + 1).min(n)]);
                let m = w.len() / 2;
                w.select_nth_unstable_by(m, |a, b| a.total_cmp(b));
                *v = w[m];
            }
            let mid = n / 2;
            all.select_nth_unstable_by(mid, |a, b| a.total_cmp(b));
            let scale = if all[mid] > 0.0 { self.noise_power / all[mid] } else { 0.0 };
            for (i, &b) in self.active.iter().enumerate() {
                self.s2c[b] = (local[i] * scale).max(0.25 * self.noise_power);
            }
        }
        if self.carrier_power[self.active[0]] <= 0.0 {
            for &b in &self.active {
                self.carrier_power[b] = self.symbols[0][b].norm_sqr();
            }
        }
        let coherent = self.soft_mode >= 3 && self.noise_power > 0.0;
        self.prof.setup += t_frame.elapsed().saturating_sub(self.prof.fft - fft_before);
        let t_chest = Instant::now();
        if coherent {
            self.estimate_channel(self.noise_power);
            // the phase reference symbol is known: c = |H|^2 * PRS
            for &b in &self.active {
                self.cprev[b] = self.symbols[0][b] * self.hest[b].conj();
            }
        }
        let mut theta = 0f32;
        // timing within the frame (coherent detection): the drift learnt from
        // the data symbols of the frames before, and what this frame measures
        let dd = coherent && dd_timing();
        let mut rates: Vec<f32> = Vec::new();
        self.prof.chest += t_chest.elapsed();
        let t_symbols = Instant::now();
        let fft_symbols = self.prof.fft;

        // data symbols
        let mut spectrum = if want_spectrum {
            let mut v = vec![0f32; T_U];
            for (i, s) in self.symbols[0].iter().enumerate() {
                v[i] += s.norm_sqr();
            }
            Some(v)
        } else {
            None
        };
        let mut sig_power = 0f64;
        let mut constellation: Option<Vec<Complex32>> = None;
        // The symbols demodulated: the FIC and the MSC symbols whose bits are
        // used (the station heard, data services; all of them for an ETI
        // recording or the spectrum view). A phone saves most of the work of
        // this loop: one station of 192 kbit/s lies in 4 of the 18 symbols of a CIF.
        let msc_mask = if want_spectrum || all_symbols() { [u64::MAX; 2] } else { self.msc_symbols.load() };
        let wanted = |l: usize| {
            l <= FIC_SYMBOLS || {
                let i = l - 1 - FIC_SYMBOLS;
                (msc_mask[i / 64] >> (i % 64)) & 1 == 1
            }
        };
        self.frame.msc_mask = msc_mask;
        let mut detected = 0usize;
        // how far the points of the FIC symbols are from where QPSK puts them
        // (mer_db): the fourth power of each product summed, and its amplitudes
        let (mut fic_c4, mut fic_abs) = (0f32, 0f32);
        for l in 1..L {
            let full = wanted(l);
            // the symbol before a wanted one is its phase reference: transformed
            // and (coherent detection) compensated, its bits not detected
            let reference = !full && l + 1 < L && wanted(l + 1);
            if !full {
                let o = (l - 1 - FIC_SYMBOLS) * BITS_PER_SYMBOL;
                self.frame.msc[o..o + BITS_PER_SYMBOL].fill(0);
                if !reference {
                    continue;
                }
            }
            let cur = l & 1;
            let prev = cur ^ 1;
            self.fft_window(at(T_NULL + l * T_S + T_G - adv), cur);
            // (the drift since the phase reference symbol, whose timing the frame has)
            let applied = if dd {
                self.trate * l as f32
            } else if self.sro {
                self.sro_slope * l as f32
            } else {
                0.0
            };
            if applied != 0.0 {
                derotate(&mut self.symbols[cur], &self.active, -applied);
            }
            let (a, b) = self.symbols.split_at(1);
            let (ycur, yprev) = if cur == 1 { (&b[0], &a[0]) } else { (&a[0], &b[0]) };
            if reference {
                if coherent {
                    let mut cc4 = Complex32::new(0.0, 0.0);
                    for &bin in &self.active {
                        let c = ycur[bin] * self.hest[bin].conj();
                        self.ccur[bin] = c;
                        let a = c.norm();
                        if a > 0.0 {
                            let c2 = c * c;
                            cc4 += c2 * c2 / (a * a * a);
                        }
                    }
                    let mut phi = (if l & 1 == 1 { -cc4 } else { cc4 }).arg() / 4.0;
                    let q = std::f32::consts::FRAC_PI_2;
                    phi += ((theta - phi) / q).round() * q;
                    theta = phi;
                    let rot = Complex32::from_polar(1.0, -theta);
                    for &bin in &self.active {
                        self.ccur[bin] *= rot;
                    }
                    if dd {
                        if let Some(m) = timing_residual(&self.ccur, &self.active, &mut self.resid) {
                            rates.push((applied + m) / l as f32);
                        }
                    }
                    std::mem::swap(&mut self.cprev, &mut self.ccur);
                }
                continue;
            }
            detected += 1;
            if let Some(sp) = spectrum.as_mut() {
                for (i, s) in ycur.iter().enumerate() {
                    sp[i] += s.norm_sqr();
                }
            }
            // differential demodulation, common phase error removal and normalisation
            let mut sum_abs = 0f32;
            let mut sum_a2 = 0f32;
            let mut sum_pw = 0f32;
            let mut c4 = Complex32::new(0.0, 0.0);
            for (i, &bin) in self.active.iter().enumerate() {
                let z = ycur[bin] * yprev[bin].conj();
                self.zbuf[bin] = z;
                let a = z.norm();
                sum_abs += a;
                sum_a2 += a * a;
                sum_pw += ycur[bin].norm_sqr();
                // fourth power removes the QPSK modulation, weight by amplitude
                let w = if a > 0.0 {
                    let z2 = z * z;
                    z2 * z2 / (a * a * a)
                } else {
                    Complex32::new(0.0, 0.0)
                };
                c4 += w;
                self.sro_w4[i] = w;
            }
            if l <= FIC_SYMBOLS {
                // (without what random phases add to the sum: its square by sum_a2)
                fic_c4 += (c4.norm_sqr() - sum_a2).max(0.0).sqrt();
                fic_abs += sum_abs;
            }
            // (a symbol with some QPSK structure: noise would only walk the estimate)
            if self.sro && c4.norm() > 0.1 * sum_abs {
                self.sro_acc += span_product(&self.sro_w4);
            }
            if self.cpe {
                // QPSK points sit at odd multiples of 45 degrees, z^4 points to 180 degrees
                let delta = (-c4).arg() / 4.0;
                let rot = Complex32::from_polar(1.0, -delta);
                for &bin in &self.active {
                    self.zbuf[bin] *= rot;
                }
            }
            sig_power += sum_pw as f64;
            if want_spectrum && CONSTELLATION_SYMBOLS.contains(&l) && sum_abs > 0.0 {
                let mean = sum_abs / K as f32;
                // each carrier against its own level: the frequency response of
                // the channel and the receiver (2 dB of tilt across the block seen
                // with a HackRF) is no error of the demodulation, and spread the
                // points in and out (the MER after equalisation, as an analyser has it)
                let cp = &self.carrier_power;
                constellation.get_or_insert_with(Vec::new).extend(self.active.iter().step_by(4).map(|&b| {
                    let p = cp[b];
                    self.zbuf[b] / if coherent && p > 0.0 { p } else { mean }
                }));
            }
            // Soft bit scaling uses a long term reference level so that symbols
            // hit by a fade get proportionally less reliable soft bits, which
            // the time interleaver and Viterbi decoder can then exploit.
            let mean_abs = sum_abs / K as f32;
            if self.soft_ref <= 0.0 {
                self.soft_ref = mean_abs;
            } else {
                self.soft_ref += (mean_abs - self.soft_ref) * SOFT_REF_ALPHA;
            }
            let reference = match self.soft_mode {
                0 => mean_abs,
                _ => self.soft_ref,
            };
            let scale = if reference > 0.0 { 64.0 / reference } else { 0.0 };
            let out: &mut [i8] = if l <= FIC_SYMBOLS {
                let o = (l - 1) * BITS_PER_SYMBOL;
                &mut self.frame.fic[o..o + BITS_PER_SYMBOL]
            } else {
                let o = (l - 1 - FIC_SYMBOLS) * BITS_PER_SYMBOL;
                &mut self.frame.msc[o..o + BITS_PER_SYMBOL]
            };
            let zb = &self.zbuf;
            if coherent {
                let rho_diff = c4.norm() / sum_abs.max(1e-20);
                // matched filter with the channel estimate, common phase error
                // from the fourth power (symbol l carries odd multiples of 45
                // degrees when l is odd, multiples of 90 degrees otherwise)
                let mut cc4 = Complex32::new(0.0, 0.0);
                let mut csum = 0f32;
                for &bin in &self.active {
                    let c = ycur[bin] * self.hest[bin].conj();
                    self.ccur[bin] = c;
                    let a = c.norm();
                    csum += a;
                    if a > 0.0 {
                        let c2 = c * c;
                        cc4 += c2 * c2 / (a * a * a);
                    }
                }
                let rho_coh = cc4.norm() / csum.max(1e-20);
                let mut phi = (if l & 1 == 1 { -cc4 } else { cc4 }).arg() / 4.0;
                // resolve the 90 degree ambiguity against the previous symbol
                let q = std::f32::consts::FRAC_PI_2;
                phi += ((theta - phi) / q).round() * q;
                theta = phi;
                let rot = Complex32::from_polar(1.0, -theta);
                for &bin in &self.active {
                    self.ccur[bin] *= rot;
                }
                if dd {
                    if let Some(m) = timing_residual(&self.ccur, &self.active, &mut self.resid) {
                        rates.push((applied + m) / l as f32);
                    }
                }
                let s2 = self.noise_power;
                for &bin in &self.active {
                    let p = &mut self.carrier_power[bin];
                    *p += (ycur[bin].norm_sqr() - *p) * 0.1;
                }
                // Coherent detection needs a clearly better constellation than
                // differential detection: on static channels its coherence is about
                // twice as high, while long SFN channels (paths beyond the guard
                // interval), fast fading or a broken estimate after a timing jump
                // favour the previous symbol as the reference.
                // Mode 4 forces coherent, mode 5 differential detection (for tests).
                let use_coh = match self.soft_mode {
                    4 => true,
                    5 => false,
                    _ => rho_coh >= coh_margin() * rho_diff,
                };
                // A symbol without any QPSK structure (random phases give about
                // 0.03) is noise, e.g. after lost samples: erase it instead of
                // feeding confident garbage to the Viterbi decoder.
                let rho = rho_coh.max(rho_diff);
                let trust = ((rho - 0.06) / 0.06).clamp(0.0, 1.0);
                let cn = carrier_noise() && self.s2c[self.active[0]] > 0.0;
                if use_coh {
                    self.coherent_symbols += 1;
                    let exact = exact_llr();
                    let comb = |x: f32, y: f32| if exact { max_star(x, y) } else { x.max(y) };
                    let g = soft_gain() * trust;
                    let pp = (l - 1) & 1;
                    for &(n, bin) in &self.deinterleave {
                        // log-likelihoods of the phases: the projections times 2 / noise
                        let k = 2.0 / if cn { self.s2c[bin] } else { s2 };
                        let cc = self.ccur[bin];
                        let b = [proj(cc, pp ^ 1), proj(cc, (pp ^ 1) + 2), proj(cc, (pp ^ 1) + 4), proj(cc, (pp ^ 1) + 6)].map(|v| v * k);
                        // log-likelihood of the phase steps of 45, 135, 225 and 315
                        // degrees: summed over the phases of the previous symbol (or
                        // its largest term, MAGICDAB_EXACTLLR=0)
                        let mut step = [f32::NEG_INFINITY; 4];
                        if l == 1 {
                            let i0 = (self.prs_m[bin] >> 1) as usize;
                            for (di, m) in step.iter_mut().enumerate() {
                                *m = b[(i0 + di) & 3];
                            }
                        } else {
                            let cp = self.cprev[bin];
                            let a = [proj(cp, pp), proj(cp, pp + 2), proj(cp, pp + 4), proj(cp, pp + 6)].map(|v| v * k);
                            for (i, &ai) in a.iter().enumerate() {
                                for (di, m) in step.iter_mut().enumerate() {
                                    *m = comb(*m, ai + b[(i + di + pp) & 3]);
                                }
                            }
                        }
                        let llr_i = comb(step[0], step[3]) - comb(step[1], step[2]);
                        let llr_q = comb(step[0], step[1]) - comb(step[2], step[3]);
                        out[n] = (llr_i * g).clamp(-127.0, 127.0).round() as i8;
                        out[n + K] = (llr_q * g).clamp(-127.0, 127.0).round() as i8;
                    }
                } else {
                    // Non-coherent detection of the symbol pair (unknown channel
                    // phase): p(Y1, Y2 | D) ~ I0(2 |H| / s^2 * |Y1 + Y2 D*|) with
                    // |Y1 + Y2 D*|^2 = |Y1|^2 + |Y2|^2 + 2 Re(z D*), max-log. The
                    // square root makes large noisy products count less, and the
                    // scale matches the coherent LLRs.
                    // The signal power of the symbol is used for all carriers: per
                    // carrier estimates are too noisy at low SNR (and the channel
                    // estimate may be broken after a timing jump).
                    self.differential_symbols += 1;
                    let h2 = (sum_pw / K as f32 - s2).max(0.1 * s2);
                    let g = soft_gain() * 2.0 / s2 * trust;
                    let hmode = hmode();
                    for &(n, bin) in &self.deinterleave {
                        let z = zb[bin];
                        let a = ycur[bin].norm_sqr() + yprev[bin].norm_sqr();
                        let hk = match hmode {
                            1 => (self.carrier_power[bin] - s2).max(0.1 * s2).sqrt(),
                            2 => self.hest[bin].norm(),
                            3 => (0.5 * a - s2).max(0.1 * s2).sqrt(),
                            _ => h2.sqrt(),
                        };
                        let g = g * hk;
                        let f = |m: f32| (a + 2.0 * m).max(0.0).sqrt();
                        let (p1, p3, p5, p7) = (proj(z, 1), proj(z, 3), proj(z, 5), proj(z, 7));
                        let llr_i = f(p1.max(p7)) - f(p3.max(p5));
                        let llr_q = f(p1.max(p3)) - f(p5.max(p7));
                        out[n] = (llr_i * g).clamp(-127.0, 127.0).round() as i8;
                        out[n + K] = (llr_q * g).clamp(-127.0, 127.0).round() as i8;
                    }
                }
                std::mem::swap(&mut self.cprev, &mut self.ccur);
            } else if self.soft_mode == 2 && self.noise_power > 0.0 {
                // channel state aware LLR for DQPSK with a noisy reference:
                // LLR ~ Re(z) * |H|^2 / (2 |H|^2 s^2 + s^4)
                let s2 = self.noise_power;
                let s4 = s2 * s2;
                for &bin in &self.active {
                    let p = &mut self.carrier_power[bin];
                    *p += (ycur[bin].norm_sqr() - *p) * 0.15;
                }
                for &(n, bin) in &self.deinterleave {
                    let z = zb[bin];
                    let h2 = (self.carrier_power[bin] - s2).max(0.05 * s2);
                    let w = 20.0 * h2 / (2.0 * h2 * s2 + s4);
                    out[n] = (z.re * w).clamp(-127.0, 127.0) as i8;
                    out[n + K] = (z.im * w).clamp(-127.0, 127.0) as i8;
                }
            } else {
                for &(n, bin) in &self.deinterleave {
                    let z = zb[bin];
                    out[n] = (z.re * scale).clamp(-127.0, 127.0) as i8;
                    out[n + K] = (z.im * scale).clamp(-127.0, 127.0) as i8;
                }
            }
            let _ = prev;
        }
        if dd && rates.len() >= 3 {
            // the drift of this frame: the median of its symbols' (the timing of
            // the phase reference symbol is the frame's), into the average; once
            // learnt, a frame far off is noise, unless frames keep saying so
            let mid = rates.len() / 2;
            rates.select_nth_unstable_by(mid, |a, b| a.total_cmp(b));
            let r = rates[mid];
            let far = self.trate_frames >= DD_SETTLED && (r - self.trate).abs() > DD_GATE;
            self.trate_far = if far { self.trate_far + 1 } else { 0 };
            if self.trate_far >= DD_SETTLED {
                // (another clock, e.g. another tuner: learnt anew)
                self.trate_frames = 0;
                self.trate_far = 0;
            }
            if !far {
                let a = (1.0 / (self.trate_frames + 1) as f32).max(DD_RATE_ALPHA);
                self.trate = (self.trate + (r - self.trate) * a).clamp(-DD_RATE_MAX, DD_RATE_MAX);
                self.trate_frames = self.trate_frames.saturating_add(1);
            }
            if std::env::var("DDLOG").is_ok() && self.trate_frames % 25 == 0 {
                let ppm = |x: f32| x / (2.0 * PI * T_S as f32 * 1e-6 / T_U as f32);
                eprintln!("frame {} drift {:+.2} ppm (this frame {:+.2})", self.trate_frames, ppm(self.trate), ppm(r));
            }
        }
        self.prof.symbols += t_symbols.elapsed().saturating_sub(self.prof.fft - fft_symbols);
        let t_tail = Instant::now();

        // Displayed SNR follows the common convention of comparing the carrier
        // power with the total null symbol power (TII carriers included), in
        // the window of TII: the one of the noise floor takes in the phase
        // reference symbol of pre-echoes (5 dB too low on a network with them).
        let null_mean: f32 = self.active.iter().map(|&b| self.frame.null_fft[b].norm_sqr()).sum::<f32>() / K as f32;
        let noise_pw = if self.snr_mode == 1 { noise_pw } else { null_mean };
        let carrier_pw = (sig_power / (detected.max(1) * K) as f64) as f32;
        let snr = snr_db(carrier_pw, noise_pw);
        self.snr = if self.snr == 0.0 { snr } else { 0.8 * self.snr + 0.2 * snr };
        self.frame_snr = snr;
        // The SNR of a frame that cannot be decoded: the lower of the null
        // symbol's and what the points of the FIC show (the receiver takes
        // the null symbol's otherwise). A second multiplex on the channel from
        // a network timed like this one (GPS) is silent in the same null
        // symbol: the SNR of the null symbol said about 19 dB in a recording
        // where nothing could be decoded (the points: about 7 dB).
        let null_shown = snr_db(carrier_pw, shown_noise(&self.active, &self.frame.null_fft, &mut self.null_powers));
        self.frame.mer_db = mer_db(fic_c4, fic_abs);
        self.frame.null_db = null_shown;
        self.frame.snr_shown_db = null_shown.min(self.frame.mer_db);

        self.frame.snr_db = self.snr;
        self.frame.freq_offset_hz = self.buf.nco_freq + fine_offset;
        self.update_sro(self.frame.freq_offset_hz);
        self.frame.spectrum = spectrum.map(|mut v| {
            let n = L as f32;
            for x in v.iter_mut() {
                *x /= n;
            }
            v
        });
        self.frame.null_spectrum = if want_spectrum { Some(self.frame.null_fft.iter().map(|c| c.norm_sqr()).collect()) } else { None };
        self.frame.constellation = constellation;
        self.frame.impulse = if want_spectrum {
            if self.view_frames > 0 && self.view_shift != 0 {
                self.view_pdp.rotate_left(self.view_shift.rem_euclid(T_U as i32) as usize);
            }
            // a big timing jump starts it anew
            let fresh = self.view_frames == 0 || base != 0;
            for (v, h) in self.view_pdp.iter_mut().zip(self.cir.iter()) {
                let p = h.norm_sqr();
                *v = if fresh { p } else { *v + (p - *v) * 0.25 };
            }
            self.view_frames += 1;
            Some((self.view_pdp.clone(), adv, K as f32 * self.noise_power))
        } else {
            self.view_frames = 0;
            None
        };
        if std::env::var("COHDEBUG").is_ok()
            && self.differential_symbols > 0
            && (self.coherent_symbols + self.differential_symbols) % 7500 < 75
        {
            eprintln!("COH {} DIFF {}", self.coherent_symbols, self.differential_symbols);
        }
        if std::env::var("OFDMDEBUG").is_ok() {
            eprintln!(
                "OFDM tau {} terr {} fine {:.1} nco {:.1} snr {:.1} nullratio {:.3} frame_snr {:.1} cir {:.0}",
                tau,
                timing_error,
                fine_offset,
                self.buf.nco_freq,
                self.snr,
                null_pw / sig_pw.max(1e-12),
                self.frame_snr,
                self.cir_peak_ratio()
            );
        }
        self.prof.tail += t_tail.elapsed();
        let t_sink = Instant::now();
        sink.frame(&self.frame);
        self.prof.sink += t_sink.elapsed();
        self.prof.frames += 1;
        let t_track = Instant::now();

        // Frequency tracking. The offset of a tuner hardly moves: once settled the
        // step follows the frame's SNR and stays small, as a fade or echoes beyond
        // the guard interval measure offsets of hundreds of Hz that are not there
        // (and the frames after the fade would then be lost to them).
        let mut step = 0.4 * fine_offset;
        let settled = self.frames_synced >= TRACK_SETTLE_FRAMES;
        if settled && freq_hold() {
            step = (step * ((self.frame_snr - 2.0) / 8.0).clamp(0.1, 1.0)).clamp(-FREQ_MAX_STEP, FREQ_MAX_STEP);
        }
        let f = self.buf.nco_freq + step;
        self.buf.set_frequency(f.clamp(-MAX_NCO_HZ, MAX_NCO_HZ));
        self.frames_synced = self.frames_synced.saturating_add(1);

        // synchronisation supervision
        let null_ok = sig_pw > 0.0 && null_pw < 0.5 * sig_pw;
        // (a weak multiplex fills its null symbol with noise, its phase reference
        // symbol still stands out: 1536 carriers summed in the impulse response)
        let prs_ok = weak_sync() && self.cir_peak_ratio() > SYNC_CIR_RATIO;
        if !(null_ok || prs_ok) || timing_error.abs() > T_G as i32 {
            self.lost_counter += 1;
        } else {
            self.lost_counter = 0;
        }
        if self.lost_counter >= 8 {
            self.synced = false;
            sink.sync_state(false, null_ok);
            self.buf.consume(T_F);
            return true;
        }

        // Timing tracking: with a settled power delay profile the window goes to
        // the position with the least intersymbol interference, otherwise it
        // follows the strongest path. Big errors are corrected at once.
        let track = if coherent && smart_timing() && self.pdp_frames >= 4 && timing_error.abs() <= REALIGN_MIN {
            self.best_window_shift(self.noise_power).unwrap_or(timing_error)
        } else {
            timing_error
        };
        // (an impulse response without a clear peak, in a fade or under echoes
        // beyond the guard interval, puts its strongest tap anywhere: the window
        // stays where the last clear one was instead of jumping after it)
        let unclear = settled && time_hold() && track.abs() > 16 && self.cir_peak_ratio() < time_hold_ratio();
        let adj = if unclear {
            0
        } else if track.abs() > 16 {
            track.clamp(-(T_G as i32), T_G as i32)
        } else {
            track.signum() * ((track.abs() + 1) / 2)
        };
        let consume = (T_F as i64 + base as i64 + adj as i64).max(1) as usize;
        self.pdp_shift = adj;
        self.view_shift = adj;
        self.buf.consume(consume);
        self.prof.track += t_track.elapsed();
        true
    }
}

/// Frames after the acquisition before frequency and timing tracking hold
/// against fades (about 3 s), and the largest step of the frequency once
/// settled (Hz a frame: 30 Hz/s, more than the Doppler of a car turning).
const TRACK_SETTLE_FRAMES: u32 = 30;
const FREQ_MAX_STEP: f32 = 3.0;

/// Frequency tracking held in fades (MAGICDAB_FREQHOLD=0: as before, for comparisons).
/// SNR (dB) from the power of the carriers (signal and noise) and of the
/// noise. A perfectly clean signal (e.g. a software modulator) has no noise in
/// the null symbol.
fn snr_db(carrier_pw: f32, noise_pw: f32) -> f32 {
    if carrier_pw <= 0.0 {
        0.0
    } else if noise_pw <= carrier_pw * 1e-6 {
        60.0
    } else if carrier_pw > noise_pw {
        (10.0 * ((carrier_pw - noise_pw) / noise_pw).log10()).min(60.0)
    } else {
        0.0
    }
}

/// The SNR (dB) the products of the FIC symbols (DQPSK, each carrier times
/// the same carrier of the symbol before) show by how far their phases are
/// from the odd multiples of 45 degrees: the mean of cos(4 x) over them,
/// weighted by amplitude (`c4` over `abs`), is exp(-8 var) for a phase error
/// of variance var, and the variance of a product's phase is 1/SNR (each of
/// its two symbols has 1/(2 SNR)). It sees everything that moves the points:
/// noise, a second multiplex on the channel, echoes beyond the guard interval.
fn mer_db(c4: f32, abs: f32) -> f32 {
    if abs <= 0.0 {
        return 0.0;
    }
    let rho = (c4 / abs).clamp(1e-6, 1.0 - 1e-7);
    let var = -rho.ln() / 8.0;
    (10.0 * (1.0 / var).log10()).min(60.0)
}

/// The noise of the null symbol without its TII carriers, for the SNR shown:
/// the mean of the weaker 90 % of its bins, as of an exponential distribution
/// (noise power per bin), whose weaker 90 % have 0.7442 of its mean. The TII
/// of a network (a few strong bins of 1536) taken as noise kept the SNR of a
/// strong signal 2 to 6 dB low.
fn shown_noise(active: &[usize], null_fft: &[Complex32], powers: &mut Vec<f32>) -> f32 {
    powers.clear();
    powers.extend(active.iter().map(|&b| null_fft[b].norm_sqr()));
    if powers.is_empty() {
        return 0.0;
    }
    let kept = powers.len() * 9 / 10;
    powers.select_nth_unstable_by(kept, |a, b| a.total_cmp(b));
    powers[..kept].iter().sum::<f32>() / kept as f32 / 0.7442
}

fn freq_hold() -> bool {
    use std::sync::OnceLock;
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| std::env::var("MAGICDAB_FREQHOLD").map(|v| v != "0").unwrap_or(true))
}

/// Timing held where the impulse response has no clear peak (MAGICDAB_TIMEHOLD=0: as before).
fn time_hold() -> bool {
    use std::sync::OnceLock;
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| std::env::var("MAGICDAB_TIMEHOLD").map(|v| v != "0").unwrap_or(true))
}

/// The strongest tap over the median under which the impulse response has no
/// clear peak for timing: in a fade or under echoes beyond the guard interval
/// the jumps of its strongest tap came at 8 to 49, a frame received well has
/// thousands and a multiplex at -10 dB SNR about 150 (MAGICDAB_TIMEHOLD_RATIO
/// for measurements).
const TIME_HOLD_RATIO: f32 = 100.0;

fn time_hold_ratio() -> f32 {
    use std::sync::OnceLock;
    static V: OnceLock<f32> = OnceLock::new();
    *V.get_or_init(|| std::env::var("MAGICDAB_TIMEHOLD_RATIO").ok().and_then(|v| v.parse().ok()).unwrap_or(TIME_HOLD_RATIO))
}

/// Scale of LLRs to soft bits.
/// Acquisition and synchronisation of multiplexes too weak for a clear null
/// symbol (MAGICDAB_WEAKSYNC=0: off, for comparisons).
fn weak_sync() -> bool {
    use std::sync::OnceLock;
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| std::env::var("MAGICDAB_WEAKSYNC").map(|v| v != "0").unwrap_or(true))
}

fn soft_gain() -> f32 {
    use std::sync::OnceLock;
    static V: OnceLock<f32> = OnceLock::new();
    *V.get_or_init(|| std::env::var("MAGICDAB_SOFTGAIN").ok().and_then(|v| v.parse().ok()).unwrap_or(8.0))
}

/// Timing error of the coherently detected symbol `ccur`: the phase that
/// grows with the carrier number (radians per carrier). The fourth power of
/// every carrier takes off its QPSK phase; carriers 256 apart measure the
/// growth precisely, 32 apart without ambiguity. None without a clear answer
/// (noise only).
fn timing_residual(ccur: &[Complex32], active: &[usize], resid: &mut [Complex32]) -> Option<f32> {
    for &b in active {
        let c = ccur[b];
        let a = c.norm();
        resid[b] = if a > 0.0 {
            let c2 = c * c;
            c2 * c2 / (a * a * a)
        } else {
            Complex32::new(0.0, 0.0)
        };
    }
    let slope = |d: i32| -> (f32, f32) {
        let (mut acc, mut mag) = (Complex32::new(0.0, 0.0), 0f32);
        let n = active.len();
        for i in 0..n {
            // (`active` in carrier order: d carriers on, one more across carrier 0)
            for j in [i + d as usize, i + d as usize - 1] {
                if j < n && carrier_of(active[j]) - carrier_of(active[i]) == d {
                    let p = resid[active[j]] * resid[active[i]].conj();
                    acc += p;
                    mag += p.norm();
                    break;
                }
            }
        }
        (acc.arg() / (4 * d) as f32, if mag > 0.0 { acc.norm() / mag } else { 0.0 })
    };
    let (coarse, q) = slope(32);
    let (fine, _) = slope(256);
    if q < 0.1 {
        return None;
    }
    // (the fine measurement is ambiguous by a quarter turn over 256 carriers:
    // the coarse one picks the turn, if it clearly does)
    let step = std::f32::consts::FRAC_PI_2 / 256.0;
    let turns = ((coarse - fine) / step).round();
    if (coarse - fine - turns * step).abs() > 0.25 * step {
        return None;
    }
    Some(fine + step * turns)
}

/// The more sensitive demodulation (off by default, a setting): the sample
/// clock drift learnt from the data symbols, soft bits from summed
/// likelihoods, every carrier weighed by its own noise, a cleaner channel
/// estimate, and DAB+ decoded a second time with what Reed-Solomon corrected
/// known (receiver.rs). About 0.3 to 0.5 dB more sensitive, and about 0.4 dB
/// more from the second decoding; a fifth more work for the demodulator, up
/// to a tenth more for the decoding near the edge of reception.
/// MAGICDAB_DDTIMING, MAGICDAB_EXACTLLR, MAGICDAB_CNOISE, MAGICDAB_CHESTTH and
/// MAGICDAB_RSFEEDBACK set each part apart (comparisons).
static SENSITIVE: AtomicBool = AtomicBool::new(false);

/// Turns the more sensitive demodulation on or off (from the next frame).
pub fn set_sensitive(on: bool) {
    SENSITIVE.store(on, Ordering::Relaxed);
}

pub fn sensitive() -> bool {
    SENSITIVE.load(Ordering::Relaxed)
}

/// A switch from the environment (comparisons), else the setting.
pub(crate) fn env_or_sensitive(name: &'static str, cell: &'static std::sync::OnceLock<Option<bool>>) -> bool {
    cell.get_or_init(|| std::env::var(name).ok().map(|v| v != "0")).unwrap_or_else(sensitive)
}

/// Weight of a frame in the drift learnt from the data symbols, and the
/// largest drift (about 150 ppm of the sample clock). (Correcting within the
/// frame what one symbol measured made it worse on fading signals: decisions
/// in a fade are wrong.)
const DD_RATE_ALPHA: f32 = 0.1;
/// Frames after which the drift counts as learnt, and how far off (3 ppm) a
/// frame's own then is ignored.
const DD_SETTLED: u32 = 20;
const DD_GATE: f32 = 2.0 * PI * T_S as f32 * 3e-6 / T_U as f32;
const DD_RATE_MAX: f32 = 2.0 * PI * T_S as f32 * 150e-6 / T_U as f32;

/// The timing within a frame from the drift learnt from the data symbols (off:
/// from the clock estimate, which corrects only from 20 ppm).
fn dd_timing() -> bool {
    static V: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    env_or_sensitive("MAGICDAB_DDTIMING", &V)
}

/// Neighbours on each side whose null symbol power makes a carrier's noise.
const CNOISE_SPAN: usize = 24;

/// Soft bits scaled by the noise of every carrier instead of the noise of the
/// whole band.
fn carrier_noise() -> bool {
    static V: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    env_or_sensitive("MAGICDAB_CNOISE", &V)
}

/// Soft bits of coherent detection from the sums of the likelihoods (off: from
/// the largest terms).
fn exact_llr() -> bool {
    static V: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    env_or_sensitive("MAGICDAB_EXACTLLR", &V)
}

/// ln(e^a + e^b), with the correction term ln(1 + e^-d) from a table.
fn max_star(a: f32, b: f32) -> f32 {
    use std::sync::OnceLock;
    static T: OnceLock<[f32; 65]> = OnceLock::new();
    let t = T.get_or_init(|| std::array::from_fn(|i| (1.0 + (-(i as f32) / 8.0).exp()).ln()));
    let (m, d) = if a > b { (a, a - b) } else { (b, b - a) };
    if d.is_nan() || d >= 8.0 {
        return m;
    }
    let x = d * 8.0;
    let i = x as usize;
    m + t[i] + (t[i + 1] - t[i]) * (x - i as f32)
}

/// Carrier number of an FFT bin.
fn carrier_of(bin: usize) -> i32 {
    if bin >= T_U / 2 {
        bin as i32 - T_U as i32
    } else {
        bin as i32
    }
}

/// Taps of the channel estimate kept from this multiple of the noise floor.
fn chest_th() -> f32 {
    use std::sync::OnceLock;
    static V: OnceLock<Option<f32>> = OnceLock::new();
    V.get_or_init(|| std::env::var("MAGICDAB_CHESTTH").ok().and_then(|v| v.parse().ok())).unwrap_or(if sensitive() { 10.0 } else { 3.0 })
}

/// MAGICDAB_ALL_SYMBOLS=1: every MSC symbol demodulated (comparisons).
fn all_symbols() -> bool {
    use std::sync::OnceLock;
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| std::env::var("MAGICDAB_ALL_SYMBOLS").is_ok_and(|v| v == "1"))
}

fn hmode() -> u8 {
    use std::sync::OnceLock;
    static V: OnceLock<u8> = OnceLock::new();
    *V.get_or_init(|| std::env::var("MAGICDAB_HMODE").ok().and_then(|v| v.parse().ok()).unwrap_or(2))
}

fn smart_timing() -> bool {
    use std::sync::OnceLock;
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| std::env::var("MAGICDAB_SMARTTIMING").map(|v| v != "0").unwrap_or(true))
}

/// Timing errors (samples) beyond which the current frame is realigned.
const REALIGN_MIN: i32 = 64;

/// Coherent detection is used while its fourth power coherence is at least
/// this multiple of the coherence of differential detection.
fn coh_margin() -> f32 {
    use std::sync::OnceLock;
    static V: OnceLock<f32> = OnceLock::new();
    *V.get_or_init(|| std::env::var("MAGICDAB_COHMARGIN").ok().and_then(|v| v.parse().ok()).unwrap_or(1.4))
}

/// Re(c * exp(-j m pi/4)).
#[inline]
fn proj(c: Complex32, m: usize) -> f32 {
    const R: f32 = std::f32::consts::FRAC_1_SQRT_2;
    match m & 7 {
        0 => c.re,
        1 => (c.re + c.im) * R,
        2 => c.im,
        3 => (c.im - c.re) * R,
        4 => -c.re,
        5 => -(c.re + c.im) * R,
        6 => -c.im,
        _ => (c.re - c.im) * R,
    }
}

/// End of the null symbol window for the noise floor, in samples before the
/// phase reference symbol: as it always was (the floor sets the thresholds of
/// the channel estimate, the timing and the soft decisions).
const NOISE_BACK: usize = 64;

/// Where the FFT window of the null symbol for TII ends, in samples before
/// the phase reference symbol, from the impulse response of the frame (`cir`,
/// T_U taps from the start of the FFT window, the second half meaning
/// negative delays; `adv` the tap of a path at the timing). A path `d`
/// samples later sends the phase reference symbol from T_NULL + d on, the
/// same in every frame: a window ending `back` samples before T_NULL takes
/// -back - d samples of it when d < -back, and that adds up in the TII pairs
/// like a code (pre-echoes of 260 and 310 samples hid four of six codes of a
/// network). A late path brings the last symbol of the frame before,
/// d - (T_NULL - T_U - back) samples of it. Paths are the taps 10 dB over the
/// median tap and at most 30 dB under the strongest; the end with the least
/// power times overlap, the middle one where several are as good.
fn null_window_back(cir: &[Complex32], adv: i32) -> usize {
    const STEP: usize = 16;
    let slack = (T_NULL - T_U) as i32;
    let n = cir.len() as i32;
    let mut p: Vec<f32> = cir.iter().map(|v| v.norm_sqr()).collect();
    let peak = p.iter().cloned().fold(0.0, f32::max);
    let mid = p.len() / 2;
    let median = *p.clone().select_nth_unstable_by(mid, |a, b| a.total_cmp(b)).1;
    let th = (10.0 * median).max(1e-3 * peak);
    let paths: Vec<(i32, f32)> = p
        .drain(..)
        .enumerate()
        .filter(|&(_, v)| v > th && v > 0.0)
        .map(|(i, v)| (if i as i32 >= n / 2 { i as i32 - n } else { i as i32 } - adv, v - median))
        .collect();
    if paths.is_empty() {
        return slack as usize / 2;
    }
    let total: f32 = paths.iter().map(|p| p.1).sum();
    let cost = |back: i32| -> f32 { paths.iter().map(|&(d, w)| w * ((-back - d).max(0) + (d - (slack - back)).max(0)) as f32).sum() };
    let costs: Vec<(i32, f32)> = (0..=slack).step_by(STEP).map(|b| (b, cost(b))).collect();
    let min = costs.iter().map(|c| c.1).fold(f32::INFINITY, f32::min);
    // (within all power overlapping by one sample of the best)
    let best: Vec<i32> = costs.iter().filter(|c| c.1 <= min + total).map(|c| c.0).collect();
    best[best.len() / 2] as usize
}

/// The window shift with the least intersymbol interference for a power
/// delay profile (`pdp`, T_U taps from the start of the FFT window, the second
/// half meaning negative delays) and the noise power of a tap: the cost of a
/// shift `s` is the power of the paths outside the guard interval after it,
/// times how far outside. Paths are the taps above 3x the noise floor.
///
/// The cost is piecewise linear in `s`, so it comes from prefix sums over the
/// delays (linear time; the sum over the paths for every shift took 15 % of a
/// Raspberry Pi 3's processor at a good signal, hundreds of paths).
fn best_window_shift(pdp: &[f32], noise: f32) -> Option<i32> {
    let floor = K as f32 * noise;
    let n = pdp.len() as i32;
    let half = n / 2;
    // power and power x delay by delay, delays -half..half
    let mut pw = vec![0f64; n as usize];
    let mut any = false;
    for (i, &p) in pdp.iter().enumerate() {
        if p > 3.0 * floor {
            let a = if i as i32 >= half { i as i32 - n } else { i as i32 };
            pw[(a + half) as usize] += (p - floor) as f64;
            any = true;
        }
    }
    if !any {
        return None;
    }
    // prefix sums: P[k] = sum of power of delays < k - half, A[k] the same of power x delay
    let mut pp = vec![0f64; n as usize + 1];
    let mut pa = vec![0f64; n as usize + 1];
    for k in 0..n as usize {
        let a = k as i32 - half;
        pp[k + 1] = pp[k] + pw[k];
        pa[k + 1] = pa[k] + pw[k] * a as f64;
    }
    let total = pp[n as usize];
    let total_a = pa[n as usize];
    // (index of the first delay >= d, clamped)
    let idx = |d: i32| (d + half).clamp(0, n) as usize;
    let g = T_G as i32;
    let cost = |s: i32| -> f64 {
        // paths before the window: delay a < s, (s - a) each
        let k = idx(s);
        let before = s as f64 * pp[k] - pa[k];
        // paths after the guard: delay a > s + T_G, (a - s - T_G) each
        let k = idx(s + g + 1);
        let after = (total_a - pa[k]) - (s + g) as f64 * (total - pp[k]);
        before + after
    };
    let costs: Vec<(i32, f64)> = (-g..=g).map(|s| (s, cost(s))).collect();
    let min = costs.iter().map(|c| c.1).fold(f64::INFINITY, f64::min);
    // smallest shift within a tolerance (all power overlapping by one sample,
    // about -33 dB of interference) of the best position
    costs.iter().filter(|c| c.1 <= min + total).min_by_key(|c| c.0.abs()).map(|c| c.0)
}

#[cfg(test)]
mod window_tests {
    use super::*;

    /// An impulse response with paths (delay from the timing, power) over a
    /// little noise, the timing at tap `adv`.
    fn cir(paths: &[(i32, f32)], adv: i32) -> Vec<Complex32> {
        let mut seed = 0x2545_f491u64;
        let mut v: Vec<Complex32> = (0..T_U)
            .map(|_| {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                Complex32::from_polar(1e-3, (seed >> 40) as f32)
            })
            .collect();
        for &(d, p) in paths {
            v[(adv + d).rem_euclid(T_U as i32) as usize] = Complex32::new(p.sqrt(), 0.0);
        }
        v
    }

    #[test]
    fn the_span_product_finds_the_slope() {
        // QPSK points (fourth powers of them all point the same way) turned by 0.0004 k
        let slope = 0.0004f32;
        let active: Vec<usize> = carriers().map(carrier_bin).collect();
        let mut y = vec![Complex32::new(0.0, 0.0); T_U];
        for (n, k) in carriers().enumerate() {
            let q = std::f32::consts::FRAC_PI_4 * (2 * (n * 7 % 4) + 1) as f32;
            y[carrier_bin(k)] = Complex32::from_polar(1.0, q + slope * k as f32);
        }
        let w: Vec<Complex32> = active
            .iter()
            .map(|&b| {
                let z2 = y[b] * y[b];
                z2 * z2
            })
            .collect();
        let got = span_product(&w).arg() / (4 * SRO_SPAN) as f32;
        assert!((got - slope).abs() < 1e-6, "{got}");
    }

    #[test]
    fn a_walking_clock_measurement_is_left_alone_and_a_clock_off_is_corrected() {
        let slope = |ppm: f32| 2.0 * PI * T_S as f32 * ppm * 1e-6 / T_U as f32;
        // a frame's residual as span_product gives it: four times the slope over SRO_SPAN carriers
        let measure = |d: &mut OfdmDemodulator, ppm: f32| {
            let residual = slope(ppm) - d.sro_slope;
            d.sro_acc = Complex32::from_polar(1.0, 4.0 * SRO_SPAN as f32 * residual);
            d.update_sro(0.0);
        };
        let strong = || {
            let mut d = OfdmDemodulator::new();
            d.snr = 20.0;
            d
        };
        // a single frequency network: +-15 ppm frame to frame around a good clock
        let mut d = strong();
        for n in 0..2000 {
            measure(&mut d, if n % 7 < 3 { 15.0 } else { -12.0 } + 0.5);
            assert_eq!(d.sro_slope, 0.0, "frame {n}");
        }
        // frames of mostly noise, any phase: not measured on a weak signal, and
        // never agreeing enough on a stronger one
        let mut x = 12345u32;
        for snr in [3.0, 20.0] {
            let mut d = strong();
            d.snr = snr;
            for n in 0..2000 {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                d.sro_acc = Complex32::from_polar(1.0, (x >> 8) as f32 / (1 << 24) as f32 * 2.0 * PI);
                d.update_sro(0.0);
                assert_eq!(d.sro_slope, 0.0, "SNR {snr}, frame {n}");
            }
        }
        // a clock off that a weak signal cannot tell
        let mut d = strong();
        d.snr = 5.0;
        for _ in 0..500 {
            measure(&mut d, 58.0);
        }
        assert!(!d.sro_on);
        // a HackRF: 58 ppm off, corrected after about 5 s
        let mut d = strong();
        for _ in 0..49 {
            measure(&mut d, 58.0);
        }
        assert!(!d.sro_on);
        measure(&mut d, 58.0);
        assert!(d.sro_on);
        for _ in 0..50 {
            measure(&mut d, 58.0);
        }
        assert!((d.sro_slope - slope(58.0)).abs() < slope(1.0), "{}", d.sro_slope / slope(1.0));
    }

    #[test]
    fn each_carrier_turns_by_its_index() {
        let active: Vec<usize> = carriers().map(carrier_bin).collect();
        let mut y = vec![Complex32::new(1.0, 0.0); T_U];
        derotate(&mut y, &active, 0.001);
        for k in [-768, -400, -1, 1, 300, 768] {
            let p = y[carrier_bin(k)].arg();
            assert!((p - 0.001 * k as f32).abs() < 1e-4, "{k}: {p}");
            assert!((y[carrier_bin(k)].norm() - 1.0).abs() < 1e-4);
        }
    }

    #[test]
    fn the_null_window_for_tii_keeps_clear_of_the_paths() {
        let adv = 48;
        // one path: the middle of the null symbol
        assert_eq!(null_window_back(&cir(&[(0, 1.0)], adv), adv), 304);
        // pre-echoes of 260 and 310 samples (-14 and -24 dB) and a late path of
        // 185: clear of all of them (310..423), about the middle
        let b = null_window_back(&cir(&[(0, 1.0), (-260, 0.04), (-310, 0.004), (185, 0.02)], adv), adv);
        assert!((320..=416).contains(&b), "{b}");
        // a late path of 400: the window starts after the symbol before ends
        let b = null_window_back(&cir(&[(0, 1.0), (400, 0.1)], adv), adv);
        assert!(b <= 208, "{b}");
        // a path 40 dB down does not count
        assert_eq!(null_window_back(&cir(&[(0, 1.0), (-500, 1e-4)], adv), adv), 304);
    }

    // the version of before (a sum over the paths for every shift), as it was
    fn old_shift(pdp: &[f32], noise: f32) -> Option<i32> {
        let floor = K as f32 * noise;
        let paths: Vec<(i32, f32)> = pdp
            .iter()
            .enumerate()
            .filter(|(_, &p)| p > 3.0 * floor)
            .map(|(i, &p)| (if i >= T_U / 2 { i as i32 - T_U as i32 } else { i as i32 }, p - floor))
            .collect();
        if paths.is_empty() {
            return None;
        }
        let cost = |s: i32| -> f32 {
            paths
                .iter()
                .map(|&(a, p)| {
                    let a = a - s;
                    let over = if a < 0 {
                        -a
                    } else if a > T_G as i32 {
                        a - T_G as i32
                    } else {
                        0
                    };
                    p * over as f32
                })
                .sum()
        };
        let total: f32 = paths.iter().map(|p| p.1).sum();
        let costs: Vec<(i32, f32)> = (-(T_G as i32)..=(T_G as i32)).map(|s| (s, cost(s))).collect();
        let min = costs.iter().map(|c| c.1).fold(f32::INFINITY, f32::min);
        // smallest shift within a tolerance (all power overlapping by one sample,
        // about -33 dB of interference) of the best position
        costs.iter().filter(|c| c.1 <= min + total).min_by_key(|c| c.0.abs()).map(|c| c.0)
    }

    #[test]
    fn the_window_shift_is_the_one_of_before() {
        // pseudo-random profiles: a few strong paths (pre-echoes, echoes beyond
        // the guard interval), a noise floor
        let mut x = 12345u32;
        let mut rnd = || {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as f32 / u32::MAX as f32
        };
        for case in 0..300 {
            let noise = 0.01 + rnd() * 0.05;
            let floor = K as f32 * noise;
            let mut pdp: Vec<f32> = (0..T_U).map(|_| floor * (0.2 + rnd())).collect();
            let paths = 1 + (rnd() * 40.0) as usize;
            for _ in 0..paths {
                let d = (rnd() * T_U as f32) as usize % T_U;
                pdp[d] += floor * (2.0 + rnd() * 3000.0);
            }
            if case % 7 == 0 {
                // an empty profile now and then
                pdp.iter_mut().for_each(|p| *p = floor);
            }
            assert_eq!(best_window_shift(&pdp, noise), old_shift(&pdp, noise), "case {case}");
        }
    }
}

#[cfg(test)]
mod soft_bit_tests {
    use super::*;

    #[test]
    fn max_star_is_the_log_of_the_sum() {
        for &(a, b) in &[(0.0f32, 0.0f32), (1.0, -1.0), (-3.2, 2.5), (10.0, 9.9), (5.0, -5.0), (0.3, 7.9), (-20.0, 1.0)] {
            let exact = (a.exp() + b.exp()).ln();
            assert!((max_star(a, b) - exact).abs() < 0.005, "{a} {b}: {} vs {exact}", max_star(a, b));
        }
        assert_eq!(max_star(f32::NEG_INFINITY, 2.0), 2.0);
    }

    /// QPSK carriers of symbol `l` with a phase growing by `slope` per carrier
    /// (a timing error) and noise: the slope is measured from the decisions.
    fn measured(slope: f32, l: usize, noise: f32) -> Option<f32> {
        let active: Vec<usize> = carriers().map(carrier_bin).collect();
        let mut ccur = vec![Complex32::new(0.0, 0.0); T_U];
        let mut resid = vec![Complex32::new(0.0, 0.0); T_U];
        let mut seed = 0x9e37_79b9u32;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as f32 / u32::MAX as f32
        };
        let base = if l & 1 == 1 { std::f32::consts::FRAC_PI_4 } else { 0.0 };
        for &b in &active {
            let k = carrier_of(b) as f32;
            let q = (rnd() * 4.0).floor() * std::f32::consts::FRAC_PI_2;
            let n = Complex32::new(rnd() - 0.5, rnd() - 0.5) * noise;
            ccur[b] = Complex32::from_polar(1.0, base + q + slope * k) + n;
        }
        timing_residual(&ccur, &active, &mut resid)
    }

    #[test]
    fn a_timing_error_is_measured_from_the_decided_symbols() {
        // 0.5 ppm of the sample clock over 40 symbols, and more
        for &slope in &[0.0f32, 1.6e-4, -1.6e-4, 1.5e-3, -2.5e-3, 1.0e-2] {
            for l in [2usize, 3] {
                let m = measured(slope, l, 0.6).expect("measured");
                assert!((m - slope).abs() < 2e-5, "slope {slope} symbol {l}: measured {m}");
            }
        }
    }

    #[test]
    fn noise_alone_gives_no_timing() {
        let active: Vec<usize> = carriers().map(carrier_bin).collect();
        let mut seed = 7u32;
        let ccur: Vec<Complex32> = (0..T_U)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                Complex32::from_polar(1.0, (seed >> 8) as f32 / (1u32 << 24) as f32 * std::f32::consts::TAU)
            })
            .collect();
        let mut resid = vec![Complex32::new(0.0, 0.0); T_U];
        assert!(timing_residual(&ccur, &active, &mut resid).is_none());
    }

    /// What the points show matches the SNR of their phase noise (the
    /// variance of a product's phase is 1/SNR), in the range that is shown.
    #[test]
    fn the_mer_of_the_points_is_the_snr_of_their_noise() {
        let mut seed = 99u32;
        let mut normal = || {
            let mut u = || {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                ((seed >> 8) as f32 + 0.5) / (1u32 << 24) as f32
            };
            let (a, b) = (u(), u());
            (-2.0 * a.ln()).sqrt() * (std::f32::consts::TAU * b).cos()
        };
        for snr_db in [5.0f32, 10.0, 20.0, 30.0] {
            let sd = (1.0 / 10f32.powf(snr_db / 10.0)).sqrt();
            let (mut c4, mut abs) = (0f32, 0f32);
            for _ in 0..3 {
                let (mut sum, mut a1, mut a2) = (Complex32::new(0.0, 0.0), 0f32, 0f32);
                for k in 0..K {
                    let phase = std::f32::consts::FRAC_PI_4 * (2 * (k % 4) + 1) as f32 + sd * normal();
                    let z = Complex32::from_polar(1.0, phase);
                    let z2 = z * z;
                    sum += z2 * z2;
                    a1 += 1.0;
                    a2 += 1.0;
                }
                c4 += (sum.norm_sqr() - a2).max(0.0).sqrt();
                abs += a1;
            }
            let mer = mer_db(c4, abs);
            assert!((mer - snr_db).abs() < 1.0, "{snr_db} dB: {mer:.1}");
        }
    }
}
