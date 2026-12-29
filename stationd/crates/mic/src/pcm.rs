//! Raw ALSA capture read straight from the kernel: the speaker's libasound is
//! 32-bit, stationd is static musl. The layouts are those of
//! `<sound/asound.h>`.

use std::fs::File;
use std::io;
use std::path::Path;

use stationd_core::profile::{MicHw, MicStream};
use stationd_helpers::journal::log;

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
const HW_PARAMS: u32 = ioc(READ | WRITE, 0x11, size_of::<HwParams>());
const SW_PARAMS: u32 = ioc(READ | WRITE, 0x13, size_of::<SwParams>());
const PREPARE: u32 = ioc(0, 0x40, 0);
const START: u32 = ioc(0, 0x42, 0);
const READI_FRAMES: u32 = ioc(READ, 0x51, size_of::<XferI>());
#[cfg(target_os = "linux")]
const LINK: u32 = ioc(WRITE, 0x60, size_of::<i32>());

#[repr(C)]
#[derive(Clone, Copy)]
struct Interval {
    min: u32,
    max: u32,
    /// openmin, openmax, integer, empty.
    flags: u32,
}

#[repr(C)]
struct HwParams {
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
struct SwParams {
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
    buf: *mut i16,
    frames: usize,
}

impl HwParams {
    /// What is not given is left to the driver.
    fn new(channels: u32, rate: u32, period: u32, buffer: u32) -> Self {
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
            p.masks[param][0] = 1 << bit;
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
}

impl SwParams {
    /// Starts on the first frame, not on a full buffer: with the threshold
    /// at the buffer, as `snd_pcm_set_params` leaves it, the capture never
    /// started. Stops on an overrun, which `Pcm::read` recovers from.
    fn new(chunk: usize, buffer: usize) -> Self {
        Self {
            period_step: 1,
            avail_min: chunk.min(buffer),
            start_threshold: 1,
            stop_threshold: buffer,
            ..Default::default()
        }
    }
}

/// One open device.
struct Raw {
    file: File,
    channels: usize,
    take: Vec<usize>,
    /// The last chunk of it.
    chunk: Vec<i16>,
}

impl Raw {
    fn open(hw: &MicHw, stream: &MicStream, rate: u32, frames: usize) -> io::Result<Self> {
        let path = Path::new("/dev/snd").join(&stream.node);
        let raw = Self {
            file: File::options().read(true).write(true).open(path)?,
            channels: stream.channels,
            take: stream.take.clone(),
            chunk: vec![0; frames * stream.channels],
        };
        let mut params = HwParams::new(stream.channels as u32, rate, hw.period, hw.buffer);
        raw.ioctl(HW_PARAMS, (&raw mut params).cast())?;
        let mut params = SwParams::new(frames, hw.buffer as usize);
        raw.ioctl(SW_PARAMS, (&raw mut params).cast())?;
        log(format_args!(
            "capture: {}: {} channels at {rate} Hz, period {}, buffer {}",
            stream.node, stream.channels, hw.period, hw.buffer
        ));
        Ok(raw)
    }

