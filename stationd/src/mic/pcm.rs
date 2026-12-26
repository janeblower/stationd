//! Raw ALSA capture read straight from the kernel: the speaker's libasound is
//! 32-bit, stationd can be static musl or armhf. The layouts are those of
//! `<sound/asound.h>`.

use std::fs::File;
use std::io;

use super::Preset;
#[cfg(test)]
use super::{CHANNELS, IN_RATE};

pub const PATH: &str = "/dev/snd/pcmC0D2c";
pub const MICRO_MICS_PATH: &str = "/dev/snd/pcmC0D1c";
pub const MICRO_LOOPBACK_PATH: &str = "/dev/snd/pcmC0D0c";
/// maind's period and buffer on Station Midi (`cucumber`).
const PERIOD: u32 = 4096;
const BUFFER: u32 = 16384;
/// maind's period and buffer on Station Lite (`yandexmicro`, 48 kHz).
const MICRO_PERIOD: u32 = 512;
const MICRO_BUFFER: u32 = 2048;

const ACCESS_RW_INTERLEAVED: u32 = 3;
const FORMAT_S16_LE: u32 = 2;
const SUBFORMAT_STD: u32 = 0;

const PARAM_ACCESS: usize = 0;
const PARAM_FORMAT: usize = 1;
const PARAM_SUBFORMAT: usize = 2;
const PARAM_SAMPLE_BITS: usize = 8;
const PARAM_FRAME_BITS: usize = 9;
const PARAM_CHANNELS: usize = 10;
const PARAM_RATE: usize = 11;
const PARAM_PERIOD_SIZE: usize = 13;
const PARAM_BUFFER_SIZE: usize = 17;
const FIRST_INTERVAL: usize = PARAM_SAMPLE_BITS;
const INTERVAL_INTEGER: u32 = 1 << 2;

const fn ioc(dir: u32, nr: u32, size: usize) -> u32 {
    (dir << 30) | ((size as u32) << 16) | ((b'A' as u32) << 8) | nr
}
const READ: u32 = 2;
const WRITE: u32 = 1;
pub const HW_PARAMS: u32 = ioc(READ | WRITE, 0x11, size_of::<HwParams>());
pub const SW_PARAMS: u32 = ioc(READ | WRITE, 0x13, size_of::<SwParams>());
pub const PREPARE: u32 = ioc(0, 0x40, 0);
pub const START: u32 = ioc(0, 0x42, 0);
pub const READI_FRAMES: u32 = ioc(READ, 0x51, size_of::<XferI>());
#[cfg(target_os = "linux")]
pub const LINK: u32 = ioc(WRITE, 0x60, size_of::<i32>());

#[repr(C)]
#[derive(Clone, Copy)]
struct Interval {
    min: u32,
    max: u32,
    /// openmin, openmax, integer, empty.
    flags: u32,
}

#[repr(C)]
pub struct HwParams {
    flags: u32,
    masks: [[u32; 8]; 3],
    mres: [[u32; 8]; 5],
    intervals: [Interval; 12],
    ires: [Interval; 9],
    rmask: u32,
    cmask: u32,
    info: u32,
    msbits: u32,
    rate_num: u32,
    rate_den: u32,
    fifo_size: usize,
    reserved: [u8; 64],
}

#[repr(C)]
#[derive(Default)]
pub struct SwParams {
    tstamp_mode: i32,
    period_step: u32,
    sleep_min: u32,
    avail_min: usize,
    xfer_align: usize,
    start_threshold: usize,
    stop_threshold: usize,
    silence_threshold: usize,
    silence_size: usize,
    boundary: usize,
    proto: u32,
    tstamp_type: u32,
    reserved: [u64; 7],
}

#[repr(C)]
struct XferI {
    result: isize,
    buf: *mut u8,
    frames: usize,
}

impl HwParams {
    /// LOOPBACK-A's format with maind's period and buffer, everything else
    /// left to the driver.
    #[cfg(test)]
    pub fn new() -> Self {
        Self::for_stream(CHANNELS as u32, IN_RATE, PERIOD, BUFFER)
    }

