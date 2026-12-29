//! From the capture device to the stream, for as long as stationd runs.

use std::convert::Infallible;
use std::io;
use std::time::Duration;

use stationd_core::Mic;
use stationd_core::profile::{MicHw, MicStream};
use stationd_helpers::journal::{Edge, log};

use crate::aec::BLOCK;
use crate::chain::Chain;
use crate::pcm::Pcm;
use crate::presets::Preset;

/// The stream goes in blocks of 32 ms.
const FRAME: usize = 2 * BLOCK;
const RETRY: Duration = Duration::from_secs(1);
/// The device opens with a click at full scale on every microphone: this many
/// seconds are neither heard nor learned from.
const SKIPPED_SECONDS: usize = 2;

pub fn run(hw: &MicHw, mic: &Mic) {
    #[cfg(target_os = "linux")]
    realtime();
    let preset = Preset::named(&hw.preset).unwrap_or_else(|| {
        log(format_args!("capture: no preset {:?}", hw.preset));
        Preset::fallback()
    });
    let hw = MicHw {
        streams: streams(hw, preset),
        ..hw.clone()
    };
    // The chain outlives the device: the microphones and the references share
    // the frames, so what it learned of the echo stays true.
    let mut chain = Chain::new(preset);
    let state = Edge::new("capture");
    loop {
        let Err(err) = listen(&hw, preset, &mut chain, mic, &state);
        mic.reset();
        state.note(&Err(err.to_string()));
        std::thread::sleep(RETRY);
    }
}

fn listen(
    hw: &MicHw,
    preset: &Preset,
    chain: &mut Chain,
    mic: &Mic,
    state: &Edge,
) -> io::Result<Infallible> {
    let frames = chain.frames();
    let mut pcm = Pcm::open(hw, preset.rate, frames)?;
    let mut chunk = vec![0; frames * preset.channels()];
    for _ in 0..SKIPPED_SECONDS * preset.rate as usize / frames {
        pcm.read(&mut chunk)?;
    }
    state.note(&Ok(()));
    let mut out = Vec::with_capacity(FRAME);
    loop {
        pcm.read(&mut chunk)?;
        chain.push(&chunk, &mut out);
        if out.len() == FRAME {
            mic.push(&out);
            out.clear();
        }
    }
}

/// The streams of the profile if they give the channels the preset is for,
/// else its first device opened with exactly those.
fn streams(hw: &MicHw, preset: &Preset) -> Vec<MicStream> {
    let taken: usize = hw.streams.iter().map(|s| s.take.len()).sum();
    let exist = |s: &MicStream| s.take.iter().all(|c| *c < s.channels);
    if taken == preset.channels() && hw.streams.iter().all(exist) {
        return hw.streams.clone();
    }
    let node = hw.streams.first().map_or("pcmC0D2c", |s| s.node.as_str());
    let channels = preset.channels();
    log(format_args!(
        "capture: trying {node} with {channels} channels"
    ));
    vec![MicStream {
        node: node.into(),
        channels,
        take: (0..channels).collect(),
    }]
}

/// Lite buffers only 42 ms: under load a thread of the common class overruns.
/// By `pthread`, as `sched_setscheduler` of musl does nothing.
#[cfg(target_os = "linux")]
fn realtime() {
    const PRIORITY: i32 = 10;
    // SAFETY: all zeroes is a valid `sched_param`, and it outlives the call,
    // which changes only the calling thread.
    let err = unsafe {
        let mut param: libc::sched_param = std::mem::zeroed();
        param.sched_priority = PRIORITY;
        libc::pthread_setschedparam(libc::pthread_self(), libc::SCHED_FIFO, &raw const param)
    };
    if err != 0 {
        let err = io::Error::from_raw_os_error(err);
        log(format_args!("capture: no real-time priority: {err}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(node: &str, channels: usize, take: &[usize]) -> MicStream {
        MicStream {
            node: node.into(),
            channels,
            take: take.into(),
        }
    }

    #[test]
    fn a_profile_that_does_not_fit_the_preset_gets_its_channels() {
        let hw = |streams| MicHw {
            preset: String::new(),
            period: 512,
            buffer: 2048,
            streams,
        };
        let lite = Preset::named("yandexmicro").unwrap();
        let linked = vec![
            stream("pcmC0D1c", 8, &[0, 2, 4, 6]),
            stream("pcmC0D0c", 2, &[0, 1]),
        ];
        assert_eq!(streams(&hw(linked.clone()), lite), linked);

        let plum = Preset::named("plum").unwrap();
        let three = [stream("pcmC0D1c", 3, &[0, 1, 2])];
        assert_eq!(streams(&hw(linked), plum), three);
        let absent = vec![stream("pcmC0D1c", 2, &[0, 1, 2])];
        assert_eq!(streams(&hw(absent), plum), three);
        assert_eq!(streams(&hw(Vec::new()), plum)[0].node, "pcmC0D2c");
    }
}
