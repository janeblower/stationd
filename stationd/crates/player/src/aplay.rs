//! The firmware's `aplay`: stationd is a static 64-bit program and cannot
//! share the 32-bit dmix itself.

use std::io::{self, Write};
use std::process::Stdio;
#[cfg(test)]
use std::sync::{Arc, Mutex, Weak};

use anyhow::{Context, Result, bail};
use stationd_helpers::audio::pcm_bytes;
use stationd_helpers::child;
use stationd_helpers::journal::log;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, ChildStderr, Command};
use tokio::sync::oneshot;

/// An ALSA device and the format it is given.
#[derive(Debug, Clone)]
pub(crate) struct Device {
    pub pcm: String,
    pub rate: u32,
    pub channels: usize,
    /// Takes the samples instead of `aplay`.
    #[cfg(test)]
    pub heard: Option<Arc<Mutex<Vec<i16>>>>,
}

impl Device {
    pub fn new(pcm: &str, rate: u32, channels: usize) -> Self {
        Self {
            pcm: pcm.into(),
            rate,
            channels,
            #[cfg(test)]
            heard: None,
        }
    }

    /// The two ends of a sound: a thread writes it, a task sees it through. The
    /// pipe between stationd and `aplay` lasts for 85 ms on some models, and a
    /// task is held up for longer now and then.
    pub fn sound(&self) -> (Feed, Fed) {
        let (opened, aplay) = oneshot::channel();
        let feed = Feed {
            device: self.clone(),
            opened: Some(opened),
            to: None,
        };
        (feed, Fed(aplay))
    }

    fn open(&self) -> Result<(Aplay, Box<dyn Write + Send>)> {
        #[cfg(test)]
        if let Some(heard) = &self.heard {
            let open = Arc::default();
            let ear = Ear(heard.clone(), Arc::downgrade(&open));
            return Ok((Aplay::Heard { _open: open }, Box::new(ear)));
        }
        let mut command = child::command("aplay");
        command
            .args(["-q", "-t", "raw", "-f", "S16_LE", "-D", &self.pcm])
            .args(["-r", &self.rate.to_string()])
            .args(["-c", &self.channels.to_string(), "-"]);
        let (program, to) = Program::start(command)?;
        Ok((Aplay::Program(program), Box::new(to)))
    }
}

/// Takes the samples; dropped, it is the end of the sound.
pub(crate) struct Feed {
    pub device: Device,
    /// Until the first samples.
    opened: Option<oneshot::Sender<Aplay>>,
    to: Option<Box<dyn Write + Send>>,
}

impl Feed {
    /// Blocks until the samples are taken, roughly in real time. Fails once
    /// `aplay` is gone.
    pub fn write(&mut self, samples: &[i16]) -> Result<()> {
        if samples.is_empty() {
            return Ok(());
        }
        if let Some(opened) = self.opened.take() {
            let (aplay, to) = self.device.open()?;
            self.to = Some(to);
            // Nobody takes it when the sound was stopped meanwhile: it ends.
            let _ = opened.send(aplay);
        }
        let bytes: Vec<u8> = pcm_bytes(samples).collect();
        let to = self.to.as_mut().context("aplay did not start")?;
        to.write_all(&bytes).context("aplay ended early")
    }
}

/// Dropped, it stops the sound at once.
pub(crate) struct Fed(oneshot::Receiver<Aplay>);

impl Fed {
    /// With the [`Feed`] gone, waits until everything written has been heard;
    /// `None` if that was nothing.
    pub async fn finish(mut self) -> Option<Result<()>> {
        match self.0.try_recv().ok()? {
            Aplay::Program(program) => Some(program.finish().await),
            #[cfg(test)]
            Aplay::Heard { .. } => Some(Ok(())),
        }
    }
}

#[cfg_attr(test, allow(clippy::large_enum_variant))]
enum Aplay {
    Program(Program),
    #[cfg(test)]
    Heard {
        /// For [`Ear`] to see it dropped.
        _open: Arc<()>,
    },
}

/// What is written to instead of `aplay` while that is there.
#[cfg(test)]
struct Ear(Arc<Mutex<Vec<i16>>>, Weak<()>);

