//! Stereo PCM sample mixer for game-supplied WAV clips.
//! Playback only: no synthesis, device I/O, or extra crates.

use std::collections::HashMap;
use std::sync::Arc;

const OUTPUT_RATE: f64 = 48_000.0;
const MAX_SHOTS: usize = 32;
const MAX_LOOPS: usize = 32;
const MAX_FRAMES: usize = 32 * 1024 * 1024;
const MIN_RATE: u32 = 1_000;
const MAX_RATE: u32 = 192_000;
const MAX_PLAY_RATE: f32 = 8.0;
const SMOOTH: f32 = 1.0 / (0.005 * 48_000.0);
const MAX_PEAKS: usize = 4;
const EQ_RATE: f32 = 48_000.0;
const MIN_EQ_HZ: f32 = 20.0;
const MAX_EQ_HZ: f32 = 20_000.0;
const MIN_EQ_Q: f32 = 0.1;
const MAX_EQ_Q: f32 = 18.0;
const MAX_EQ_GAIN_DB: f32 = 24.0;
const LOWPASS_Q: f32 = std::f32::consts::FRAC_1_SQRT_2;

#[derive(Clone)]
struct Clip {
    samples: Vec<f32>,
    frames: usize,
    sample_rate: u32,
}

struct Voice {
    clip: Arc<Clip>,
    pos: f64,
    gain: f32,
    pan: f32,
    rate: f32,
    target_gain: f32,
    target_pan: f32,
    target_rate: f32,
    looping: bool,
    key: String,
    eq: Equalizer,
}

#[derive(Clone, Copy, Default)]
struct BiquadState {
    z1: f32,
    z2: f32,
}

#[derive(Clone, Copy)]
struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
}

/// Stereo biquad chain: optional low-pass plus up to four peaking bands.
#[derive(Clone, Copy)]
struct Equalizer {
    lowpass: Biquad,
    peaks: [Biquad; MAX_PEAKS],
    left: [BiquadState; MAX_PEAKS + 1],
    right: [BiquadState; MAX_PEAKS + 1],
    lowpass_on: bool,
    peak_on: [bool; MAX_PEAKS],
}

/// Mixes looping voices and one-shots into interleaved 48 kHz stereo PCM.
#[derive(Default)]
pub struct Mixer {
    clips: HashMap<String, Arc<Clip>>,
    loops: HashMap<usize, Voice>,
    shots: Vec<Voice>,
}

impl Mixer {
    /// Decode a PCM WAV16 mono or stereo buffer and store it under `key`.
    pub fn insert(&mut self, key: &str, wav: &[u8]) -> Result<(), String> {
        if key.is_empty() {
            return Err("Expected a clip key".into());
        }
        let clip = decode_wav(wav)?;
        self.clips.insert(key.to_owned(), Arc::new(clip));
        Ok(())
    }

    /// Alias a time range of `bank` as `key`. Times are seconds in the bank.
    pub fn clip(&mut self, key: &str, bank: &str, start: f32, length: f32) -> Result<(), String> {
        if key.is_empty() {
            return Err("Expected a clip key".into());
        }
        if !start.is_finite() || start < 0.0 {
            return Err("Expected a non-negative clip start".into());
        }
        if !length.is_finite() || length <= 0.0 {
            return Err("Expected a positive clip length".into());
        }
        let source = self
            .clips
            .get(bank)
            .ok_or_else(|| format!("Unknown bank {bank}"))?
            .clone();
        let rate = source.sample_rate as f64;
        let start_frame = (f64::from(start) * rate).floor() as usize;
        if start_frame >= source.frames {
            return Err("Clip start is past the bank".into());
        }
        let want = (f64::from(length) * rate).round() as usize;
        if want == 0 {
            return Err("Clip length is shorter than one sample".into());
        }
        let end = start_frame.saturating_add(want).min(source.frames);
        let frames = end - start_frame;
        let mut samples = Vec::with_capacity(frames * 2);
        samples.extend_from_slice(&source.samples[start_frame * 2..end * 2]);
        self.clips.insert(
            key.to_owned(),
            Arc::new(Clip {
                samples,
                frames,
                sample_rate: source.sample_rate,
            }),
        );
        Ok(())
    }

    /// Start or update a continuous looping voice. Gain and rate slew toward the new values.
    pub fn voice(&mut self, id: usize, key: &str, gain: f32, pan: f32, rate: f32) {
        if key.is_empty() {
            self.loops.remove(&id);
            return;
        }
        let Some(clip) = self.clips.get(key).cloned() else {
            self.loops.remove(&id);
            return;
        };
        let gain = finite_or_zero(gain);
        let pan = sanitize_pan(pan);
        let rate = sanitize_rate(rate);
        let mut eq = Equalizer::bypass();
        if let Some(voice) = self.loops.get_mut(&id) {
            if voice.key == key {
                voice.target_gain = gain;
                voice.target_pan = pan;
                voice.target_rate = rate;
                return;
            }
            eq = voice.eq;
        } else if self.loops.len() >= MAX_LOOPS {
            if let Some(oldest) = self.loops.keys().copied().min() {
                self.loops.remove(&oldest);
            }
        }
        self.loops.insert(
            id,
            Voice {
                clip,
                pos: 0.0,
                gain,
                pan,
                rate,
                target_gain: gain,
                target_pan: pan,
                target_rate: rate,
                looping: true,
                key: key.to_owned(),
                eq,
            },
        );
    }

