//! The firmware's `aplay`: stationd is a static 64-bit program and cannot
//! share the 32-bit dmix itself.

use std::process::Stdio;

use anyhow::{Context, Result, bail};
use stationd_helpers::audio::pcm_bytes;
use stationd_helpers::child;
use tokio::io::AsyncWriteExt;
use tokio::process::{Child, ChildStdin, Command};

/// An ALSA device and the format it is given.
#[derive(Debug, Clone)]
pub(crate) struct Device {
    pub pcm: String,
    pub rate: u32,
    pub channels: usize,
    /// Takes the samples instead of `aplay`.
    #[cfg(test)]
    pub heard: Option<std::sync::Arc<std::sync::Mutex<Vec<i16>>>>,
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

    pub fn open(&self) -> Result<Aplay> {
        #[cfg(test)]
        if let Some(heard) = &self.heard {
            return Ok(Aplay::Heard(heard.clone()));
        }
        let mut command = child::command("aplay");
        command
            .args(["-q", "-t", "raw", "-f", "S16_LE", "-D", &self.pcm])
            .args(["-r", &self.rate.to_string()])
            .args(["-c", &self.channels.to_string(), "-"]);
        Program::start(command).map(Aplay::Program)
    }
}

/// Plays until finished; dropped, it stops at once.
#[cfg_attr(test, expect(clippy::large_enum_variant))]
pub(crate) enum Aplay {
    Program(Program),
    #[cfg(test)]
    Heard(std::sync::Arc<std::sync::Mutex<Vec<i16>>>),
}

impl Aplay {
    /// Returns once the samples are taken, roughly in real time.
    pub async fn write(&mut self, samples: &[i16]) -> Result<()> {
        match self {
            Self::Program(program) => program.write(samples).await,
            #[cfg(test)]
            Self::Heard(heard) => {
                stationd_helpers::lock(heard).extend(samples);
                tokio::task::yield_now().await;
                Ok(())
            }
        }
    }

    /// Waits until everything written has been heard.
    pub async fn finish(self) -> Result<()> {
        match self {
            Self::Program(program) => program.finish().await,
            #[cfg(test)]
            Self::Heard(_) => Ok(()),
        }
    }
}

pub(crate) struct Program {
    child: Child,
    stdin: Option<ChildStdin>,
}

impl Program {
    fn start(command: std::process::Command) -> Result<Self> {
        let mut child = Command::from(command)
            .stdin(Stdio::piped())
            // Off the speaker there is no SIGTERM to send.
            .kill_on_drop(!cfg!(target_os = "linux"))
            .spawn()
            .context("cannot start aplay")?;
        Ok(Self {
            stdin: child.stdin.take(),
            child,
        })
    }

    async fn write(&mut self, samples: &[i16]) -> Result<()> {
        let bytes: Vec<u8> = pcm_bytes(samples).collect();
        if let Some(stdin) = &mut self.stdin
            && stdin.write_all(&bytes).await.is_ok()
        {
            return Ok(());
        }
        self.stdin = None;
        bail!("aplay ended early: {}", self.child.wait().await?)
    }

    async fn finish(mut self) -> Result<()> {
        self.stdin = None;
        let status = self.child.wait().await?;
        if !status.success() {
            bail!("aplay: {status}");
        }
        Ok(())
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        // None once it has ended.
        if let Some(pid) = self.child.id() {
            child::terminate(pid);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::time::Duration;

    use stationd_helpers::audio::pcm_from_le_bytes;
    use stationd_helpers::testing::temp_dir;

    use super::*;

    fn sh(script: &str) -> Program {
        let mut command = child::command("sh");
        command.args(["-c", script]);
        Program::start(command).unwrap()
    }

    #[tokio::test]
    async fn the_samples_reach_the_program() {
        let out = temp_dir("aplay").join("pcm");
        let mut aplay = sh(&format!("cat > '{}'", out.display()));
        aplay.write(&[1, -2]).await.unwrap();
        aplay.write(&[300]).await.unwrap();
        aplay.finish().await.unwrap();
        assert_eq!(
            pcm_from_le_bytes(&std::fs::read(&out).unwrap()),
            [1, -2, 300]
        );
    }

    #[tokio::test]
    async fn a_program_that_ends_early_is_an_error() {
        let mut aplay = sh("exit 3");
        let mut written = Ok(());
        for _ in 0..100 {
            written = aplay.write(&[0; 48_000]).await;
            if written.is_err() {
                break;
            }
        }
        assert!(written.unwrap_err().to_string().contains("exit status: 3"));
        assert!(aplay.finish().await.is_err());
    }

    /// Killed outright, aplay left the dmix locked for every later aplay.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_dropped_one_may_close_the_device() {
        let mark = temp_dir("aplay").join("closed");
        let aplay = sh(&format!(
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
