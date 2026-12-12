//! The stock second stage of a spotter (`verifier-model/`): a net on the
//! NPU that takes the log mel fbank around a hit and says whether the word
//! is there. maind runs it after every hit; `wake-verify`, a helper that
//! loads the speaker's libnnsdk.so, runs it for stationd.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Mutex;

use anyhow::{Context, Result};

use super::fbank::{BINS, Fbank, SHIFT};

/// Frames of the model's input: `wake-verify` takes no other size.
const FRAMES: usize = 208;

/// A spotter's verifier and its `flags.txt`.
pub struct Verifier {
    helper: PathBuf,
    model: PathBuf,
    lib: PathBuf,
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
    /// The verifier of the spotter in `dir`, run by `helper`; `None` when
    /// the spotter has none.
    pub fn load(dir: &Path, helper: &Path) -> Result<Option<Self>> {
        let dir = dir.join("verifier-model");
        let path = dir.join("flags.txt");
        let flags = match std::fs::read_to_string(&path) {
            Ok(flags) => flags,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err).with_context(|| format!("{}", path.display())),
        };
        let flag = |key: &str| {
            flags
                .lines()
                .find_map(|l| l.strip_prefix(key)?.strip_prefix(' '))
                .map(str::trim)
                .with_context(|| format!("no {key} in {}", path.display()))
        };
        let number = |key: &str| -> Result<f32> {
            flag(key)?
                .parse()
                .with_context(|| format!("bad {key} in {}", path.display()))
        };
        let frames = |key: &str| -> Result<usize> {
            flag(key)?
                .parse()
                .with_context(|| format!("bad {key} in {}", path.display()))
        };
        let (left, right) = (frames("left-context")?, frames("right-context")?);
        anyhow::ensure!(
            window_frames(left, right) == FRAMES,
            "{}: {left}+{right} frames of context, the helper takes {FRAMES}",
            path.display()
        );
        Ok(Some(Self {
            helper: helper.to_owned(),
            model: dir.join(flag("verifier-model")?),
            // A relative path is the model's, as maind takes it.
            lib: dir.join(flag("verifier-lib")?),
            left,
            right,
            threshold: number("threshold")?,
            dither: number("dither").unwrap_or(0.0),
            running: Mutex::new(None),
        }))
    }

    /// Samples the verifier needs before and after the hit.
    pub fn before(&self) -> usize {
        self.left * SHIFT
    }

    pub fn after(&self) -> usize {
        self.right * SHIFT
    }

    /// Whether `score` passes, as maind decides it.
    pub fn passes(&self, score: f32) -> bool {
        score > self.threshold
    }

    /// The score of `pcm`: [`Self::before`] then [`Self::after`] samples
    /// around the hit. Blocks for the NPU; a failed helper is started
    /// again on the next call.
    pub fn score(&self, pcm: &[i16]) -> Result<f32> {
        anyhow::ensure!(
            pcm.len() == self.before() + self.after(),
            "{} samples around the hit, not {}",
            self.before() + self.after(),
            pcm.len()
        );
        let feats = features(pcm, self.dither);
        let mut running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        if running.is_none() {
            *running = Some(self.start()?);
        }
        let helper = running.as_mut().context("no helper")?;
        let asked = helper.stdin.write_all(&feats).and_then(|()| {
            let mut score = [0; 4];
            helper.stdout.read_exact(&mut score).map(|()| score)
        });
        match asked {
            Ok(score) => Ok(f32::from_le_bytes(score)),
            Err(err) => {
                *running = None;
                Err(err).with_context(|| format!("{}", self.helper.display()))
            }
        }
    }

    fn start(&self) -> Result<Helper> {
        let mut child = Command::new(&self.helper)
            .arg(&self.model)
            .arg(&self.lib)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .with_context(|| format!("{}", self.helper.display()))?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            anyhow::bail!("{}: no pipes", self.helper.display());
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
mod tests {
    use super::*;

    #[test]
    fn the_stock_window_fills_the_input() {
        assert_eq!(window_frames(194, 16), FRAMES);
        assert_eq!(features(&[0; 210 * SHIFT], 0.0).len(), FRAMES * BINS * 4);
    }

    #[test]
    fn reads_flags_and_skips_spotters_without_one() {
        let dir = std::env::temp_dir().join(format!("verify-{}", std::process::id()));
        assert!(Verifier::load(&dir, Path::new("wv")).unwrap().is_none());
        std::fs::create_dir_all(dir.join("verifier-model")).unwrap();
        std::fs::write(
            dir.join("verifier-model/flags.txt"),
            "dither 0.1\nleft-context 194\nright-context 16\n\
             threshold 1.0849938779871031\nverifier-lib /usr/lib/libnnsdk.so\n\
             verifier-model model.nb\n",
        )
        .unwrap();
        let v = Verifier::load(&dir, Path::new("wv")).unwrap().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!((v.before(), v.after()), (194 * SHIFT, 16 * SHIFT));
        assert_eq!(
            v.lib,
            dir.join("verifier-model")
                .join(Path::new("/usr/lib/libnnsdk.so"))
        );
        assert_eq!(v.model, dir.join("verifier-model/model.nb"));
        assert!(v.passes(1.09) && !v.passes(1.08));
    }

    #[cfg(unix)]
    #[test]
    fn scores_through_the_helper_and_starts_it_again() {
        use std::os::unix::fs::PermissionsExt;
        let helper = std::env::temp_dir().join(format!("wake-verify-{}", std::process::id()));
        // Answers 2.0 to one request, then exits.
        let script = format!(
            "#!/bin/sh\nhead -c {} >/dev/null\nprintf '\\000\\000\\000\\100'\n",
            FRAMES * BINS * 4
        );
        std::fs::write(&helper, script).unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
        let v = Verifier {
            helper: helper.clone(),
            model: "m".into(),
            lib: "l".into(),
            left: 194,
            right: 16,
            threshold: 1.0,
            dither: 0.1,
            running: Mutex::new(None),
        };
        let pcm = vec![0; 210 * SHIFT];
        assert_eq!(v.score(&pcm).unwrap(), 2.0);
        assert!(v.score(&pcm).is_err(), "the helper is gone");
        assert_eq!(v.score(&pcm).unwrap(), 2.0, "and started again");
        std::fs::remove_file(helper).unwrap();
    }

    #[test]
    fn a_missing_helper_is_an_error() {
        let v = Verifier {
            helper: "/nonexistent/wake-verify".into(),
            model: "m".into(),
            lib: "l".into(),
            left: 194,
            right: 16,
            threshold: 1.0,
            dither: 0.0,
            running: Mutex::new(None),
        };
        assert!(v.score(&[0; 210 * SHIFT]).is_err());
        assert!(v.score(&[0; 10]).is_err());
    }
}