    /// Apply a reusable 48 kHz equalizer to an existing looping voice.
    /// `lowpass_hz` of 0 disables the low-pass. Each peak is `(Hz, Q, gain_db)`.
    /// At most four peaks are used. Stereo biquad state is kept across updates.
    pub fn equalize(&mut self, id: usize, lowpass_hz: f32, peaks: &[(f32, f32, f32)]) {
        let Some(voice) = self.loops.get_mut(&id) else {
            return;
        };
        voice.eq.configure(lowpass_hz, peaks);
    }

    /// Queue a bounded one-shot. Oldest shots are dropped when the pool is full.
    pub fn play(&mut self, key: &str, gain: f32, pan: f32, rate: f32) {
        let Some(clip) = self.clips.get(key).cloned() else {
            return;
        };
        let rate = sanitize_rate(rate);
        if rate <= 0.0 {
            return;
        }
        if self.shots.len() >= MAX_SHOTS {
            self.shots.remove(0);
        }
        let gain = finite_or_zero(gain);
        let pan = sanitize_pan(pan);
        self.shots.push(Voice {
            clip,
            pos: 0.0,
            gain,
            pan,
            rate,
            target_gain: gain,
            target_pan: pan,
            target_rate: rate,
            looping: false,
            key: key.to_owned(),
            eq: Equalizer::bypass(),
        });
    }

    /// Stop every voice. Loaded clips and banks stay available.
    pub fn clear(&mut self) {
        self.loops.clear();
        self.shots.clear();
    }

    /// Fill `output` with interleaved stereo frames at 48 kHz.
    pub fn render(&mut self, output: &mut [f32]) {
        output.fill(0.0);
        // Walk the voice tables once. Contributions to each frame still
        // arrive in the original order (loops, then shots).
        for voice in self.loops.values_mut().chain(&mut self.shots) {
            mix_block(voice, output);
        }
        self.shots
            .retain(|voice| voice.pos < voice.clip.frames as f64);
    }
}

fn mix_block(voice: &mut Voice, output: &mut [f32]) {
    let frames = voice.clip.frames as f64;
    let ratio = voice.clip.sample_rate as f64 / OUTPUT_RATE;
    let silent = voice.gain == 0.0 && voice.target_gain == 0.0 && voice.eq.at_rest();
    let filtered = voice.eq.lowpass_on || voice.eq.peak_on.contains(&true);
    for stereo in output.chunks_exact_mut(2) {
        if voice.pos >= frames {
            break;
        }
        voice.pan += (voice.target_pan - voice.pan) * SMOOTH;
        voice.rate += (voice.target_rate - voice.rate) * SMOOTH;
        // Zero gain alone does not imply silence while filters ring out.
        // Always slew pan/rate and advance phase sample by sample, even muted.
        if !silent {
            voice.gain += (voice.target_gain - voice.gain) * SMOOTH;
            let (src_l, src_r) = sample_clip(&voice.clip, voice.pos, voice.looping);
            let pan = voice.pan.clamp(-1.0, 1.0);
            let gain_l = voice.gain * (1.0 - pan.max(0.0));
            let gain_r = voice.gain * (1.0 + pan.min(0.0));
            let mut left = finite_or_zero(src_l * gain_l);
            let mut right = finite_or_zero(src_r * gain_r);
            if filtered {
                voice.eq.process(&mut left, &mut right);
            }
            stereo[0] += left;
            stereo[1] += right;
        }
        voice.pos += ratio * f64::from(voice.rate.max(0.0));
        if voice.looping && voice.pos >= frames {
            voice.pos = voice.pos.rem_euclid(frames);
        }
    }
}

fn sample_clip(clip: &Clip, pos: f64, looping: bool) -> (f32, f32) {
    // The caller keeps phase in [0, frames), so truncation equals floor.
    let frames = clip.frames;
    let i0 = pos as usize;
    let frac = (pos - i0 as f64) as f32;
    let (l0, r0) = frame(clip, i0);
    let i1 = if looping && i0 + 1 == frames {
        0
    } else {
        i0 + 1
    };
    let (l1, r1) = if i1 < frames {
        frame(clip, i1)
    } else {
        (0.0, 0.0)
    };
    (l0 + (l1 - l0) * frac, r0 + (r1 - r0) * frac)
}

