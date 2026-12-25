//! DAB transmission mode I constants, band III channel table, phase reference
//! symbol and frequency interleaving (ETSI EN 300 401 clause 14).

use num_complex::Complex32;
use std::f32::consts::FRAC_PI_2;

/// Sample rate of the baseband signal.
pub const SAMPLE_RATE: u32 = 2_048_000;
/// Useful symbol length (FFT size).
pub const T_U: usize = 2048;
/// Guard interval length.
pub const T_G: usize = 504;
/// Total symbol length.
pub const T_S: usize = T_U + T_G;
/// Null symbol length.
pub const T_NULL: usize = 2656;
/// Transmission frame length (96 ms).
pub const T_F: usize = 196_608;
/// Number of active carriers.
pub const K: usize = 1536;
/// OFDM symbols per frame, excluding the null symbol.
pub const L: usize = 76;
/// Number of FIC symbols (mode I).
pub const FIC_SYMBOLS: usize = 3;
/// Number of MSC symbols (mode I).
pub const MSC_SYMBOLS: usize = 72;
/// Soft bits carried by one OFDM symbol.
pub const BITS_PER_SYMBOL: usize = 2 * K;
/// Number of CIFs per transmission frame (mode I).
pub const CIFS_PER_FRAME: usize = 4;
/// Capacity units in one CIF.
pub const CIF_CUS: usize = 864;
/// Bits per capacity unit.
pub const CU_BITS: usize = 64;
/// Bits per CIF.
pub const CIF_BITS: usize = CIF_CUS * CU_BITS;
/// FIC soft bits per frame.
pub const FIC_BITS: usize = FIC_SYMBOLS * BITS_PER_SYMBOL;
/// Carrier spacing in Hz.
pub const CARRIER_SPACING: f32 = 1000.0;

/// DAB band III channel (name, centre frequency in kHz).
pub const BAND_III: &[(&str, u32)] = &[
    ("5A", 174_928),
    ("5B", 176_640),
    ("5C", 178_352),
    ("5D", 180_064),
    ("6A", 181_936),
    ("6B", 183_648),
    ("6C", 185_360),
    ("6D", 187_072),
    ("7A", 188_928),
    ("7B", 190_640),
    ("7C", 192_352),
    ("7D", 194_064),
    ("8A", 195_936),
    ("8B", 197_648),
    ("8C", 199_360),
    ("8D", 201_072),
    ("9A", 202_928),
    ("9B", 204_640),
    ("9C", 206_352),
    ("9D", 208_064),
    ("10A", 209_936),
    ("10B", 211_648),
    ("10C", 213_360),
    ("10D", 215_072),
    ("11A", 216_928),
    ("11B", 218_640),
    ("11C", 220_352),
    ("11D", 222_064),
    ("12A", 223_936),
    ("12B", 225_648),
    ("12C", 227_360),
    ("12D", 229_072),
    ("13A", 230_784),
    ("13B", 232_496),
    ("13C", 234_208),
    ("13D", 235_776),
    ("13E", 237_488),
    ("13F", 239_200),
];

/// DAB in cable networks above Band III (e.g. UPC in Switzerland): tuned and
/// scanned only when the receiver's settings allow them.
pub const CABLE: &[(&str, u32)] = &[
    ("16A", 251_936),
    ("16B", 253_648),
    ("16C", 255_360),
    ("16D", 257_072),
    ("17A", 258_928),
    ("17B", 260_640),
    ("17C", 262_352),
    ("17D", 264_064),
];

/// Channels only for ETI / EDI streams, beside the band: they have no frequency,
/// nothing is tuned to them or scanned there over the air.
pub const VIRTUAL: &[&str] =
    &["N1", "N2", "N3", "N4", "N5", "N6", "N7", "N8", "N9", "N10", "N11", "N12", "N13", "N14", "N15", "N16", "N17", "N18", "N19"];

/// The channels of a receiver: Band III, with `cable` the cable ones too.
pub fn channels(cable: bool) -> Vec<(&'static str, u32)> {
    BAND_III.iter().chain(CABLE.iter().filter(|_| cable)).copied().collect()
}