#[cfg(test)]
impl Write for Ear {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.1.upgrade().ok_or(io::ErrorKind::BrokenPipe)?;
        let samples = stationd_helpers::audio::pcm_from_le_bytes(bytes);
        stationd_helpers::lock(&self.0).extend(samples);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct Program(Child);

impl Program {
    fn start(command: std::process::Command) -> Result<(Self, io::PipeWriter)> {
        let (samples, to) = io::pipe()?;
        let mut child = Command::from(command)
            .stdin(samples)
            .stderr(Stdio::piped())
            // Off the speaker there is no SIGTERM to send.
            .kill_on_drop(!cfg!(target_os = "linux"))
            .spawn()
            .context("cannot start aplay")?;
        if let Some(said) = child.stderr.take() {
            tokio::spawn(pass_on(said));
        }
        Ok((Self(child), to))
    }

    async fn finish(mut self) -> Result<()> {
        let status = self.0.wait().await?;
        if !status.success() {
            bail!("aplay: {status}");
        }
        Ok(())
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        // None once it has ended.
        if let Some(pid) = self.0.id() {
            child::terminate(pid);
        }
    }
}

/// Logs what `aplay` says, but for its write cut short: that is how it ends
/// when the sound is stopped.
async fn pass_on(said: ChildStderr) {
    let mut lines = BufReader::new(said).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if !line.ends_with("Interrupted system call") {
            let line = line.trim_start_matches("aplay: ");
            log(format_args!("aplay: {line}"));
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::time::Duration;

    use stationd_helpers::audio::pcm_from_le_bytes;
    use stationd_helpers::testing::temp_dir;
    use tokio::task::spawn_blocking;
    use tokio::time::timeout;

    use super::*;

    fn sh(script: &str) -> (Program, io::PipeWriter) {
        let mut command = child::command("sh");
        command.args(["-c", script]);
        Program::start(command).unwrap()
    }

    #[tokio::test]
    async fn the_samples_reach_the_program() {
        let out = temp_dir("aplay").join("pcm");
        let (aplay, to) = sh(&format!("cat > '{}'", out.display()));
        let mut feed = Feed {
            device: Device::new("", 48_000, 1),
            opened: None,
            to: Some(Box::new(to)),
        };
        feed.write(&[1, -2]).unwrap();
        feed.write(&[300]).unwrap();
        drop(feed);
        aplay.finish().await.unwrap();
        assert_eq!(
            pcm_from_le_bytes(&std::fs::read(&out).unwrap()),
            [1, -2, 300]
        );
    }

    /// Writes until it fails, which has to be soon.
    async fn until_broken(mut to: io::PipeWriter) {
        let writes = spawn_blocking(move || while to.write_all(&[0; 1 << 16]).is_ok() {});
        let broken = timeout(Duration::from_secs(5), writes).await;
        broken.expect("the thread goes on writing").unwrap();
    }

    #[tokio::test]
    async fn a_talkative_program_is_not_held_up() {
        let (aplay, to) = sh("head -c 200000 /dev/zero | tr '\\0' x >&2; cat");
        drop(to);
        let ended = timeout(Duration::from_secs(10), aplay.finish()).await;
        ended.expect("stuck on a full pipe").unwrap();
    }

    #[tokio::test]
    async fn a_program_that_ends_early_is_an_error() {
        let (aplay, to) = sh("exit 3");
        until_broken(to).await;
        let err = aplay.finish().await.unwrap_err();
        assert!(err.to_string().contains("exit status: 3"), "{err}");
    }

    #[tokio::test]
    async fn dropping_the_program_ends_the_thread_that_writes_to_it() {
        let (aplay, to) = sh("exec cat >/dev/null");
        let written = tokio::spawn(until_broken(to));
        tokio::time::sleep(Duration::from_millis(100)).await;
        drop(aplay);
        written.await.unwrap();
    }

    /// Killed outright, aplay left the dmix locked for every later aplay.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_dropped_one_may_close_the_device() {
        let mark = temp_dir("aplay").join("closed");
        let (aplay, _to) = sh(&format!(
            "trap 'touch {}; exit 0' TERM; while :; do sleep 0.05; done",
            mark.display()
        ));
        tokio::time::sleep(Duration::from_millis(200)).await;
        drop(aplay);
        for _ in 0..100 {
            if mark.exists() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("no SIGTERM");
    }
}