fn frame(clip: &Clip, index: usize) -> (f32, f32) {
    let i = index * 2;
    (clip.samples[i], clip.samples[i + 1])
}

fn decode_wav(wav: &[u8]) -> Result<Clip, String> {
    if wav.len() < 12 || &wav[0..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        return Err("Expected a RIFF WAVE buffer".into());
    }
    let mut offset = 12usize;
    let mut fmt: Option<&[u8]> = None;
    let mut data: Option<&[u8]> = None;
    while offset + 8 <= wav.len() {
        let id = &wav[offset..offset + 4];
        let size = read_u32(wav, offset + 4)? as usize;
        let start = offset + 8;
        let end = start
            .checked_add(size)
            .ok_or_else(|| "WAV chunk overflow".to_string())?;
        if end > wav.len() {
            return Err("Truncated WAV chunk".into());
        }
        if id == b"fmt " {
            fmt = Some(&wav[start..end]);
        } else if id == b"data" {
            data = Some(&wav[start..end]);
        }
        offset = end + (size & 1);
    }
    let fmt = fmt.ok_or_else(|| "WAV missing fmt chunk".to_string())?;
    let data = data.ok_or_else(|| "WAV missing data chunk".to_string())?;
    if fmt.len() < 16 {
        return Err("WAV fmt chunk is too small".into());
    }
    let format = read_u16(fmt, 0)?;
    let channels = read_u16(fmt, 2)?;
    let sample_rate = read_u32(fmt, 4)?;
    let bits = read_u16(fmt, 14)?;
    if format != 1 {
        return Err("Expected PCM WAV".into());
    }
    if bits != 16 {
        return Err("Expected 16-bit PCM".into());
    }
    if channels != 1 && channels != 2 {
        return Err("Expected mono or stereo WAV".into());
    }
    if !(MIN_RATE..=MAX_RATE).contains(&sample_rate) {
        return Err("Unsupported WAV sample rate".into());
    }
    let block = usize::from(channels) * 2;
    if data.len() < block || data.len() % block != 0 {
        return Err("WAV data is not aligned to PCM frames".into());
    }
    let frames = data.len() / block;
    if frames == 0 || frames > MAX_FRAMES {
        return Err("WAV frame count is out of range".into());
    }
    let mut samples = Vec::with_capacity(frames * 2);
    if channels == 1 {
        for chunk in data.chunks_exact(2) {
            let s = i16_to_f32(i16::from_le_bytes([chunk[0], chunk[1]]));
            samples.push(s);
            samples.push(s);
        }
    } else {
        for chunk in data.chunks_exact(4) {
            samples.push(i16_to_f32(i16::from_le_bytes([chunk[0], chunk[1]])));
            samples.push(i16_to_f32(i16::from_le_bytes([chunk[2], chunk[3]])));
        }
    }
    Ok(Clip {
        samples,
        frames,
        sample_rate,
    })
}

fn i16_to_f32(sample: i16) -> f32 {
    f32::from(sample) / 32768.0
}

