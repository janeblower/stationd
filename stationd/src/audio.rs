//! Speech audio conversion: PCM → Ogg/Opus, the only format aliced plays from
//! a TTS stream.

use std::ptr::NonNull;

use ogg::{PacketWriteEndInfo, PacketWriter};
use unsafe_libopus::{
    OPUS_APPLICATION_VOIP, OPUS_GET_LOOKAHEAD_REQUEST, OPUS_OK, OPUS_SET_BITRATE_REQUEST,
    OPUS_SET_SIGNAL_REQUEST, OPUS_SIGNAL_VOICE, OpusDecoder, OpusEncoder, opus_decode,
    opus_decoder_create, opus_decoder_destroy, opus_encode, opus_encoder_create, opus_encoder_ctl,
    opus_encoder_destroy,
};

/// Opus works on 48 kHz internally; Ogg granule positions are always in 48 kHz samples.
pub const OPUS_RATE: u32 = 48_000;
/// 20 ms frames.
pub const FRAME_SAMPLES: usize = 960;
const BITRATE: i32 = 32_000;
const MAX_PACKET: usize = 4_000;
const VENDOR: &[u8] = b"stationd";

#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("opus error {0}")]
    Opus(i32),
    #[error("ogg write failed: {0}")]
    Ogg(#[from] std::io::Error),
}

/// Mono Opus encoder at 48 kHz.
pub struct Encoder(NonNull<OpusEncoder>);

// SAFETY: the encoder state is plain heap memory owned exclusively by this handle;
// libopus keeps no thread-local or global references to it.
unsafe impl Send for Encoder {}

impl Encoder {
    pub fn new() -> Result<Self, AudioError> {
        let mut err = 0;
        // SAFETY: valid rate/channels/application; `err` outlives the call.
        let raw =
            unsafe { opus_encoder_create(OPUS_RATE as i32, 1, OPUS_APPLICATION_VOIP, &mut err) };
        let enc = NonNull::new(raw).ok_or(AudioError::Opus(err))?;
        let enc = Self(enc);
        enc.ctl(OPUS_SET_BITRATE_REQUEST, BITRATE)?;
        enc.ctl(OPUS_SET_SIGNAL_REQUEST, OPUS_SIGNAL_VOICE)?;
        Ok(enc)
    }

    fn ctl(&self, request: i32, value: i32) -> Result<(), AudioError> {
        // SAFETY: the pointer is a live encoder; request takes one i32 argument.
        let rc = unsafe { opus_encoder_ctl!(self.0.as_ptr(), request, value) };
        if rc == OPUS_OK {
            Ok(())
        } else {
            Err(AudioError::Opus(rc))
        }
    }

    /// Samples the decoder must drop from the start (Ogg Opus pre-skip).
    pub fn lookahead(&self) -> Result<u16, AudioError> {
        let mut value = 0i32;
        // SAFETY: live encoder; the request writes one i32 through the reference.
        let rc =
            unsafe { opus_encoder_ctl!(self.0.as_ptr(), OPUS_GET_LOOKAHEAD_REQUEST, &mut value) };
        if rc != OPUS_OK {
            return Err(AudioError::Opus(rc));
        }
        u16::try_from(value).map_err(|_| AudioError::Opus(value))
    }

    pub fn encode(&mut self, frame: &[i16; FRAME_SAMPLES]) -> Result<Vec<u8>, AudioError> {
        let mut out = vec![0u8; MAX_PACKET];
        // SAFETY: `frame` holds FRAME_SAMPLES mono samples and `out` has MAX_PACKET bytes.
        let len = unsafe {
            opus_encode(
                self.0.as_ptr(),
                frame.as_ptr(),
                FRAME_SAMPLES as i32,
                out.as_mut_ptr(),
                MAX_PACKET as i32,
            )
        };
        let len = usize::try_from(len).map_err(|_| AudioError::Opus(len))?;
        out.truncate(len);
        Ok(out)
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: created by opus_encoder_create and destroyed exactly once.
        unsafe { opus_encoder_destroy(self.0.as_ptr()) }
    }
}

