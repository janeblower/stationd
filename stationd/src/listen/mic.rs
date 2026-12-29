//! The microphone: its last seconds, and each block as it comes.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::broadcast;

use crate::journal::log;

pub const SAMPLE_RATE: u32 = 16_000;
/// Blocks come every 32 ms; a longer pause means the kept audio no longer
/// ends now.
const MAX_GAP: Duration = Duration::from_millis(200);
pub const KEEP: Duration = Duration::from_secs(2);
/// Blocks of 32 ms a listener may fall behind the stream by.
const LIVE_BLOCKS: usize = 64;
/// How often the pulse file is touched while the runtime hears the
/// microphone: the service restarts a stationd whose pulse stops.
const PULSE_EVERY: Duration = Duration::from_secs(30);
const PULSE_WRITE: Duration = Duration::from_secs(5);

/// The speaker's microphone, 16 kHz mono without echo.
#[derive(Clone)]
pub struct Mic {
    ring: Arc<Mutex<Ring>>,
    live: broadcast::Sender<Arc<[i16]>>,
}

/// The microphone at one moment: the live blocks go on where `tail` ends.
pub(super) struct Cut {
    pub(super) available: Duration,
    pub(super) tail: Vec<i16>,
    pub(super) live: [broadcast::Receiver<Arc<[i16]>>; 2],
}

impl Default for Mic {
    fn default() -> Self {
        Self {
            ring: Arc::default(),
            live: broadcast::channel(LIVE_BLOCKS).0,
        }
    }
}

impl Mic {
    pub fn push(&self, block: &[i16]) {
        let gap = {
            let mut ring = self.lock();
            // No phrase being taken is no receiver; that is not an error.
            let _ = self.live.send(block.into());
            ring.push(block, Instant::now())
        };
        if gap {
            log(format_args!("mic: the stream paused, audio dropped"));
        }
    }

    pub fn live(&self) -> broadcast::Receiver<Arc<[i16]>> {
        self.live.subscribe()
    }

    pub(super) fn cut(&self) -> Cut {
        let ring = self.lock();
        Cut {
            available: ring.available(Instant::now()),
            tail: ring.tail(KEEP),
            live: [self.live(), self.live()],
        }
    }

    /// Touches `path` every [`PULSE_EVERY`] in which blocks came. It runs
    /// beside the other tasks: a stalled runtime stops it.
    pub async fn pulse(self, path: PathBuf) {
        let mut live = self.live();
        loop {
            tokio::time::sleep(PULSE_EVERY).await;
            if !heard_since(&mut live) {
                continue;
            }
            match tokio::time::timeout(PULSE_WRITE, tokio::fs::write(&path, b"")).await {
                Ok(Ok(())) => {}
                Ok(Err(err)) => log(format_args!("pulse {}: {err}", path.display())),
                Err(_) => log(format_args!("pulse {}: timed out", path.display())),
            }
        }
    }

    fn lock(&self) -> MutexGuard<'_, Ring> {
        self.ring.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Whether any block came since the last call, all of them taken.
fn heard_since(live: &mut broadcast::Receiver<Arc<[i16]>>) -> bool {
    let mut heard = false;
    loop {
        match live.try_recv() {
            Ok(_) | Err(broadcast::error::TryRecvError::Lagged(_)) => heard = true,
            Err(_) => return heard,
        }
    }
}

/// The last [`KEEP`] of the stream, 16 kHz mono.
#[derive(Debug, Default)]
struct Ring {
    samples: VecDeque<i16>,
    last: Option<Instant>,
}

impl Ring {
    /// Appends a block that arrived at `now`; true when a gap dropped the
    /// audio kept before it.
    fn push(&mut self, block: &[i16], now: Instant) -> bool {
        let gap = self.last.is_some_and(|t| now - t > MAX_GAP);
        if gap {
            self.samples.clear();
        }
        self.samples.extend(block);
        let keep = samples_in(KEEP);
        if self.samples.len() > keep {
            self.samples.drain(..self.samples.len() - keep);
        }
        self.last = Some(now);
        gap
    }

    /// How much audio up to `now` is kept; none if the stream has stalled.
    fn available(&self, now: Instant) -> Duration {
        match self.last {
            Some(t) if now.saturating_duration_since(t) <= MAX_GAP => {
                Duration::from_secs_f64(self.samples.len() as f64 / SAMPLE_RATE as f64)
            }
            _ => Duration::ZERO,
        }
    }

    /// The last `span` of kept audio, or all of it if less is kept.
    fn tail(&self, span: Duration) -> Vec<i16> {
        let n = samples_in(span).min(self.samples.len());
        self.samples
            .range(self.samples.len() - n..)
            .copied()
            .collect()
    }
}

fn samples_in(span: Duration) -> usize {
    (span.as_millis() as usize) * SAMPLE_RATE as usize / 1000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pulse_needs_blocks_since_the_last_beat() {
        let (tx, mut live) = broadcast::channel::<Arc<[i16]>>(2);
        assert!(!heard_since(&mut live));
        for _ in 0..5 {
            tx.send(Arc::from(&[0i16; 4][..])).unwrap();
        }
        assert!(heard_since(&mut live), "lagging is hearing too");
        assert!(!heard_since(&mut live));
    }

    #[test]
    fn the_live_blocks_go_on_where_the_tail_ends() {
        let mic = Mic::default();
        mic.push(&[1; 4]);
        let mut cut = mic.cut();
        mic.push(&[2; 4]);
        assert_eq!(cut.tail, [1; 4]);
        assert!(!cut.available.is_zero());
        for live in &mut cut.live {
            assert_eq!(*live.try_recv().unwrap(), [2; 4]);
            assert!(live.try_recv().is_err());
        }
    }

    #[test]
    fn keeps_two_seconds() {
        let mut ring = Ring::default();
        let t = Instant::now();
        for i in 0..100u32 {
            let block = [i as i16; 512];
            assert!(!ring.push(&block, t + Duration::from_millis(32 * i as u64)));
        }
        let now = t + Duration::from_millis(32 * 99);
        assert_eq!(ring.available(now), KEEP);
        let tail = ring.tail(Duration::from_millis(64));
        assert_eq!(tail.len(), 1024);
        assert!(tail[..512].iter().all(|&s| s == 98) && tail[512..].iter().all(|&s| s == 99));
        assert_eq!(ring.tail(Duration::from_secs(5)).len(), 32_000);
        assert_eq!(ring.available(now + Duration::from_secs(1)), Duration::ZERO);
    }

    #[test]
    fn a_gap_drops_the_old_audio() {
        let mut ring = Ring::default();
        let t = Instant::now();
        ring.push(&[1; 512], t);
        assert!(ring.push(&[2; 512], t + Duration::from_millis(500)));
        assert_eq!(ring.tail(Duration::from_secs(2)), vec![2; 512]);
    }
}
