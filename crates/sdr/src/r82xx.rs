//! Gain by stage of the R820T/R828D tuner (rtlsdr_set_tuner_gain_ext,
//! build/rtlsdr-gain-stages.patch).
//!
//! librtlsdr's gain table raises the LNA and the mixer in turn and keeps the
//! VGA at 16.3 dB. Next to strong multiplexes the gain control has to keep
//! the LNA low (it overloads), and the table keeps everything after it low
//! too: on a channel next to strong ones the signal reached the ADC at an RMS of
//! 2.3 of 128, close to its quantisation noise. The same LNA with the VGA and
//! the mixer raised gave 1 dB more SNR (2 s of each in turn for 2 minutes).
//! So when the ceiling stops the table and the level is still low, the stages
//! after the LNA are raised ("boost"): the VGA first (after the IF filter,
//! which keeps the neighbours out of it), then the mixer.

/// Gain steps of the stages in tenths of dB, as in librtlsdr.
const LNA_STEPS: [i32; 16] = [0, 9, 13, 40, 38, 13, 31, 22, 26, 31, 26, 14, 19, 5, 35, 13];
const MIXER_STEPS: [i32; 16] = [0, 5, 10, 10, 19, 9, 10, 25, 17, 10, 8, 16, 13, 6, 3, -8];
const VGA_STEPS: [i32; 16] = [0, 26, 26, 30, 42, 35, 24, 13, 14, 32, 36, 34, 35, 37, 35, 36];
/// The VGA librtlsdr sets with a manual gain (16.3 dB), the highest one a
/// boost takes (about 26.5 dB), and the highest mixer index (the last step
/// of the table lowers the gain).
const VGA_TABLE: usize = 8;
const VGA_TOP: usize = 11;
const MIXER_TOP: usize = 14;

/// The tuner types of rtlsdr_get_tuner_type with these stages (R820T, R828D).
pub fn has_stages(tuner_type: i32) -> bool {
    matches!(tuner_type, 5 | 6)
}

/// LNA and mixer indices librtlsdr sets for a gain of its table (tenths of dB).
pub fn table_stages(gain: i32) -> (usize, usize) {
    let (mut total, mut lna, mut mix) = (0, 0, 0);
    for _ in 0..15 {
        if total >= gain {
            break;
        }
        lna += 1;
        total += LNA_STEPS[lna];
        if total >= gain {
            break;
        }
        mix += 1;
        total += MIXER_STEPS[mix];
    }
    (lna, mix)
}

/// Mixer and VGA indices of a boost by `step` over a table setting whose
/// mixer is at `mix`: the VGA up to VGA_TOP one step at a time, then the
/// mixer two at a time up to MIXER_TOP.
pub fn boost_stages(mix: usize, step: usize) -> (usize, usize) {
    let vga = (VGA_TABLE + step).min(VGA_TOP);
    let rest = step - (vga - VGA_TABLE);
    ((mix + 2 * rest).min(MIXER_TOP.max(mix)), vga)
}

/// The largest boost over a table setting with the mixer at `mix`.
pub fn boost_max(mix: usize) -> usize {
    (VGA_TOP - VGA_TABLE) + MIXER_TOP.saturating_sub(mix).div_ceil(2)
}

fn sum(steps: &[i32; 16], index: usize) -> i32 {
    steps[..=index.min(15)].iter().sum()
}

/// The gain of a setting of the three stages (tenths of dB), on the scale of
/// librtlsdr's table (the VGA counted from the one that table keeps), so the
/// same tuner in another receiver (an Airspy) shows comparable gains.
pub fn stages_gain(lna: usize, mix: usize, vga: usize) -> i32 {
    sum(&LNA_STEPS, lna) + sum(&MIXER_STEPS, mix) + sum(&VGA_STEPS, vga) - sum(&VGA_STEPS, VGA_TABLE)
}

/// What a boost adds to the gain of a table setting (tenths of dB).
pub fn boost_gain(mix: usize, step: usize) -> i32 {
    let (m, v) = boost_stages(mix, step);
    sum(&MIXER_STEPS, m) - sum(&MIXER_STEPS, mix) + sum(&VGA_STEPS, v) - sum(&VGA_STEPS, VGA_TABLE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_gains_are_their_stages() {
        // (settings a gain sweep started from)
        assert_eq!(table_stages(229), (7, 6));
        assert_eq!(table_stages(402), (11, 11));
        assert_eq!(table_stages(0), (0, 0));
        assert_eq!(table_stages(496), (15, 14));
    }

    #[test]
    fn a_boost_raises_the_vga_then_the_mixer_and_its_gain_grows() {
        assert_eq!(boost_stages(6, 0), (6, 8));
        assert_eq!(boost_stages(6, 3), (6, 11));
        assert_eq!(boost_stages(6, 4), (8, 11));
        assert_eq!(boost_stages(6, boost_max(6)), (14, 11));
        assert_eq!(boost_max(14), 3);
        let mut last = 0;
        for step in 1..=boost_max(6) {
            let g = boost_gain(6, step);
            assert!(g > last, "step {step}: {g}");
            last = g;
        }
        // VGA 8 to 11 and mixer 6 to 14: about 20 dB
        assert_eq!(last, 98 + 102);
    }
}