/// Mono Opus decoder at 48 kHz.
pub struct Decoder(NonNull<OpusDecoder>);

// SAFETY: same ownership argument as for `Encoder`.
unsafe impl Send for Decoder {}

impl Decoder {
    pub fn new() -> Result<Self, AudioError> {
        let mut err = 0;
        // SAFETY: valid rate/channels; `err` outlives the call.
        let raw = unsafe { opus_decoder_create(OPUS_RATE as i32, 1, &mut err) };
        NonNull::new(raw).map(Self).ok_or(AudioError::Opus(err))
    }

    /// Decodes one packet into 48 kHz mono samples.
    pub fn decode(&mut self, packet: &[u8]) -> Result<Vec<i16>, AudioError> {
        // 120 ms is the longest Opus packet.
        let max = OPUS_RATE as usize * 120 / 1000;
        let mut pcm = vec![0i16; max];
        let len = i32::try_from(packet.len()).map_err(|_| AudioError::Opus(-1))?;
        // SAFETY: `packet` has `len` bytes; `pcm` has room for `max` samples.
        let n = unsafe {
            opus_decode(
                self.0.as_ptr(),
                packet.as_ptr(),
                len,
                pcm.as_mut_ptr(),
                max as i32,
                0,
            )
        };
        let n = usize::try_from(n).map_err(|_| AudioError::Opus(n))?;
        pcm.truncate(n);
        Ok(pcm)
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: created by opus_decoder_create and destroyed exactly once.
        unsafe { opus_decoder_destroy(self.0.as_ptr()) }
    }
}

/// Input samples on each side of the interpolated point.
const SINC_HALF_TAPS: usize = 32;
/// Rate pairs needing more sub-sample phases than this compute taps per sample instead.
const MAX_SINC_PHASES: u64 = 1024;
const KAISER_BETA: f64 = 8.0;
/// Fraction of the lower Nyquist rate kept; the rest is the filter's transition band.
const SINC_CUTOFF: f64 = 0.9;

/// Band-limited polyphase resampler: Kaiser-windowed sinc, zero-phase, zero-padded edges.
pub fn resample(input: &[i16], from: u32, to: u32) -> Vec<i16> {
    if input.is_empty() {
        return Vec::new();
    }
    let mut resampler = Resampler::new(from, to);
    let mut out = resampler.push(input);
    out.extend(resampler.finish());
    out
}

/// [`resample`] for input that arrives in pieces: the concatenated output
/// equals one call on the concatenated input.
pub struct Resampler {
    up: u64,
    down: u64,
    cutoff: f64,
    table: Vec<Vec<f32>>,
    /// Input preceded by `SINC_HALF_TAPS` zeros; `window[0]` sits at that
    /// padded position `consumed`.
    window: Vec<f32>,
    consumed: usize,
    received: u64,
    produced: u64,
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Self {
        let (from, to) = if from == 0 || to == 0 {
            (1, 1)
        } else {
            (from, to)
        };
        let g = gcd(u64::from(from), u64::from(to));
        let (up, down) = (u64::from(to) / g, u64::from(from) / g);
        let cutoff = SINC_CUTOFF * (f64::from(to) / f64::from(from)).min(1.0);
        let table = if up <= MAX_SINC_PHASES && up != down {
            (0..up)
                .map(|p| sinc_taps(p as f64 / up as f64, cutoff))
                .collect()
        } else {
            Vec::new()
        };
        Self {
            up,
            down,
            cutoff,
            table,
            window: vec![0.0; SINC_HALF_TAPS],
            consumed: 0,
            received: 0,
            produced: 0,
        }
    }

    /// Adds input and returns the output samples it completed.
    pub fn push(&mut self, input: &[i16]) -> Vec<i16> {
        if self.up == self.down {
            return input.to_vec();
        }
        self.received += input.len() as u64;
        self.window.extend(input.iter().map(|&s| f32::from(s)));
        self.produce(u64::MAX)
    }