    fn read(&mut self) -> io::Result<()> {
        let mut done = 0;
        while done < self.chunk.len() {
            let rest = &mut self.chunk[done..];
            let mut x = XferI {
                result: 0,
                buf: rest.as_mut_ptr(),
                frames: rest.len() / self.channels,
            };
            match self.ioctl(READI_FRAMES, (&raw mut x).cast()) {
                Ok(()) => done += x.result as usize * self.channels,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// Makes `other` start, stop and prepare with this one.
    #[cfg(target_os = "linux")]
    fn link(&self, other: &Self) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        let fd = other.file.as_raw_fd() as usize;
        self.ioctl(LINK, std::ptr::without_provenance_mut(fd))
    }

    #[cfg(target_os = "linux")]
    fn ioctl(&self, request: u32, arg: *mut u8) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        // SAFETY: the fd is open, and `arg` is what `request` takes: nothing,
        // a descriptor, or the structure it names, alive for the call.
        let r = unsafe { libc::ioctl(self.file.as_raw_fd(), request as _, arg) };
        if r < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    #[cfg(not(target_os = "linux"))]
    fn link(&self, _: &Self) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    #[cfg(not(target_os = "linux"))]
    fn ioctl(&self, _: u32, _: *mut u8) -> io::Result<()> {
        let _ = &self.file;
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// The capture devices of the speaker, open and running together.
pub struct Pcm(Vec<Raw>);

impl Pcm {
    /// Reading `frames` at a time.
    pub fn open(hw: &MicHw, rate: u32, frames: usize) -> io::Result<Self> {
        let raws = hw
            .streams
            .iter()
            .map(|s| Raw::open(hw, s, rate, frames))
            .collect::<io::Result<Vec<_>>>()?;
        for other in &raws[1..] {
            raws[0].link(other)?;
        }
        let pcm = Self(raws);
        pcm.start()?;
        Ok(pcm)
    }

    /// Starts the devices linked to the first one too.
    fn start(&self) -> io::Result<()> {
        self.0[0].ioctl(PREPARE, std::ptr::null_mut())?;
        self.0[0].ioctl(START, std::ptr::null_mut())
    }

    /// Fills `out` with whole frames of the taken channels. An overrun or a
    /// suspend loses what the buffer held.
    pub fn read(&mut self, out: &mut [i16]) -> io::Result<()> {
        let fill = |pcm: &mut Self| pcm.0.iter_mut().try_for_each(Raw::read);
        read_or_restart(self, fill, Self::start)?;
        let width = self.0.iter().map(|r| r.take.len()).sum();
        let mut at = 0;
        for raw in &self.0 {
            pick(&raw.chunk, raw.channels, &raw.take, &mut out[at..], width);
            at += raw.take.len();
        }
        Ok(())
    }
}

/// Restarts a stopped device once: one that stops again at once is broken, and
/// a real-time thread that keeps trying would hold the processor.
fn read_or_restart<T>(
    device: &mut T,
    read: impl Fn(&mut T) -> io::Result<()>,
    restart: impl Fn(&T) -> io::Result<()>,
) -> io::Result<()> {
    match read(device) {
        Err(e) if stopped(&e) => {
            log(format_args!("capture: {e}, restarting"));
            restart(device)?;
            read(device)
        }
        result => result,
    }
}

/// EPIPE is an overrun, ESTRPIPE a suspend, EBADFD a device not running.
fn stopped(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(32 | 86 | 77))
}

/// Copies the channels `take` of every frame to the start of a frame of `to`,
/// `width` samples each.
fn pick(from: &[i16], channels: usize, take: &[usize], to: &mut [i16], width: usize) {
    for (from, to) in from.chunks_exact(channels).zip(to.chunks_mut(width)) {
        for (to, c) in to.iter_mut().zip(take) {
            *to = from[*c];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The values of the 64-bit `<sound/asound.h>`.
    #[cfg(target_pointer_width = "64")]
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
    fn asks_for_the_given_format_only() {
        let p = HwParams::new(8, 96_000, 4096, 16_384);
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
    fn frames_are_put_together_from_the_taken_channels() {
        let mics: Vec<i16> = (100..116).collect();
        let mut out = [0; 12];
        pick(&mics, 8, &[0, 2, 4, 6], &mut out, 6);
        pick(&[-1, -2, -3, -4], 2, &[0, 1], &mut out[4..], 6);
        assert_eq!(
            out,
            [100, 102, 104, 106, -1, -2, 108, 110, 112, 114, -3, -4]
        );
    }

    #[test]
    fn starts_within_a_chunk() {
        let sw = SwParams::new(1536, 16384);
        assert!(sw.start_threshold <= 1536);
        assert_eq!(sw.stop_threshold, 16384);
        assert_eq!(sw.avail_min, 1536);
        assert_eq!(SwParams::new(1536, 1024).avail_min, 1024);
    }

    #[test]
    fn a_device_that_stops_at_once_again_is_given_up() {
        let read = |fails: &mut i32| {
            *fails -= 1;
            if *fails < 0 {
                return Ok(());
            }
            Err(io::Error::from_raw_os_error(32))
        };
        let mut fails = 1;
        assert!(read_or_restart(&mut fails, read, |_| Ok(())).is_ok());
        let mut fails = i32::MAX;
        assert!(read_or_restart(&mut fails, read, |_| Ok(())).is_err());
        assert_eq!(fails, i32::MAX - 2);
    }
}
