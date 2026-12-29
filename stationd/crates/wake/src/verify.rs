//! The stock second stage of a spotter (`verifier-model/`): a net on the NPU
//! that takes the log mel fbank around a hit and says whether the word is
//! there. `wake-verify`, a helper with the 64-bit libnnsdk.so, runs it.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::sync::{Mutex, TryLockError};

use anyhow::{Context, Result, bail, ensure};
use stationd_helpers::child;

use crate::fbank::{BINS, Fbank, SHIFT};
use crate::model::Flags;

/// Frames of the model's input: `wake-verify` takes no other size.
const FRAMES: usize = 208;

/// A spotter's verifier and its `flags.txt`.
pub struct Verifier {
    helper: PathBuf,
    model: PathBuf,
    /// Frames before and after the hit.
    left: usize,
    right: usize,
    threshold: f32,
    dither: f32,
    running: Mutex<Option<Helper>>,
}

struct Helper {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Verifier {
    /// The verifier in `dir`, run by `helper`.
    pub fn load(dir: &Path, helper: &Path) -> Result<Self> {
        let flags = Flags::read(dir)?;
        let (left, right) = (flags.get("left-context")?, flags.get("right-context")?);
        ensure!(
            window_frames(left, right) == FRAMES,
            "{left}+{right} frames of context, the helper takes {FRAMES}"
        );
        Ok(Self {
            helper: helper.to_owned(),
            model: dir.join(flags.text("verifier-model")?),
            left,
            right,
            threshold: flags.get("threshold")?,
            dither: flags.get("dither").unwrap_or(0.0),
            running: Mutex::new(None),
        })
    }

    /// Samples the verifier needs before the hit.
    pub fn before(&self) -> usize {
        self.left * SHIFT
    }

    /// Samples the verifier needs after the hit.
    pub fn after(&self) -> usize {
        self.right * SHIFT
    }

    /// Whether `score` passes, as maind decides it.
    pub fn passes(&self, score: f32) -> bool {
        score > self.threshold
    }

    /// The score of `pcm`: [`Self::before`] then [`Self::after`] samples
    /// around the hit. Blocks for the NPU; a failed helper is started again on
    /// the next call.
    pub fn score(&self, pcm: &[i16]) -> Result<f32> {
        let want = self.before() + self.after();
        ensure!(
            pcm.len() == want,
            "{} samples around the hit, not {want}",
            pcm.len()
        );
        // A helper hung on the NPU must not gather threads that wait for it.
        let mut running = match self.running.try_lock() {
            Ok(running) => running,
            Err(TryLockError::Poisoned(broken)) => broken.into_inner(),
            Err(TryLockError::WouldBlock) => bail!("still busy with the word before"),
        };
        let mut helper = match running.take() {
            Some(helper) => helper,
            None => self.start()?,
        };
        let mut score = [0; 4];
        helper
            .stdin
            .write_all(&features(pcm, self.dither))
            .and_then(|()| helper.stdout.read_exact(&mut score))
            .with_context(|| self.helper.display().to_string())?;
        *running = Some(helper);
        Ok(f32::from_le_bytes(score))
    }

    fn start(&self) -> Result<Helper> {
        let mut child = child::command(&self.helper)
            .arg(&self.model)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .with_context(|| self.helper.display().to_string())?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            bail!("{}: no pipes", self.helper.display());
        };
        Ok(Helper {
            child,
            stdin,
            stdout,
        })
    }
}

/// Frames Kaldi cuts from the window, as maind sizes the model's input.
fn window_frames(left: usize, right: usize) -> usize {
    ((left + right) * SHIFT).saturating_sub(400) / SHIFT + 1
}

/// The model's input: float32 little-endian, frame after frame.
fn features(pcm: &[i16], dither: f32) -> Vec<u8> {
    let mut out = Vec::with_capacity(FRAMES * BINS * 4);
    Fbank::new(dither).push(pcm, |frame| {
        out.extend(frame.iter().flat_map(|v| v.to_le_bytes()));
    });
    out
}

#[cfg(test)]
impl Verifier {
    /// The stock window of 194 and 16 frames, scored by `helper`.
    pub fn stock(helper: impl Into<PathBuf>) -> Self {
        Self {
            helper: helper.into(),
            model: "m".into(),
            left: 194,
            right: 16,
            threshold: 1.0,
            dither: 0.1,
            running: Mutex::new(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use stationd_helpers::testing::temp_dir;

    use super::*;

    #[test]
    fn the_stock_window_fills_the_input() {
        assert_eq!(window_frames(194, 16), FRAMES);
        assert_eq!(features(&[0; 210 * SHIFT], 0.0).len(), FRAMES * BINS * 4);
    }

    #[test]
    fn reads_the_stock_flags() {
        let dir = temp_dir("verifier");
        let flags = "dither 0.1\nleft-context 194\nright-context 16\n\
                     threshold 1.0849938779871031\nverifier-model model.nb\n";
        std::fs::write(dir.join("flags.txt"), flags).unwrap();
        let v = Verifier::load(&dir, Path::new("wv")).unwrap();
        assert_eq!((v.before(), v.after()), (194 * SHIFT, 16 * SHIFT));
        assert_eq!(v.model, dir.join("model.nb"));
        assert!(v.passes(1.09) && !v.passes(1.08));
        let other = flags.replace("194", "100");
        std::fs::write(dir.join("flags.txt"), other).unwrap();
        assert!(Verifier::load(&dir, Path::new("wv")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn scores_through_the_helper_and_starts_it_again() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("wake-verify");
        let helper = dir.join("wake-verify");
        // Answers 2.0 to one request, then exits.
        let script = format!(
            "#!/bin/sh\nhead -c {} >/dev/null\nprintf '\\000\\000\\000\\100'\n",
            FRAMES * BINS * 4
        );
        std::fs::write(&helper, script).unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
        let v = Verifier::stock(&helper);
        let pcm = vec![0; 210 * SHIFT];
        assert_eq!(v.score(&pcm).unwrap(), 2.0);
        assert!(v.score(&pcm).is_err(), "the helper is gone");
        assert_eq!(v.score(&pcm).unwrap(), 2.0, "and started again");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_missing_helper_is_an_error() {
        let v = Verifier::stock("/nonexistent/wake-verify");
        assert!(v.score(&[0; 210 * SHIFT]).is_err());
        assert!(v.score(&[0; 10]).is_err());
    }
}