    pub fn for_stream(channels: u32, rate: u32, period: u32, buffer: u32) -> Self {
        let any = Interval {
            min: 0,
            max: u32::MAX,
            flags: 0,
        };
        let mut p = Self {
            flags: 0,
            masks: [[u32::MAX; 8]; 3],
            mres: [[0; 8]; 5],
            intervals: [any; 12],
            ires: [any; 9],
            rmask: u32::MAX,
            cmask: 0,
            info: u32::MAX,
            msbits: 0,
            rate_num: 0,
            rate_den: 0,
            fifo_size: 0,
            reserved: [0; 64],
        };
        for (param, bit) in [
            (PARAM_ACCESS, ACCESS_RW_INTERLEAVED),
            (PARAM_FORMAT, FORMAT_S16_LE),
            (PARAM_SUBFORMAT, SUBFORMAT_STD),
        ] {
            p.masks[param] = [0; 8];
            p.masks[param][bit as usize / 32] = 1 << (bit % 32);
        }
        for (param, value) in [
            (PARAM_SAMPLE_BITS, 16),
            (PARAM_FRAME_BITS, 16 * channels),
            (PARAM_CHANNELS, channels),
            (PARAM_RATE, rate),
            (PARAM_PERIOD_SIZE, period),
            (PARAM_BUFFER_SIZE, buffer),
        ] {
            p.intervals[param - FIRST_INTERVAL] = Interval {
                min: value,
                max: value,
                flags: INTERVAL_INTEGER,
            };
        }
        p
    }

    fn frames(&self, param: usize) -> usize {
        self.intervals[param - FIRST_INTERVAL].min as usize
    }
}

impl SwParams {
    /// Starts on the first frame, not on a full buffer: with the threshold
    /// at the buffer, as `snd_pcm_set_params` leaves it, vqe-capture never
    /// started. Stops on an overrun, which `Pcm::read` recovers from.
    fn new(chunk: usize, buffer: usize) -> Self {
        Self {
            period_step: 1,
            avail_min: chunk,
            start_threshold: 1,
            stop_threshold: buffer,
            ..Default::default()
        }
    }
}

/// One open raw ALSA capture stream.
struct RawPcm {
    path: String,
    file: File,
    channels: usize,
}

impl RawPcm {
    fn open(
        path: &str,
        channels: usize,
        rate: u32,
        period: u32,
        buffer: u32,
        chunk: usize,
    ) -> io::Result<Self> {
        let file = File::options().read(true).write(true).open(path)?;
        let pcm = Self {
            path: path.to_owned(),
            file,
            channels,
        };
        let mut hw = HwParams::for_stream(channels as u32, rate, period, buffer);
        pcm.ioctl(HW_PARAMS, (&raw mut hw).cast())?;
        let actual_buf = hw.frames(PARAM_BUFFER_SIZE);
        let mut sw = SwParams::new(chunk.min(actual_buf), actual_buf);
        pcm.ioctl(SW_PARAMS, (&raw mut sw).cast())?;
        crate::journal::log(format_args!(
            "capture: {path}: {channels}ch @ {rate} Hz, period {}, buffer {actual_buf} frames",
            hw.frames(PARAM_PERIOD_SIZE)
        ));
        Ok(pcm)
    }

