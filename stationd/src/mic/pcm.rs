//! LOOPBACK-A read straight from the kernel: the speaker's libasound is
//! 32-bit, stationd is static aarch64-musl. The layouts are those of
//! `<sound/asound.h>` on a 64-bit kernel.

use std::fs::File;
use std::io;

use super::{CHANNELS, IN_RATE};

pub const PATH: &str = "/dev/snd/pcmC0D2c";
/// maind's period and buffer.
const PERIOD: u32 = 4096;
const BUFFER: u32 = 16384;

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
    pub fn new() -> Self {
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
            (PARAM_FRAME_BITS, 16 * CHANNELS as u32),
            (PARAM_CHANNELS, CHANNELS as u32),
            (PARAM_RATE, IN_RATE),
            (PARAM_PERIOD_SIZE, PERIOD),
            (PARAM_BUFFER_SIZE, BUFFER),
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

/// The capture device, open and running.
pub struct Pcm {
    file: File,
}

impl Pcm {
    /// `chunk` is the frames of a read.
    pub fn open(chunk: usize) -> io::Result<Self> {
        let file = File::options().read(true).write(true).open(PATH)?;
        let pcm = Self { file };
        let mut hw = HwParams::new();
        pcm.ioctl(HW_PARAMS, (&raw mut hw).cast())?;
        let buffer = hw.frames(PARAM_BUFFER_SIZE);
        let mut sw = SwParams::new(chunk, buffer);
        pcm.ioctl(SW_PARAMS, (&raw mut sw).cast())?;
        pcm.restart()?;
        crate::journal::log(format_args!(
            "capture: {PATH}: period {}, buffer {buffer} frames",
            hw.frames(PARAM_PERIOD_SIZE)
        ));
        Ok(pcm)
    }

    /// Fills `buf` with whole frames. An overrun or a suspend loses what
    /// the buffer held: the device is started again and reading goes on.
    pub fn read(&mut self, buf: &mut [u8]) -> io::Result<()> {
        let frame = 2 * CHANNELS;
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
                Err(e) if recoverable(&e) => {
                    crate::journal::log(format_args!("capture: {PATH}: {e}, restarting"));
                    self.restart()?;
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn restart(&self) -> io::Result<()> {
        self.ioctl(PREPARE, std::ptr::null_mut())?;
        self.ioctl(START, std::ptr::null_mut())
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
    fn starts_within_a_chunk() {
        let sw = SwParams::new(1536, 16384);
        assert!(sw.start_threshold <= 1536);
        assert_eq!(sw.stop_threshold, 16384);
        assert!(sw.avail_min > 0);
    }
}