/// The names of all channels, in their order: Band III, cable, the virtual ones.
fn names() -> impl Iterator<Item = &'static str> {
    BAND_III.iter().chain(CABLE).map(|&(n, _)| n).chain(VIRTUAL.iter().copied())
}

/// A channel (of Band III, of cable or a virtual one) by any spelling ("10c"), as it is written.
pub fn canonical_channel(name: &str) -> Option<&'static str> {
    names().find(|n| n.eq_ignore_ascii_case(name.trim()))
}

/// The place of a channel in a list: by frequency, then the virtual ones by number, unknown ones last.
pub fn channel_order(name: &str) -> usize {
    names().position(|n| n.eq_ignore_ascii_case(name)).unwrap_or(usize::MAX)
}

pub fn is_cable(name: &str) -> bool {
    CABLE.iter().any(|(n, _)| n.eq_ignore_ascii_case(name))
}

pub fn is_virtual(name: &str) -> bool {
    VIRTUAL.iter().any(|n| n.eq_ignore_ascii_case(name))
}

/// The centre frequency of a channel in kHz (none: an unknown or a virtual one).
pub fn channel_frequency(name: &str) -> Option<u32> {
    BAND_III.iter().chain(CABLE).find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|&(_, f)| f)
}

pub fn channel_name(freq_khz: u32) -> Option<&'static str> {
    BAND_III.iter().chain(CABLE).find(|&&(_, f)| f == freq_khz).map(|&(n, _)| n)
}

/// FFT bin index of carrier `k` (-768..=768, k != 0).
#[inline]
pub fn carrier_bin(k: i32) -> usize {
    if k < 0 {
        (k + T_U as i32) as usize
    } else {
        k as usize
    }
}

/// Iterator over active carrier indices in ascending order.
pub fn carriers() -> impl Iterator<Item = i32> {
    (-(K as i32) / 2..=(K as i32) / 2).filter(|&k| k != 0)
}

// Phase reference symbol, table 23 of EN 300 401: (k_min, i, n), k' = k_min.
const PRS_TABLE: [(i32, usize, i32); 48] = [
    (-768, 0, 1),
    (-736, 1, 2),
    (-704, 2, 0),
    (-672, 3, 1),
    (-640, 0, 3),
    (-608, 1, 2),
    (-576, 2, 2),
    (-544, 3, 3),
    (-512, 0, 2),
    (-480, 1, 1),
    (-448, 2, 2),
    (-416, 3, 3),
    (-384, 0, 1),
    (-352, 1, 2),
    (-320, 2, 3),
    (-288, 3, 3),
    (-256, 0, 2),
    (-224, 1, 2),
    (-192, 2, 2),
    (-160, 3, 1),
    (-128, 0, 1),
    (-96, 1, 3),
    (-64, 2, 1),
    (-32, 3, 2),
    (1, 0, 3),
    (33, 3, 1),
    (65, 2, 1),
    (97, 1, 1),
    (129, 0, 2),
    (161, 3, 2),
    (193, 2, 1),
    (225, 1, 0),
    (257, 0, 2),
    (289, 3, 2),
    (321, 2, 3),
    (353, 1, 3),
    (385, 0, 0),
    (417, 3, 2),
    (449, 2, 1),
    (481, 1, 3),
    (513, 0, 3),
    (545, 3, 3),
    (577, 2, 3),
    (609, 1, 0),
    (641, 0, 3),
    (673, 3, 0),
    (705, 2, 1),
    (737, 1, 1),
];

const PRS_H: [[i32; 32]; 4] = [
    [0, 2, 0, 0, 0, 0, 1, 1, 2, 0, 0, 0, 2, 2, 1, 1, 0, 2, 0, 0, 0, 0, 1, 1, 2, 0, 0, 0, 2, 2, 1, 1],
    [0, 3, 2, 3, 0, 1, 3, 0, 2, 1, 2, 3, 2, 3, 3, 0, 0, 3, 2, 3, 0, 1, 3, 0, 2, 1, 2, 3, 2, 3, 3, 0],
    [0, 0, 0, 2, 0, 2, 1, 3, 2, 2, 0, 2, 2, 0, 1, 3, 0, 0, 0, 2, 0, 2, 1, 3, 2, 2, 0, 2, 2, 0, 1, 3],
    [0, 1, 2, 1, 0, 3, 3, 2, 2, 3, 2, 1, 2, 1, 3, 2, 0, 1, 2, 1, 0, 3, 3, 2, 2, 3, 2, 1, 2, 1, 3, 2],
];