    /// Returns the output still held back for the filter's look-ahead.
    pub fn finish(mut self) -> Vec<i16> {
        if self.up == self.down {
            return Vec::new();
        }
        self.window.extend(std::iter::repeat_n(0.0, SINC_HALF_TAPS));
        let total = self.received * self.up / self.down;
        self.produce(total)
    }

    fn produce(&mut self, limit: u64) -> Vec<i16> {
        let mut out = Vec::new();
        while self.produced < limit {
            let i = self.produced;
            let (idx, phase) = ((i * self.down / self.up) as usize, i * self.down % self.up);
            let end = idx + 1 + 2 * SINC_HALF_TAPS;
            if end > self.consumed + self.window.len() {
                break;
            }
            let computed;
            let taps = match self.table.get(phase as usize) {
                Some(t) => t,
                None => {
                    computed = sinc_taps(phase as f64 / self.up as f64, self.cutoff);
                    &computed
                }
            };
            let window = &self.window[idx + 1 - self.consumed..end - self.consumed];
            out.push(dot(window, taps).round() as i16);
            self.produced += 1;
        }
        let next = (self.produced * self.down / self.up) as usize + 1;
        let drop = next.saturating_sub(self.consumed).min(self.window.len());
        self.window.drain(..drop);
        self.consumed += drop;
        out
    }
}

/// Taps for a point `frac` input samples past the window centre, normalised to unity DC gain.
fn sinc_taps(frac: f64, cutoff: f64) -> Vec<f32> {
    let half = SINC_HALF_TAPS as f64;
    let raw: Vec<f64> = (0..2 * SINC_HALF_TAPS)
        .map(|k| {
            let d = frac + half - 1.0 - k as f64;
            let x = std::f64::consts::PI * cutoff * d;
            let sinc = if x == 0.0 { 1.0 } else { x.sin() / x };
            let w = (1.0 - (d / half).powi(2)).max(0.0).sqrt();
            sinc * bessel_i0(KAISER_BETA * w)
        })
        .collect();
    let sum: f64 = raw.iter().sum();
    raw.iter().map(|&h| (h / sum) as f32).collect()
}

/// Independent lanes let the compiler vectorise; a single float sum must stay sequential.
fn dot(a: &[f32], b: &[f32]) -> f32 {
    let mut lanes = [0.0f32; 8];
    for (xa, xb) in a.as_chunks::<8>().0.iter().zip(b.as_chunks::<8>().0) {
        for ((l, x), h) in lanes.iter_mut().zip(xa).zip(xb) {
            *l += x * h;
        }
    }
    lanes.iter().sum()
}

fn bessel_i0(x: f64) -> f64 {
    let q = x * x / 4.0;
    let (mut term, mut sum) = (1.0, 1.0);
    for k in 1..50 {
        term *= q / f64::from(k * k);
        sum += term;
        if term < sum * 1e-12 {
            break;
        }
    }
    sum
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// Converts little-endian 16-bit PCM bytes to samples; a trailing odd byte is dropped.
pub fn pcm_from_le_bytes(bytes: &[u8]) -> Vec<i16> {
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| i16::from_le_bytes(*b))
        .collect()
}

/// Encodes mono PCM at `rate` into a complete Ogg/Opus stream.
pub fn encode_ogg_opus(pcm: &[i16], rate: u32, serial: u32) -> Result<Vec<u8>, AudioError> {
    let mut stream = OggOpusStream::new(serial)?;
    let mut ogg = stream.push(pcm, rate)?;
    ogg.extend(stream.finish()?);
    Ok(ogg)
}