fn read_u16(buf: &[u8], offset: usize) -> Result<u16, String> {
    let bytes = buf
        .get(offset..offset + 2)
        .ok_or_else(|| "Truncated WAV field".to_string())?;
    Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn read_u32(buf: &[u8], offset: usize) -> Result<u32, String> {
    let bytes = buf
        .get(offset..offset + 4)
        .ok_or_else(|| "Truncated WAV field".to_string())?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn finite_or_zero(value: f32) -> f32 {
    if value.is_finite() {
        value
    } else {
        0.0
    }
}

fn sanitize_pan(pan: f32) -> f32 {
    if pan.is_finite() {
        pan.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

fn sanitize_rate(rate: f32) -> f32 {
    if rate.is_finite() {
        rate.clamp(0.0, MAX_PLAY_RATE)
    } else {
        0.0
    }
}

impl Biquad {
    fn bypass() -> Self {
        Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
        }
    }

    fn process(&self, input: f32, state: &mut BiquadState) -> f32 {
        // Input was sanitized at the mixer boundary or by the prior stage.
        let x = input;
        let y = self.b0 * x + state.z1;
        state.z1 = self.b1 * x - self.a1 * y + state.z2;
        state.z2 = self.b2 * x - self.a2 * y;
        if y.is_finite() && state.z1.is_finite() && state.z2.is_finite() {
            y
        } else {
            state.z1 = 0.0;
            state.z2 = 0.0;
            0.0
        }
    }
}

impl Equalizer {
    fn bypass() -> Self {
        Self {
            lowpass: Biquad::bypass(),
            peaks: [Biquad::bypass(); MAX_PEAKS],
            left: [BiquadState::default(); MAX_PEAKS + 1],
            right: [BiquadState::default(); MAX_PEAKS + 1],
            lowpass_on: false,
            peak_on: [false; MAX_PEAKS],
        }
    }

    fn configure(&mut self, lowpass_hz: f32, peaks: &[(f32, f32, f32)]) {
        if lowpass_hz.is_finite() && lowpass_hz > 0.0 {
            self.lowpass = lowpass_biquad(lowpass_hz);
            self.lowpass_on = true;
        } else {
            self.lowpass = Biquad::bypass();
            self.lowpass_on = false;
            self.left[0] = BiquadState::default();
            self.right[0] = BiquadState::default();
        }
        let count = peaks.len().min(MAX_PEAKS);
        for index in 0..MAX_PEAKS {
            let slot = index + 1;
            if index < count {
                if let Some(filter) = peak_biquad(peaks[index]) {
                    self.peaks[index] = filter;
                    self.peak_on[index] = true;
                    continue;
                }
            }
            self.peaks[index] = Biquad::bypass();
            self.peak_on[index] = false;
            self.left[slot] = BiquadState::default();
            self.right[slot] = BiquadState::default();
        }
    }

    fn at_rest(&self) -> bool {
        self.left
            .iter()
            .chain(&self.right)
            .all(|s| s.z1 == 0.0 && s.z2 == 0.0)
    }

    fn process(&mut self, left: &mut f32, right: &mut f32) {
        let mut sample_l = *left;
        let mut sample_r = *right;
        if self.lowpass_on {
            sample_l = self.lowpass.process(sample_l, &mut self.left[0]);
            sample_r = self.lowpass.process(sample_r, &mut self.right[0]);
        }
        for index in 0..MAX_PEAKS {
            if self.peak_on[index] {
                let slot = index + 1;
                sample_l = self.peaks[index].process(sample_l, &mut self.left[slot]);
                sample_r = self.peaks[index].process(sample_r, &mut self.right[slot]);
            }
        }
        *left = sample_l;
        *right = sample_r;
    }
}

fn clamp_eq_hz(hz: f32) -> f32 {
    hz.clamp(MIN_EQ_HZ, MAX_EQ_HZ)
}

fn normalize_biquad(b0: f32, b1: f32, b2: f32, a0: f32, a1: f32, a2: f32) -> Biquad {
    if !a0.is_finite() || a0.abs() < 1e-12 {
        return Biquad::bypass();
    }
    let inv = 1.0 / a0;
    let filter = Biquad {
        b0: b0 * inv,
        b1: b1 * inv,
        b2: b2 * inv,
        a1: a1 * inv,
        a2: a2 * inv,
    };
    if filter.b0.is_finite()
        && filter.b1.is_finite()
        && filter.b2.is_finite()
        && filter.a1.is_finite()
        && filter.a2.is_finite()
    {
        filter
    } else {
        Biquad::bypass()
    }
}

fn lowpass_biquad(hz: f32) -> Biquad {
    let freq = clamp_eq_hz(hz);
    let w0 = 2.0 * std::f32::consts::PI * freq / EQ_RATE;
    let cos_w0 = w0.cos();
    let sin_w0 = w0.sin();
    let alpha = sin_w0 / (2.0 * LOWPASS_Q);
    let b0 = (1.0 - cos_w0) * 0.5;
    let b1 = 1.0 - cos_w0;
    let b2 = b0;
    let a0 = 1.0 + alpha;
    let a1 = -2.0 * cos_w0;
    let a2 = 1.0 - alpha;
    normalize_biquad(b0, b1, b2, a0, a1, a2)
}

fn peak_biquad(peak: (f32, f32, f32)) -> Option<Biquad> {
    let (hz, q, gain_db) = peak;
    if !hz.is_finite() || !q.is_finite() || !gain_db.is_finite() || hz <= 0.0 || q <= 0.0 {
        return None;
    }
    let freq = clamp_eq_hz(hz);
    let q = q.clamp(MIN_EQ_Q, MAX_EQ_Q);
    let gain_db = gain_db.clamp(-MAX_EQ_GAIN_DB, MAX_EQ_GAIN_DB);
    let amp = 10f32.powf(gain_db / 40.0);
    if !amp.is_finite() || amp <= 0.0 {
        return None;
    }
    let w0 = 2.0 * std::f32::consts::PI * freq / EQ_RATE;
    let cos_w0 = w0.cos();
    let sin_w0 = w0.sin();
    let alpha = sin_w0 / (2.0 * q);
    let b0 = 1.0 + alpha * amp;
    let b1 = -2.0 * cos_w0;
    let b2 = 1.0 - alpha * amp;
    let a0 = 1.0 + alpha / amp;
    let a1 = b1;
    let a2 = 1.0 - alpha / amp;
    Some(normalize_biquad(b0, b1, b2, a0, a1, a2))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav_pcm16(channels: u16, rate: u32, samples: &[i16]) -> Vec<u8> {
        let data_len = (samples.len() * 2) as u32;
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        let byte_rate = rate * u32::from(channels) * 2;
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&(channels * 2).to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        for sample in samples {
            out.extend_from_slice(&sample.to_le_bytes());
        }
        out
    }

    fn energy(buf: &[f32]) -> f32 {
        buf.iter().map(|s| s * s).sum()
    }

    fn channel_energy(buf: &[f32], channel: usize) -> f32 {
        buf.iter().skip(channel).step_by(2).map(|s| s * s).sum()
    }

    #[test]
    fn muted_loop_resumes_with_exact_phase_pan_and_rate() {
        let mut mixer = Mixer::default();
        mixer
            .insert("tiny", &wav_pcm16(1, 192_000, &[1000, 2000, -3000]))
            .unwrap();
        mixer.voice(1, "tiny", 0., -0.5, 8.);
        mixer.voice(1, "tiny", 0., 0.6, 0.75);
        let mut out = [1.; 513];
        mixer.render(&mut out);
        assert!(out.iter().all(|&sample| sample == 0.));
        let (mut pan, mut rate, mut pos) = (-0.5f32, 8f32, 0f64);
        for _ in 0..256 {
            pan += (0.6 - pan) * SMOOTH;
            rate += (0.75 - rate) * SMOOTH;
            pos = (pos + 4. * f64::from(rate)).rem_euclid(3.);
        }
        let muted = &mixer.loops[&1];
        assert_eq!((muted.pan, muted.rate, muted.pos), (pan, rate, pos));
        mixer.voice(1, "tiny", 1., 0.6, 0.75);
        mixer.render(&mut out);
        assert!(energy(&out) > 0.);
    }

    #[test]
    fn zero_gain_preserves_filter_tail_and_one_shot_end() {
        let mut mixer = Mixer::default();
        let wav = wav_pcm16(1, 48_000, &[20000]);
        mixer.insert("pulse", &wav).unwrap();
        mixer.insert("next", &wav).unwrap();
        mixer.voice(1, "pulse", 1., 0., 1.);
        mixer.equalize(1, 1000., &[(500., 1., 3.)]);
        mixer.render(&mut [0.; 2]);
        // A key change starts with zero gain but retains the previous EQ.
        mixer.voice(1, "next", 0., 0., 1.);
        mixer.play("pulse", 0., 0., 1.);
        let mut tail = [0.; 64];
        mixer.render(&mut tail);
        assert!(energy(&tail) > 0.);
        assert!(mixer.shots.is_empty());
    }

    #[test]
    fn default_mixer_renders_silence() {
        let mut mixer = Mixer::default();
        let mut out = [1.0f32; 8];
        mixer.render(&mut out);
        assert!(out.iter().all(|s| *s == 0.0));
    }

    #[test]
    fn insert_mono_and_play_one_shot() {
        let mut mixer = Mixer::default();
        let samples = [0i16, 12000, -8000, 4000];
        mixer
            .insert("beep", &wav_pcm16(1, 48_000, &samples))
            .unwrap();
        mixer.play("beep", 1.0, 0.0, 1.0);
        let mut out = vec![0.0f32; 16];
        mixer.render(&mut out);
        assert!(energy(&out) > 0.0);
        assert!((out[2] - 12000.0 / 32768.0).abs() < 1e-5);
        assert_eq!(out[2], out[3]);
        mixer.render(&mut out);
        assert!(energy(&out) < 1e-8);
    }

    #[test]
    fn insert_stereo_keeps_channels() {
        let mut mixer = Mixer::default();
        let samples = [10000i16, -20000, 3000, 4000];
        mixer
            .insert("pair", &wav_pcm16(2, 48_000, &samples))
            .unwrap();
        mixer.play("pair", 1.0, 0.0, 1.0);
        let mut out = [0.0f32; 4];
        mixer.render(&mut out);
        assert!((out[0] - 10000.0 / 32768.0).abs() < 1e-5);
        assert!((out[1] + 20000.0 / 32768.0).abs() < 1e-5);
    }

    #[test]
    fn rejects_non_pcm16_and_bad_headers() {
        let mut mixer = Mixer::default();
        assert!(mixer.insert("x", b"not a wav").is_err());
        let mut eight = wav_pcm16(1, 48_000, &[1, 2, 3, 4]);
        eight[34] = 8;
        eight[35] = 0;
        assert!(mixer.insert("x", &eight).is_err());
        assert!(mixer.insert("", &wav_pcm16(1, 48_000, &[1])).is_err());
        let mut three = wav_pcm16(1, 48_000, &[1, 2]);
        three[22] = 3;
        three[23] = 0;
        assert!(mixer.insert("x", &three).is_err());
    }

    #[test]
    fn clip_selects_a_bank_region() {
        let mut mixer = Mixer::default();
        let samples: Vec<i16> = (0..48).map(|i| if i < 24 { 0 } else { 16000 }).collect();
        mixer
            .insert("bank", &wav_pcm16(1, 48_000, &samples))
            .unwrap();
        mixer
            .clip("tail", "bank", 24.0 / 48_000.0, 24.0 / 48_000.0)
            .unwrap();
        mixer.play("tail", 1.0, 0.0, 1.0);
        let mut out = vec![0.0f32; 8];
        mixer.render(&mut out);
        assert!(out[0] > 0.4);
        mixer.play("bank", 1.0, 0.0, 1.0);
        mixer.clear();
        mixer.play("tail", 1.0, 0.0, 1.0);
        mixer.render(&mut out);
        assert!(out[0] > 0.4);
    }

    #[test]
    fn clip_rejects_missing_bank_and_bad_times() {
        let mut mixer = Mixer::default();
        mixer
            .insert("bank", &wav_pcm16(1, 8_000, &[1, 2, 3, 4]))
            .unwrap();
        assert!(mixer.clip("a", "missing", 0.0, 0.1).is_err());
        assert!(mixer.clip("a", "bank", -0.1, 0.1).is_err());
        assert!(mixer.clip("a", "bank", 0.0, 0.0).is_err());
        assert!(mixer.clip("a", "bank", 1.0, 0.1).is_err());
    }

    #[test]
    fn voice_loops_until_cleared() {
        let mut mixer = Mixer::default();
        mixer
            .insert("hum", &wav_pcm16(1, 48_000, &[8000, -8000]))
            .unwrap();
        mixer.voice(1, "hum", 1.0, 0.0, 1.0);
        let mut first = vec![0.0f32; 16];
        mixer.render(&mut first);
        let mut later = vec![0.0f32; 16];
        mixer.render(&mut later);
        assert!(energy(&first) > 0.0);
        assert!(energy(&later) > 0.0);
        mixer.clear();
        mixer.render(&mut later);
        assert!(energy(&later) < 1e-8);
        mixer.play("hum", 1.0, 0.0, 1.0);
        mixer.render(&mut later);
        assert!(energy(&later) > 0.0);
    }

    #[test]
    fn voice_slews_gain_instead_of_jumping() {
        let mut mixer = Mixer::default();
        mixer
            .insert("hum", &wav_pcm16(1, 48_000, &[20000; 64]))
            .unwrap();
        mixer.voice(7, "hum", 0.0, 0.0, 1.0);
        let mut warmup = vec![0.0f32; 32];
        mixer.render(&mut warmup);
        mixer.voice(7, "hum", 1.0, 0.0, 1.0);
        let mut out = vec![0.0f32; 64];
        mixer.render(&mut out);
        assert!(out[0].abs() < 0.05);
        assert!(out[62].abs() > out[0].abs());
    }

    #[test]
    fn pan_favors_the_requested_side() {
        let mut mixer = Mixer::default();
        mixer
            .insert("tick", &wav_pcm16(1, 48_000, &[16000; 16]))
            .unwrap();
        mixer.play("tick", 1.0, -1.0, 1.0);
        let mut left = vec![0.0f32; 32];
        mixer.render(&mut left);
        assert!(channel_energy(&left, 0) > 0.0);
        assert!(channel_energy(&left, 1) < 1e-8);
        mixer.play("tick", 1.0, 1.0, 1.0);
        let mut right = vec![0.0f32; 32];
        mixer.render(&mut right);
        assert!(channel_energy(&right, 1) > 0.0);
        assert!(channel_energy(&right, 0) < 1e-8);
    }

    #[test]
    fn inserts_common_source_rates() {
        let mut mixer = Mixer::default();
        mixer
            .insert("cd", &wav_pcm16(1, 44_100, &[8000; 44]))
            .unwrap();
        mixer
            .insert("wide", &wav_pcm16(2, 22_050, &[1000, -1000, 2000, -2000]))
            .unwrap();
        mixer.play("cd", 1.0, 0.0, 1.0);
        let mut out = vec![0.0f32; 16];
        mixer.render(&mut out);
        assert!(energy(&out) > 0.0);
        mixer.clear();
        mixer.play("wide", 1.0, 0.0, 1.0);
        mixer.render(&mut out);
        assert!(energy(&out) > 0.0);
    }

    #[test]
    fn resamples_lower_source_rates_to_48k() {
        let mut mixer = Mixer::default();
        mixer
            .insert("slow", &wav_pcm16(1, 24_000, &[10000; 24]))
            .unwrap();
        mixer.play("slow", 1.0, 0.0, 1.0);
        let mut out = vec![0.0f32; 96];
        mixer.render(&mut out);
        assert!(energy(&out[..80]) > 0.0);
        let mut tail = vec![0.0f32; 16];
        mixer.render(&mut tail);
        assert!(energy(&tail) < 1e-6);
    }

    #[test]
    fn playback_rate_changes_duration() {
        let mut mixer = Mixer::default();
        mixer
            .insert("blip", &wav_pcm16(1, 48_000, &[12000; 48]))
            .unwrap();
        mixer.play("blip", 1.0, 0.0, 2.0);
        let mut out = vec![0.0f32; 48];
        mixer.render(&mut out);
        assert!(energy(&out) > 0.0);
        let mut tail = vec![0.0f32; 16];
        mixer.render(&mut tail);
        assert!(energy(&tail) < 1e-6);
    }

    #[test]
    fn skips_unknown_chunks() {
        let mut mixer = Mixer::default();
        let mut wav = wav_pcm16(1, 48_000, &[0, 9000]);
        let mut extra = Vec::new();
        extra.extend_from_slice(&wav[..12]);
        extra.extend_from_slice(b"LIST");
        extra.extend_from_slice(&4u32.to_le_bytes());
        extra.extend_from_slice(b"INFO");
        extra.extend_from_slice(&wav[12..]);
        let riff_size = (extra.len() - 8) as u32;
        extra[4..8].copy_from_slice(&riff_size.to_le_bytes());
        wav = extra;
        mixer.insert("listed", &wav).unwrap();
        mixer.play("listed", 1.0, 0.0, 1.0);
        let mut out = [0.0f32; 4];
        mixer.render(&mut out);
        assert!(out[2].abs() > 0.2);
    }

    fn tone_pcm(freq: f32, frames: usize, amp: i16) -> Vec<i16> {
        (0..frames)
            .map(|i| {
                let phase = 2.0 * std::f32::consts::PI * freq * i as f32 / 48_000.0;
                (phase.sin() * f32::from(amp)) as i16
            })
            .collect()
    }

    fn rms(buf: &[f32]) -> f32 {
        if buf.is_empty() {
            return 0.0;
        }
        (energy(buf) / buf.len() as f32).sqrt()
    }

    #[test]
    fn equalize_missing_voice_is_a_no_op() {
        let mut mixer = Mixer::default();
        mixer
            .insert("hum", &wav_pcm16(1, 48_000, &[8000; 32]))
            .unwrap();
        mixer.equalize(9, 800.0, &[(1000.0, 1.0, 6.0)]);
        mixer.voice(1, "hum", 1.0, 0.0, 1.0);
        let mut out = vec![0.0f32; 64];
        mixer.render(&mut out);
        assert!(energy(&out) > 0.0);
        assert!(out.iter().all(|s| s.is_finite()));
    }

    #[test]
    fn equalize_lowpass_reduces_high_frequency_energy() {
        let samples = tone_pcm(12_000.0, 256, 16000);
        let mut dry = Mixer::default();
        dry.insert("tone", &wav_pcm16(1, 48_000, &samples)).unwrap();
        dry.voice(1, "tone", 1.0, 0.0, 1.0);
        let mut dry_out = vec![0.0f32; 512];
        dry.render(&mut dry_out);

        let mut wet = Mixer::default();
        wet.insert("tone", &wav_pcm16(1, 48_000, &samples)).unwrap();
        wet.voice(1, "tone", 1.0, 0.0, 1.0);
        wet.equalize(1, 1_000.0, &[]);
        let mut wet_out = vec![0.0f32; 512];
        wet.render(&mut wet_out);

        assert!(rms(&wet_out[128..]) < rms(&dry_out[128..]) * 0.5);
        assert!(wet_out.iter().all(|s| s.is_finite()));
    }

    #[test]
    fn equalize_peak_boosts_nearby_tone() {
        let samples = tone_pcm(1_000.0, 512, 8000);
        let mut dry = Mixer::default();
        dry.insert("tone", &wav_pcm16(1, 48_000, &samples)).unwrap();
        dry.voice(1, "tone", 1.0, 0.0, 1.0);
        let mut dry_out = vec![0.0f32; 1024];
        dry.render(&mut dry_out);

        let mut wet = Mixer::default();
        wet.insert("tone", &wav_pcm16(1, 48_000, &samples)).unwrap();
        wet.voice(1, "tone", 1.0, 0.0, 1.0);
        wet.equalize(1, 0.0, &[(1_000.0, 1.0, 12.0)]);
        let mut wet_out = vec![0.0f32; 1024];
        wet.render(&mut wet_out);

        assert!(rms(&wet_out[256..]) > rms(&dry_out[256..]) * 1.5);
        assert!(wet_out.iter().all(|s| s.is_finite()));
    }

    #[test]
    fn equalize_zero_lowpass_disables_filter() {
        let samples = tone_pcm(12_000.0, 128, 16000);
        let mut dry = Mixer::default();
        dry.insert("tone", &wav_pcm16(1, 48_000, &samples)).unwrap();
        dry.voice(1, "tone", 1.0, 0.0, 1.0);
        let mut dry_out = vec![0.0f32; 256];
        dry.render(&mut dry_out);

        let mut wet = Mixer::default();
        wet.insert("tone", &wav_pcm16(1, 48_000, &samples)).unwrap();
        wet.voice(1, "tone", 1.0, 0.0, 1.0);
        wet.equalize(1, 800.0, &[]);
        wet.equalize(1, 0.0, &[]);
        let mut wet_out = vec![0.0f32; 256];
        wet.render(&mut wet_out);

        let mut delta = 0.0;
        for (a, b) in dry_out.iter().zip(wet_out.iter()) {
            delta += (a - b).abs();
        }
        assert!(delta < 1e-4);
    }

    #[test]
    fn equalize_retains_biquad_state_across_voice_updates() {
        let samples = tone_pcm(2_000.0, 64, 16000);
        let mut mixer = Mixer::default();
        mixer.insert("a", &wav_pcm16(1, 48_000, &samples)).unwrap();
        mixer.insert("b", &wav_pcm16(1, 48_000, &samples)).unwrap();
        mixer.voice(4, "a", 1.0, 0.0, 1.0);
        mixer.equalize(4, 900.0, &[(2_000.0, 1.2, 6.0)]);
        let mut warmup = vec![0.0f32; 128];
        mixer.render(&mut warmup);
        let state_before = mixer.loops.get(&4).unwrap().eq.left[0];
        assert!(state_before.z1.abs() > 0.0 || state_before.z2.abs() > 0.0);

        mixer.voice(4, "a", 0.5, 0.0, 1.0);
        let state_same = mixer.loops.get(&4).unwrap().eq.left[0];
        assert_eq!(state_same.z1, state_before.z1);
        assert_eq!(state_same.z2, state_before.z2);

        mixer.voice(4, "b", 0.5, 0.0, 1.0);
        let state_switched = mixer.loops.get(&4).unwrap().eq.left[0];
        assert_eq!(state_switched.z1, state_before.z1);
        assert_eq!(state_switched.z2, state_before.z2);

        mixer.equalize(4, 700.0, &[(2_000.0, 1.2, 3.0)]);
        let state_retuned = mixer.loops.get(&4).unwrap().eq.left[0];
        assert_eq!(state_retuned.z1, state_before.z1);
        assert_eq!(state_retuned.z2, state_before.z2);
    }

    #[test]
    fn equalize_uses_at_most_four_peaks_and_stays_finite() {
        let samples = tone_pcm(800.0, 64, 12000);
        let mut mixer = Mixer::default();
        mixer
            .insert("tone", &wav_pcm16(1, 48_000, &samples))
            .unwrap();
        mixer.voice(2, "tone", 1.0, 0.0, 1.0);
        mixer.equalize(
            2,
            f32::NAN,
            &[
                (200.0, 1.0, 3.0),
                (400.0, 1.0, 3.0),
                (800.0, 1.0, 6.0),
                (1600.0, 1.0, 3.0),
                (3200.0, 1.0, 12.0),
                (f32::INFINITY, f32::NAN, f32::NEG_INFINITY),
            ],
        );
        let voice = mixer.loops.get(&2).unwrap();
        assert!(!voice.eq.lowpass_on);
        assert_eq!(voice.eq.peak_on.iter().filter(|on| **on).count(), 4);
        let mut out = vec![0.0f32; 128];
        mixer.render(&mut out);
        assert!(out.iter().all(|s| s.is_finite()));
        mixer.equalize(2, f32::INFINITY, &[(f32::NAN, 0.0, 99.0)]);
        mixer.render(&mut out);
        assert!(out.iter().all(|s| s.is_finite()));
    }
}
#[cfg(test)]
mod cpu {
    use super::*;
    use std::{hint::black_box, time::Instant};

    #[test]
    #[ignore = "release timing probe for 800-frame layered audio buffers"]
    fn layered_mixer_cpu() {
        let mut mixer = Mixer::default();
        let frames = 4093;
        let clip = Clip {
            samples: (0..frames * 2)
                .map(|i| ((i * 1543 % 997) as f32 - 500.) / 1024.)
                .collect(),
            frames,
            sample_rate: 44100,
        };
        mixer.clips.insert("bank".into(), Arc::new(clip));
        let mut pcm = [0.; 1600];
        for active in [4, 22] {
            mixer.clear();
            for i in 0..22 {
                mixer.voice(
                    i,
                    "bank",
                    if i < active { 0.08 } else { 0. },
                    0.,
                    0.8 + i as f32 * 0.01,
                );
                if i < 12 {
                    mixer.equalize(
                        i,
                        4500.,
                        &[(300., 0.7, 3.), (1100., 1., -4.), (3400., 2., 6.)],
                    );
                }
            }
            mixer.equalize(12, 10000., &[]);
            mixer.render(&mut pcm);
            let start = Instant::now();
            for i in 0..300 {
                mixer.voice(0, "bank", 0.05 + (i % 10) as f32 * 0.003, 0.1, 0.97);
                mixer.render(black_box(&mut pcm));
                black_box(&pcm);
            }
            eprintln!(
                "active={active} us={:.2}",
                start.elapsed().as_secs_f64() * 1e6 / 300.
            );
        }
    }
}
