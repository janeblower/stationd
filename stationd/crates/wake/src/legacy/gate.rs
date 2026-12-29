//! Whether the wake word was really said.

use std::path::PathBuf;
use std::sync::Arc;

use stationd_core::legacy::{SAMPLE_RATE, Spot};
use stationd_helpers::fs::dir_size;
use stationd_helpers::journal::log;
use stationd_helpers::legacy::convert::wav;
use tokio::sync::mpsc;

use super::listen::{CONFIRM_BEFORE, Confirm, Mute, Unchecked};
use crate::{Verifier, confirms, eou};

/// The most the wake word clips of [`gate`] take on disk: about 350.
const SAMPLES_MAX: u64 = 16 << 20;

/// `spots` without the ones heard while the microphones are off, nor
/// those whose word `hear` does not find around it: before they are
/// passed on when they must come first, else while the phrase is heard.
/// Each clip is kept in `samples`, if given, to tune the check on.
pub fn gate<F, Fut>(
    mut spots: mpsc::UnboundedReceiver<Unchecked>,
    mute: Mute,
    hear: F,
    samples: Option<PathBuf>,
) -> mpsc::UnboundedReceiver<Spot>
where
    F: Fn(mpsc::UnboundedReceiver<Arc<[i16]>>) -> Fut + Send + 'static,
    Fut: Future<Output = Result<String, String>> + Send + 'static,
{
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(Unchecked { mut spot, confirm }) = spots.recv().await {
            if mute() {
                log(format_args!("wake word ignored: microphones off"));
                continue;
            }
            if let Some(confirm) = confirm {
                let (clip, heard) = mpsc::unbounded_channel();
                let first = confirm.first;
                let verdict = verdict(confirm, clip, hear(heard), samples.clone());
                if first {
                    if verdict.await != Some(true) {
                        continue;
                    }
                } else {
                    // asr-golos failing is no reason to go deaf.
                    spot.verdict = Some(Box::pin(async move { verdict.await != Some(false) }));
                }
            }
            if tx.send(spot).is_err() {
                return;
            }
        }
    });
    rx
}

/// Whether the word is in the clip: the stock verifier says so, or else
/// asr-golos finds it in `text`, heard in the clip passed on to `heard`;
/// `None` when neither could tell.
async fn verdict(
    confirm: Confirm,
    heard: mpsc::UnboundedSender<Arc<[i16]>>,
    text: impl Future<Output = Result<String, String>>,
    samples: Option<PathBuf>,
) -> Option<bool> {
    let Confirm {
        word,
        mut clip,
        verifier,
        ..
    } = confirm;
    let mut pcm = Vec::new();
    // The first block ends at the hit.
    let mut hit = None;
    let mut verifier = verifier;
    let mut heard = Some(heard);
    let mut text = std::pin::pin!(text);
    let text = loop {
        tokio::select! {
            block = clip.recv(), if heard.is_some() => {
                let Some(block) = block else {
                    heard = None;
                    continue;
                };
                let golos = if hit.is_none() {
                    hit = Some(block.len());
                    let skip = block.len().saturating_sub(eou::samples(CONFIRM_BEFORE));
                    Arc::from(&block[skip..])
                } else {
                    block.clone()
                };
                pcm.extend_from_slice(&block);
                // asr-golos may have failed already: the clip is still kept.
                let _ = heard.as_ref().map(|h| h.send(golos));
                let Some(at) = hit else { continue };
                if let Some(v) = verifier.take_if(|v| pcm.len() >= at + v.after())
                    && verified(&word, v, &pcm, at).await
                {
                    keep(samples, pcm, word, Some(true));
                    return Some(true);
                }
            }
            text = &mut text => break text,
        }
    };
    let verdict = match text {
        Ok(text) if confirms(&text, &word) => {
            log(format_args!("wake: «{word}» confirmed: [{text}]"));
            Some(true)
        }
        Ok(text) => {
            log(format_args!("wake: «{word}» not confirmed: [{text}]"));
            Some(false)
        }
        Err(err) => {
            log(format_args!("wake: «{word}» not checked: {err}"));
            None
        }
    };
    keep(samples, pcm, word, verdict);
    verdict
}