/// One Ogg/Opus logical stream built from PCM that arrives in pieces; the
/// concatenated output of every call is a single valid stream.
pub struct OggOpusStream {
    encoder: Encoder,
    writer: PacketWriter<'static, Vec<u8>>,
    serial: u32,
    pre_skip: u16,
    resampler: Option<(u32, Resampler)>,
    /// 48 kHz samples not yet encoded. At least one sample stays here after a
    /// push so that `finish` always has a packet to carry the end-of-stream flag.
    pending: Vec<i16>,
    /// 48 kHz samples received so far, encoded or not.
    total: u64,
    encoded_frames: u64,
}

impl OggOpusStream {
    pub fn new(serial: u32) -> Result<Self, AudioError> {
        let encoder = Encoder::new()?;
        let pre_skip = encoder.lookahead()?;
        let mut writer = PacketWriter::new(Vec::new());
        writer.write_packet(opus_head(pre_skip), serial, PacketWriteEndInfo::EndPage, 0)?;
        writer.write_packet(opus_tags(), serial, PacketWriteEndInfo::EndPage, 0)?;
        Ok(Self {
            encoder,
            writer,
            serial,
            pre_skip,
            resampler: None,
            pending: Vec::new(),
            total: 0,
            encoded_frames: 0,
        })
    }

    /// Adds mono PCM at `rate` and returns the pages completed so far. The
    /// PCM may arrive in pieces of any size.
    pub fn push(&mut self, pcm: &[i16], rate: u32) -> Result<Vec<u8>, AudioError> {
        let samples = match &mut self.resampler {
            Some((current, resampler)) if *current == rate => resampler.push(pcm),
            _ => {
                let mut resampler = Resampler::new(rate, OPUS_RATE);
                let mut samples = self.flush_resampler();
                samples.extend(resampler.push(pcm));
                self.resampler = Some((rate, resampler));
                samples
            }
        };
        self.encode(samples)
    }

    /// How much audio the stream holds so far.
    pub fn duration(&self) -> std::time::Duration {
        std::time::Duration::from_micros(self.total * 1_000_000 / u64::from(OPUS_RATE))
    }

    /// Adds `length` of silence at the current rate, so the resampler's
    /// state carries on, and returns the pages completed so far.
    pub fn silence(&mut self, length: std::time::Duration) -> Result<Vec<u8>, AudioError> {
        let rate = self.resampler.as_ref().map_or(OPUS_RATE, |(r, _)| *r);
        let samples = u128::from(rate) * length.as_millis() / 1_000;
        self.push(&vec![0; usize::try_from(samples).unwrap_or(0)], rate)
    }

    fn flush_resampler(&mut self) -> Vec<i16> {
        self.resampler
            .take()
            .map(|(_, r)| r.finish())
            .unwrap_or_default()
    }

    fn encode(&mut self, samples: Vec<i16>) -> Result<Vec<u8>, AudioError> {
        self.total += samples.len() as u64;
        self.pending.extend_from_slice(&samples);
        let ready = (self.pending.len().saturating_sub(1)) / FRAME_SAMPLES;
        for i in 0..ready {
            let mut frame = [0i16; FRAME_SAMPLES];
            frame.copy_from_slice(&self.pending[i * FRAME_SAMPLES..(i + 1) * FRAME_SAMPLES]);
            let packet = self.encoder.encode(&frame)?;
            self.encoded_frames += 1;
            let granule = u64::from(self.pre_skip) + self.encoded_frames * FRAME_SAMPLES as u64;
            let info = if i + 1 == ready {
                PacketWriteEndInfo::EndPage
            } else {
                PacketWriteEndInfo::NormalPacket
            };
            self.writer
                .write_packet(packet, self.serial, info, granule)?;
        }
        self.pending.drain(..ready * FRAME_SAMPLES);
        Ok(std::mem::take(self.writer.inner_mut()))
    }

    /// Encodes the remaining samples and returns the final pages, the last one
    /// marked end-of-stream.
    pub fn finish(mut self) -> Result<Vec<u8>, AudioError> {
        let rest = self.flush_resampler();
        let mut ogg = self.encode(rest)?;
        let mut frame = [0i16; FRAME_SAMPLES];
        frame[..self.pending.len()].copy_from_slice(&self.pending);
        let packet = self.encoder.encode(&frame)?;
        let granule = u64::from(self.pre_skip) + self.total;
        self.writer
            .write_packet(packet, self.serial, PacketWriteEndInfo::EndStream, granule)?;
        ogg.extend(self.writer.into_inner());
        Ok(ogg)
    }
}