    fn read_exact(&self, buf: &mut [u8]) -> io::Result<()> {
        let frame = 2 * self.channels;
        let mut done = 0;
        while done < buf.len() {
            let rest = &mut buf[done..];
            let mut x = XferI {
                result: 0,
                buf: rest.as_mut_ptr(),
                frames: rest.len() / frame,
            };
            match self.ioctl(READI_FRAMES, (&raw mut x).cast()) {
                Ok(()) => done += x.result as usize * frame,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn prepare(&self) -> io::Result<()> {
        self.ioctl(PREPARE, std::ptr::null_mut())
    }

    fn start(&self) -> io::Result<()> {
        self.ioctl(START, std::ptr::null_mut())
    }

    #[cfg(target_os = "linux")]
    fn link_to(&self, other: &Self) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        // Linux ALSA `SNDRV_PCM_IOCTL_LINK` takes the target fd directly as the ioctl arg.
        let r = unsafe { libc::ioctl(self.file.as_raw_fd(), LINK as _, other.file.as_raw_fd()) };
        if r < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    #[cfg(not(target_os = "linux"))]
    fn link_to(&self, _other: &Self) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    #[cfg(target_os = "linux")]
    fn ioctl(&self, request: u32, arg: *mut u8) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        // SAFETY: the fd is open, and `arg` is null or points to the
        // structure `request` names, alive for the call.
        let r = unsafe { libc::ioctl(self.file.as_raw_fd(), request as _, arg) };
        if r < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    #[cfg(not(target_os = "linux"))]
    fn ioctl(&self, _: u32, _: *mut u8) -> io::Result<()> {
        let _ = &self.file;
        Err(io::ErrorKind::Unsupported.into())
    }
}

enum PcmInner {
    /// Single interleaved capture stream (e.g. Station Midi LOOPBACK-A `hw:0,2`).
    Single(RawPcm),
    /// Station Lite (`yandexmicro` / `yandexmini_2` / `blackthorn`): linked
    /// 8-ch PDM mics (`hw:0,1`, even slots `0,2,4,6`) + 2-ch hardware loopback
    /// (`hw:0,0`) at 48 kHz -> 6-ch interleaved.
    LinkedMicro {
        mics: RawPcm,
        loopback: RawPcm,
        mic_buf: Vec<u8>,
        spk_buf: Vec<u8>,
    },
}

/// The capture device, open and running.
pub struct Pcm(PcmInner);

fn is_linked_micro_preset(preset: &Preset) -> bool {
    matches!(preset.name, "yandexmicro" | "yandexmini_2" | "blackthorn")
}

impl Pcm {
    pub fn display_path(preset: &Preset, device_override: Option<&str>) -> String {
        if let Some(dev) = device_override {
            return dev.to_owned();
        }
        if is_linked_micro_preset(preset) {
            "pcmC0D1c+pcmC0D0c".to_owned()
        } else {
            PATH.to_owned()
        }
    }

    /// Opens the capture device for `preset`, reading `chunk` frames per call.
    pub fn open_preset(
        preset: &Preset,
        device_override: Option<&str>,
        chunk: usize,
    ) -> io::Result<Self> {
        if device_override.is_none() && is_linked_micro_preset(preset) {
            let mics = RawPcm::open(
                MICRO_MICS_PATH,
                8,
                preset.in_rate,
                MICRO_PERIOD,
                MICRO_BUFFER,
                chunk,
            )?;
            let loopback = RawPcm::open(
                MICRO_LOOPBACK_PATH,
                2,
                preset.in_rate,
                MICRO_PERIOD,
                MICRO_BUFFER,
                chunk,
            )?;
            mics.link_to(&loopback)?;
            mics.prepare()?;
            mics.start()?;
            return Ok(Self(PcmInner::LinkedMicro {
                mics,
                loopback,
                mic_buf: vec![0u8; chunk * 8 * 2],
                spk_buf: vec![0u8; chunk * 2 * 2],
            }));
        }
        let path = device_override.unwrap_or(PATH);
        let (period, buffer) = if preset.in_rate == 96_000 {
            (PERIOD, BUFFER)
        } else {
            (MICRO_PERIOD, MICRO_BUFFER)
        };
        let raw = RawPcm::open(
            path,
            preset.channels(),
            preset.in_rate,
            period,
            buffer,
            chunk,
        )?;
        raw.prepare()?;
        raw.start()?;
        Ok(Self(PcmInner::Single(raw)))
    }

    /// Fills `buf` with whole interleaved frames. An overrun or suspend loses
    /// what the buffer held: the device is started again and reading goes on.
    pub fn read(&mut self, buf: &mut [u8]) -> io::Result<()> {
        match &mut self.0 {
            PcmInner::Single(raw) => loop {
                match raw.read_exact(buf) {
                    Ok(()) => return Ok(()),
                    Err(e) if recoverable(&e) => {
                        crate::journal::log(format_args!("capture: {}: {e}, restarting", raw.path));
                        raw.prepare()?;
                        raw.start()?;
                    }
                    Err(e) => return Err(e),
                }
            },
            PcmInner::LinkedMicro {
                mics,
                loopback,
                mic_buf,
                spk_buf,
            } => {
                let frames = buf.len() / (6 * 2);
                mic_buf.resize(frames * 8 * 2, 0);
                spk_buf.resize(frames * 2 * 2, 0);
                loop {
                    let r1 = mics.read_exact(mic_buf);
                    let r2 = match r1 {
                        Ok(()) => loopback.read_exact(spk_buf),
                        Err(e) => Err(e),
                    };
                    match r2 {
                        Ok(()) => {
                            pack_micro_frames(mic_buf, spk_buf, buf);
                            return Ok(());
                        }
                        Err(e) if recoverable(&e) => {
                            crate::journal::log(format_args!(
                                "capture: micro linked: {e}, restarting"
                            ));
                            mics.prepare()?;
                            mics.start()?;
                        }
                        Err(e) => return Err(e),
                    }
                }
            }
        }
    }
}

/// Packs Station Lite `hw:0,1` (8ch, even slots `0,2,4,6`) + `hw:0,0` (2ch)
/// into 6-channel interleaved S16_LE frames matching `asound.conf` `multi_capture`.
fn pack_micro_frames(mic_8ch: &[u8], spk_2ch: &[u8], out_6ch: &mut [u8]) {
    for ((m, s), dst) in mic_8ch
        .as_chunks::<16>()
        .0
        .iter()
        .zip(spk_2ch.as_chunks::<4>().0.iter())
        .zip(out_6ch.as_chunks_mut::<12>().0.iter_mut())
    {
        // Even PDM slots 0, 2, 4, 6 -> output channels 0, 1, 2, 3
        dst[0..2].copy_from_slice(&m[0..2]);
        dst[2..4].copy_from_slice(&m[4..6]);
        dst[4..6].copy_from_slice(&m[8..10]);
        dst[6..8].copy_from_slice(&m[12..14]);
        // Hardware loopback channels 0, 1 -> output channels 4, 5
        dst[8..12].copy_from_slice(s);
    }
}

/// EPIPE is an overrun, ESTRPIPE a suspend, EBADFD a device not running.
fn recoverable(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(32 | 86 | 77))
}

#[cfg(all(test, target_pointer_width = "64"))]
mod tests {
    use super::*;

    /// The values of the 64-bit `<sound/asound.h>`.
    #[test]
    fn requests_are_the_kernels() {
        assert_eq!(size_of::<HwParams>(), 608);
        assert_eq!(size_of::<SwParams>(), 136);
        assert_eq!(size_of::<XferI>(), 24);
        assert_eq!(std::mem::offset_of!(HwParams, intervals), 260);
        assert_eq!(std::mem::offset_of!(HwParams, rmask), 512);
        assert_eq!(std::mem::offset_of!(HwParams, fifo_size), 536);
        assert_eq!(std::mem::offset_of!(SwParams, start_threshold), 32);
        assert_eq!(std::mem::offset_of!(SwParams, proto), 72);
        assert_eq!(HW_PARAMS, 0xc260_4111);
        assert_eq!(SW_PARAMS, 0xc088_4113);
        assert_eq!(PREPARE, 0x4140);
        assert_eq!(START, 0x4142);
        assert_eq!(READI_FRAMES, 0x8018_4151);
    }

    #[test]
    fn asks_for_loopback_a_with_mainds_buffer() {
        let p = HwParams::new();
        assert_eq!(p.masks[PARAM_ACCESS][0], 1 << 3);
        assert_eq!(p.masks[PARAM_FORMAT][0], 1 << 2);
        assert_eq!(p.masks[PARAM_SUBFORMAT][0], 1);
        assert_eq!(p.masks[PARAM_FORMAT][1], 0);
        for (param, value) in [
            (PARAM_CHANNELS, 8),
            (PARAM_RATE, 96_000),
            (PARAM_FRAME_BITS, 128),
            (PARAM_PERIOD_SIZE, 4096),
            (PARAM_BUFFER_SIZE, 16384),
        ] {
            let i = p.intervals[param - FIRST_INTERVAL];
            assert_eq!((i.min, i.max, i.flags), (value, value, INTERVAL_INTEGER));
        }
        // Period time, untouched.
        assert_eq!(p.intervals[12 - FIRST_INTERVAL].max, u32::MAX);
    }

    #[test]
    fn packs_the_even_slots_and_the_loopback() {
        let bytes = |s: &[i16]| -> Vec<u8> { s.iter().flat_map(|v| v.to_le_bytes()).collect() };
        let mics: Vec<i16> = (100..116).collect();
        let mut out = vec![0; 2 * 12];
        pack_micro_frames(&bytes(&mics), &bytes(&[-1, -2, -3, -4]), &mut out);
        let expected = [100, 102, 104, 106, -1, -2, 108, 110, 112, 114, -3, -4];
        assert_eq!(out, bytes(&expected));
    }

    #[test]
    fn starts_within_a_chunk() {
        let sw = SwParams::new(1536, 16384);
        assert!(sw.start_threshold <= 1536);
        assert_eq!(sw.stop_threshold, 16384);
        assert!(sw.avail_min > 0);
    }
}