/// Whether the stock verifier passes the hit at `at` in `pcm`; when it
/// cannot tell, asr-golos decides alone.
async fn verified(word: &str, v: Arc<Verifier>, pcm: &[i16], at: usize) -> bool {
    let Some(window) = at
        .checked_sub(v.before())
        .and_then(|start| pcm.get(start..at + v.after()))
        .map(<[i16]>::to_vec)
    else {
        log(format_args!("wake: «{word}» too little audio to verify"));
        return false;
    };
    let scored = tokio::task::spawn_blocking(move || {
        let score = v.score(&window)?;
        Ok::<_, anyhow::Error>((score, v.passes(score)))
    })
    .await;
    match scored {
        Ok(Ok((score, true))) => {
            log(format_args!("wake: «{word}» verified, score {score:.2}"));
            true
        }
        Ok(Ok((score, false))) => {
            log(format_args!(
                "wake: «{word}» not verified, score {score:.2}"
            ));
            false
        }
        Ok(Err(err)) => {
            log(format_args!("wake: «{word}» not verified: {err:#}"));
            false
        }
        Err(err) => {
            log(format_args!("wake: «{word}» not verified: {err}"));
            false
        }
    }
}

fn keep(samples: Option<PathBuf>, pcm: Vec<i16>, word: String, verdict: Option<bool>) {
    if let Some(dir) = samples {
        keep_sample(dir, pcm, word, verdict);
    }
}

/// Keeps a wake word's clip, named by the time of its log line and its
/// verdict, until the folder holds [`SAMPLES_MAX`].
fn keep_sample(dir: PathBuf, pcm: Vec<i16>, word: String, verdict: Option<bool>) {
    tokio::task::spawn_blocking(move || {
        if dir_size(&dir).is_ok_and(|n| n >= SAMPLES_MAX) {
            return;
        }
        let what = match verdict {
            Some(true) => "yes",
            Some(false) => "no",
            None => "unchecked",
        };
        let at = jiff::Timestamp::now().strftime("%Y%m%d-%H%M%S%.3f");
        let path = dir.join(format!("{at}-{word}-{what}.wav"));
        let wav = wav(&pcm, SAMPLE_RATE);
        if let Err(err) = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(&path, wav)) {
            log(format_args!("wake: {}: {err}", path.display()));
        }
    });
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use super::*;

    fn spot(confirm: Option<(&str, bool)>) -> Unchecked {
        Unchecked {
            spot: Spot {
                phrase: Box::pin(async { Err("none".to_owned()) }),
                audio: mpsc::unbounded_channel().1,
                verdict: None,
                button: false,
            },
            confirm: confirm.map(|(word, first)| {
                let (clip, rx) = mpsc::unbounded_channel();
                clip.send(Arc::from(vec![0i16; 4])).unwrap();
                Confirm {
                    word: word.to_owned(),
                    clip: rx,
                    verifier: None,
                    first,
                }
            }),
        }
    }

    #[tokio::test]
    async fn the_gate_passes_confirmed_words_and_open_microphones() {
        let off = Arc::new(AtomicBool::new(false));
        let muted = off.clone();
        let mute: Mute = Arc::new(move || muted.load(Ordering::Relaxed));
        let (tx, rx) = mpsc::unbounded_channel();
        let samples = std::env::temp_dir().join(format!("stationd-wake-{}", uuid::Uuid::new_v4()));
        let hear = |mut clip: mpsc::UnboundedReceiver<Arc<[i16]>>| async move {
            assert_eq!(clip.recv().await.unwrap().len(), 4);
            Ok::<_, String>("джарвис".to_owned())
        };
        let mut out = gate(rx, mute, hear, Some(samples.clone()));
        tx.send(spot(Some(("яндекс", true)))).unwrap();
        tx.send(spot(Some(("джарвис", true)))).unwrap();
        tx.send(spot(None)).unwrap();
        tx.send(spot(Some(("алиса", false)))).unwrap();
        for _ in 0..2 {
            let spot = out.recv().await.unwrap();
            assert!(spot.verdict.is_none());
        }
        let later = out.recv().await.unwrap().verdict.unwrap();
        assert!(!later.await, "«алиса» is not «джарвис»");
        off.store(true, Ordering::Relaxed);
        tx.send(spot(None)).unwrap();
        drop(tx);
        assert!(out.recv().await.is_none());
        for _ in 0..100 {
            if std::fs::read_dir(&samples).is_ok_and(|d| d.count() == 3) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let names: Vec<String> = std::fs::read_dir(&samples)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            names.iter().any(|n| n.ends_with("-джарвис-yes.wav")),
            "{names:?}"
        );
        assert!(
            names.iter().any(|n| n.ends_with("-яндекс-no.wav")),
            "{names:?}"
        );
        assert!(
            names.iter().any(|n| n.ends_with("-алиса-no.wav")),
            "{names:?}"
        );
        std::fs::remove_dir_all(samples).unwrap();
    }
}