fn opus_head(pre_skip: u16) -> Vec<u8> {
    let mut head = b"OpusHead".to_vec();
    head.push(1);
    head.push(1);
    head.extend_from_slice(&pre_skip.to_le_bytes());
    head.extend_from_slice(&OPUS_RATE.to_le_bytes());
    head.extend_from_slice(&0i16.to_le_bytes());
    head.push(0);
    head
}

fn opus_tags() -> Vec<u8> {
    let mut tags = b"OpusTags".to_vec();
    tags.extend_from_slice(&(VENDOR.len() as u32).to_le_bytes());
    tags.extend_from_slice(VENDOR);
    tags.extend_from_slice(&0u32.to_le_bytes());
    tags
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn sine(rate: u32, freq: f64, seconds: f64) -> Vec<i16> {
        let n = (f64::from(rate) * seconds) as usize;
        (0..n)
            .map(|i| {
                let t = i as f64 / f64::from(rate);
                ((2.0 * std::f64::consts::PI * freq * t).sin() * 8000.0) as i16
            })
            .collect()
    }

    fn packets(ogg: &[u8]) -> Vec<ogg::Packet> {
        let mut reader = ogg::PacketReader::new(Cursor::new(ogg));
        std::iter::from_fn(|| reader.read_packet().unwrap()).collect()
    }

    fn rms(x: &[i16]) -> f64 {
        (x.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>() / x.len() as f64).sqrt()
    }

    #[test]
    fn resample_scales_length_and_keeps_level() {
        let input = sine(44_100, 300.0, 1.0);
        let out = resample(&input, 44_100, 48_000);
        assert_eq!(out.len(), 48_000);
        assert!((rms(&out) - rms(&input)).abs() < rms(&input) * 0.02);
        assert_eq!(resample(&input, 48_000, 48_000), input);
        assert!(resample(&[], 44_100, 48_000).is_empty());
    }

    fn tone(rate: u32, freq: f64, amp: f64, n: usize) -> Vec<f64> {
        (0..n)
            .map(|i| (2.0 * std::f64::consts::PI * freq * i as f64 / f64::from(rate)).sin() * amp)
            .collect()
    }

    fn quantize(x: &[f64]) -> Vec<i16> {
        x.iter().map(|&s| s.round() as i16).collect()
    }

    fn linear_resample(input: &[i16], from: u32, to: u32) -> Vec<i16> {
        let out_len = (input.len() as u64 * u64::from(to) / u64::from(from)) as usize;
        let step = f64::from(from) / f64::from(to);
        (0..out_len)
            .map(|i| {
                let pos = i as f64 * step;
                let idx = pos as usize;
                let frac = pos - idx as f64;
                let a = f64::from(input[idx]);
                let b = f64::from(*input.get(idx + 1).unwrap_or(&input[idx]));
                (a + (b - a) * frac).round() as i16
            })
            .collect()
    }

    fn rms_error(out: &[i16], ideal: &[f64]) -> f64 {
        let mid = 200..out.len() - 200;
        let sum: f64 = mid
            .clone()
            .map(|i| (f64::from(out[i]) - ideal[i]).powi(2))
            .sum();
        (sum / mid.len() as f64).sqrt()
    }

    #[test]
    fn resample_output_length_follows_rate_ratio() {
        assert_eq!(resample(&[0; 44_101], 44_100, 48_000).len(), 48_001);
        assert_eq!(resample(&[0; 24_000], 24_000, 48_000).len(), 48_000);
        assert_eq!(resample(&[0; 12_345], 24_000, 48_000).len(), 24_690);
    }

    #[test]
    fn resample_keeps_full_scale_sine_amplitude_and_frequency() {
        let input = quantize(&tone(44_100, 1000.0, 32_767.0, 44_100));
        let out = resample(&input, 44_100, 48_000);
        let peak = out[200..out.len() - 200]
            .iter()
            .map(|s| f64::from(s.unsigned_abs()))
            .fold(0.0, f64::max);
        let db = 20.0 * (peak / 32_767.0).log10();
        assert!(db.abs() < 1.0, "{db} dB");
        let rising = out.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count();
        assert!((999..=1001).contains(&rising), "{rising}");
    }

    #[test]
    fn resample_tracks_ideal_sine_far_better_than_linear() {
        for (from, freq) in [
            (44_100, 1000.0),
            (44_100, 10_000.0),
            (24_000, 1000.0),
            (24_000, 8_000.0),
        ] {
            let input = quantize(&tone(from, freq, 16_000.0, from as usize));
            let ideal = tone(48_000, freq, 16_000.0, 48_000);
            let sinc = rms_error(&resample(&input, from, 48_000), &ideal);
            let linear = rms_error(&linear_resample(&input, from, 48_000), &ideal);
            assert!(
                sinc * 10.0 < linear,
                "{from} {freq}: sinc {sinc} linear {linear}"
            );
            assert!(sinc < 1.0, "{from} {freq}: sinc {sinc}");
        }
    }

    #[test]
    fn resample_saturates_full_scale_square() {
        let input: Vec<i16> = (0..4_410)
            .map(|i| {
                if (i / 21) % 2 == 0 {
                    i16::MAX
                } else {
                    i16::MIN
                }
            })
            .collect();
        let out = resample(&input, 44_100, 48_000);
        for (i, &s) in out.iter().enumerate() {
            let src_idx = i * 44_100 / 48_000;
            if (5..16).contains(&(src_idx % 21)) {
                assert_eq!(s.signum(), input[src_idx].signum(), "sample {i}");
                assert!(s.unsigned_abs() > 30_000, "sample {i}: {s}");
            }
        }
    }

    #[test]
    fn pcm_bytes_are_little_endian() {
        assert_eq!(pcm_from_le_bytes(&[0x01, 0x00, 0xff, 0xff, 0x07]), [1, -1]);
    }

    #[test]
    fn ogg_stream_has_opus_headers_and_final_granule() {
        let pcm = sine(44_100, 440.0, 0.5);
        let ogg = encode_ogg_opus(&pcm, 44_100, 7).unwrap();
        let pkts = packets(&ogg);
        assert!(pkts[0].data.starts_with(b"OpusHead"));
        assert!(pkts[0].first_in_stream());
        assert!(pkts[1].data.starts_with(b"OpusTags"));
        let last = pkts.last().unwrap();
        assert!(last.last_in_stream());
        let pre_skip = u64::from(u16::from_le_bytes([pkts[0].data[10], pkts[0].data[11]]));
        assert_eq!(last.absgp_page(), pre_skip + 24_000);
        assert_eq!(pkts.len() - 2, 24_000usize.div_ceil(FRAME_SAMPLES));
    }

    #[test]
    fn encoded_audio_decodes_back_to_similar_signal() {
        let pcm = sine(48_000, 440.0, 1.0);
        let ogg = encode_ogg_opus(&pcm, 48_000, 1).unwrap();
        let mut decoder = Decoder::new().unwrap();
        let decoded: Vec<i16> = packets(&ogg)[2..]
            .iter()
            .flat_map(|p| decoder.decode(&p.data).unwrap())
            .collect();
        assert_eq!(
            decoded.len(),
            48_000usize.div_ceil(FRAME_SAMPLES) * FRAME_SAMPLES
        );
        let steady = &decoded[4_800..43_200];
        assert!(
            (rms(steady) - rms(&pcm)).abs() < rms(&pcm) * 0.25,
            "{}",
            rms(steady)
        );
    }

    fn pages(ogg: &[u8]) -> Vec<(u32, u64, bool, Vec<Vec<u8>>)> {
        let mut out: Vec<(u32, u64, bool, Vec<Vec<u8>>)> = Vec::new();
        let mut new_page = true;
        for p in packets(ogg) {
            if new_page {
                out.push((p.stream_serial(), p.absgp_page(), false, Vec::new()));
            }
            let page = out.last_mut().unwrap();
            page.2 |= p.last_in_stream();
            page.3.push(p.data.clone());
            new_page = p.last_in_page();
        }
        out
    }

    #[test]
    fn streamed_pieces_form_one_valid_stream() {
        let mut stream = OggOpusStream::new(42).unwrap();
        let mut ogg = Vec::new();
        let parts = [
            sine(24_000, 300.0, 0.73),
            sine(24_000, 500.0, 0.01),
            sine(24_000, 400.0, 1.3),
        ];
        for part in &parts {
            let chunk = stream.push(part, 24_000).unwrap();
            let whole_frame = part.len() * 2 > FRAME_SAMPLES;
            assert_eq!(
                !chunk.is_empty(),
                whole_frame,
                "pages as soon as a frame is ready"
            );
            ogg.extend(chunk);
        }
        ogg.extend(stream.finish().unwrap());

        let pages = pages(&ogg);
        assert!(pages.iter().all(|p| p.0 == 42), "single serial");
        assert!(pages[0].3[0].starts_with(b"OpusHead"));
        assert!(pages[1].3[0].starts_with(b"OpusTags"));
        let heads = pages.iter().flat_map(|p| &p.3);
        assert_eq!(heads.filter(|d| d.starts_with(b"Opus")).count(), 2);
        let audio = &pages[2..];
        assert!(audio.len() >= 3);
        assert!(
            audio.windows(2).all(|w| w[0].1 < w[1].1),
            "granules increase"
        );
        let eos: Vec<bool> = pages.iter().map(|p| p.2).collect();
        assert_eq!(eos.iter().filter(|e| **e).count(), 1);
        assert!(eos[eos.len() - 1], "EOS only on the last page");

        let pre_skip = u64::from(u16::from_le_bytes([pages[0].3[0][10], pages[0].3[0][11]]));
        let input: usize = parts.iter().map(|p| p.len() * 2).sum();
        assert_eq!(audio.last().unwrap().1, pre_skip + input as u64);
        let mut decoder = Decoder::new().unwrap();
        let decoded: usize = audio
            .iter()
            .flat_map(|p| &p.3)
            .map(|d| decoder.decode(d).unwrap().len())
            .sum();
        assert_eq!(decoded, input.div_ceil(FRAME_SAMPLES) * FRAME_SAMPLES);
    }

    #[test]
    fn resampling_in_pieces_equals_resampling_at_once() {
        let pcm = sine(44_100, 440.0, 0.3);
        let whole = resample(&pcm, 44_100, OPUS_RATE);
        for piece in [1, 7, 684, 5_000] {
            let mut r = Resampler::new(44_100, OPUS_RATE);
            let mut out: Vec<i16> = pcm.chunks(piece).flat_map(|c| r.push(c)).collect();
            out.extend(r.finish());
            assert_eq!(out, whole, "pieces of {piece}");
        }
        let mut same = Resampler::new(48_000, 48_000);
        assert_eq!(same.push(&pcm), pcm);
        assert!(same.finish().is_empty());
    }

    #[test]
    fn finish_right_after_new_is_a_valid_stream() {
        let pkts = packets(&OggOpusStream::new(5).unwrap().finish().unwrap());
        assert_eq!(pkts.len(), 3);
        assert!(pkts[2].last_in_stream());
    }

    #[test]
    fn empty_input_still_produces_a_valid_stream() {
        let pkts = packets(&encode_ogg_opus(&[], 44_100, 3).unwrap());
        assert_eq!(pkts.len(), 3);
        assert!(pkts[2].last_in_stream());
    }
}