/// Phase of the phase reference symbol on carrier `k` in multiples of pi/2.
pub fn prs_phase_quadrant(k: i32) -> i32 {
    for &(kmin, i, n) in PRS_TABLE.iter() {
        if k >= kmin && k < kmin + 32 {
            return (PRS_H[i][(k - kmin) as usize] + n) & 3;
        }
    }
    panic!("carrier {k} outside of mode I range")
}

/// Phase reference symbol in FFT bin order (inactive bins are zero).
pub fn prs_bins() -> Vec<Complex32> {
    let mut v = vec![Complex32::new(0.0, 0.0); T_U];
    for k in carriers() {
        let phi = prs_phase_quadrant(k) as f32 * FRAC_PI_2;
        v[carrier_bin(k)] = Complex32::from_polar(1.0, phi);
    }
    v
}

/// Frequency interleaving table: QPSK symbol n is carried on carrier `table[n]`.
pub fn frequency_interleaver() -> Vec<i32> {
    let mut table = Vec::with_capacity(K);
    let mut a = 0usize;
    for _ in 0..T_U {
        if (256..=1792).contains(&a) && a != 1024 {
            table.push(a as i32 - 1024);
        }
        a = (13 * a + 511) % T_U;
    }
    debug_assert_eq!(table.len(), K);
    table
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interleaver_is_permutation() {
        let t = frequency_interleaver();
        let mut seen = std::collections::HashSet::new();
        for &k in &t {
            assert!(k != 0 && k.abs() <= 768);
            assert!(seen.insert(k));
        }
        assert_eq!(seen.len(), K);
    }

    #[test]
    fn cable_channels_only_when_asked() {
        assert_eq!((channels(false).len(), channels(true).len()), (BAND_III.len(), BAND_III.len() + 8));
        assert_eq!((canonical_channel("16a"), canonical_channel(" 12c "), canonical_channel("18A")), (Some("16A"), Some("12C"), None));
        assert_eq!((channel_frequency("17D"), channel_name(251_936)), (Some(264_064), Some("16A")));
        assert!(is_cable("16b") && !is_cable("13F"));
    }

    #[test]
    fn virtual_channels_have_no_frequency_and_come_last() {
        assert_eq!((VIRTUAL.len(), VIRTUAL.first(), VIRTUAL.last()), (19, Some(&"N1"), Some(&"N19")));
        for (i, n) in VIRTUAL.iter().enumerate() {
            assert_eq!((*n, canonical_channel(n), channel_frequency(n)), (format!("N{}", i + 1).as_str(), Some(*n), None));
            assert!(is_virtual(n) && !is_cable(n));
        }
        assert_eq!(
            (canonical_channel(" n7 "), canonical_channel("N0"), canonical_channel("N20"), canonical_channel("N")),
            (Some("N7"), None, None, None)
        );
        // (10N to 12N of older band plans are none of them)
        assert!(is_virtual("n19") && !is_virtual("10N") && !is_virtual("5A"));
        assert_eq!(channel_name(0), None);
        // a tuner knows nothing of them
        assert!(!channels(true).iter().any(|(n, _)| is_virtual(n)));
        let mut order = vec!["N10", "17D", "?", "N2", "13F", "n1", "5A", "10A", "16A", "9D"];
        order.sort_by_key(|c| channel_order(c));
        assert_eq!(order, ["5A", "9D", "10A", "13F", "16A", "17D", "n1", "N2", "N10", "?"]);
    }

    #[test]
    fn channel_lookup() {
        assert_eq!(channel_frequency("12c"), Some(227_360));
        assert_eq!(channel_name(178_352), Some("5C"));
    }
}
