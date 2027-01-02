//! Whether the wake word was really said.

use std::sync::Arc;
use std::time::Duration;

use stationd_core::Block;
use stationd_helpers::journal::log;
use tokio::sync::{broadcast, mpsc};

use crate::Check;
use crate::eou::samples;
use crate::listen::next;
use crate::verify::Verifier;

/// The audio around a wake word that [`Check`] must find it in: the hit comes
/// about as the word ends. Measured best on Golos farfield (75/76 hits kept,
/// none of 34 false ones) over [-2 s, +0.5 s] (71/76).
const BEFORE: Duration = Duration::from_millis(1200);
const AFTER: Duration = Duration::from_millis(300);
/// A verdict later than this keeps the user waiting for no use.
const WITHIN: Duration = Duration::from_secs(3);

/// A wake word the first stage has heard.
pub struct Suspect {
    pub word: String,
    /// The stock second stage, asked before [`Check`].
    pub verifier: Option<Arc<Verifier>>,
    /// Kept back until the verdict even while the speaker is silent.
    pub doubtful: bool,
}

/// Whether the word is there: the audio up to the hit is `before`, and `live`
/// goes on from it. `None` when nobody could tell, which is to be taken for a
/// yes: better a false wake than a deaf speaker.
pub async fn said(
    suspect: Suspect,
    before: Vec<i16>,
    live: broadcast::Receiver<Block>,
    check: Check,
) -> Option<bool> {
    let Suspect { word, verifier, .. } = suspect;
    let verdict = judge(&word, verifier, before, live, check);
    tokio::time::timeout(WITHIN, verdict)
        .await
        .unwrap_or_else(|_| {
            log(format_args!("wake: «{word}» not checked in {WITHIN:?}"));
            None
        })
}

/// The verifier's yes is enough. Its no is not: alone it loses one word of
/// eight, so [`Check`] may still find the word.
async fn judge(
    word: &str,
    mut verifier: Option<Arc<Verifier>>,
    before: Vec<i16>,
    mut live: broadcast::Receiver<Block>,
    check: Check,
) -> Option<bool> {
    let hit = before.len();
    let (clip, heard) = mpsc::unbounded_channel();
    let _ = clip.send(before[hit.saturating_sub(samples(BEFORE))..].into());
    let mut text = tokio::spawn(check(heard));
    let mut text_done = None;
    let mut pcm = before;
    let mut denied = false;
    while pcm.len() - hit < samples(AFTER) {
        // A recognizer that is not there fails at once: nobody needs the rest.
        let block = if verifier.is_none() && text_done.is_none() {
            tokio::select! {
                biased;
                res = &mut text => {
                    let res = res.unwrap_or_else(|err| Err(err.to_string()));
                    if let Err(err) = res {
                        log(format_args!("wake: «{word}» not checked: {err}"));
                        return denied.then_some(false);
                    }
                    text_done = Some(res);
                    continue;
                }
                block = next(&mut live) => match block {
                    Ok(block) => block,
                    Err(_) => break,
                },
            }
        } else {
            match next(&mut live).await {
                Ok(block) => block,
                Err(_) => break,
            }
        };
        pcm.extend_from_slice(&block);
        // The recognizer may be gone already.
        let _ = clip.send(block);
        if let Some(v) = verifier.take_if(|v| pcm.len() - hit >= v.after()) {
            match verified(word, v, &pcm, hit).await {
                Some(true) => {
                    text.abort();
                    return Some(true);
                }
                no => denied = no.is_some(),
            }
        }
    }
    drop(clip);
    let outcome = match text_done {
        Some(res) => res,
        None => text.await.unwrap_or_else(|err| Err(err.to_string())),
    };
    match outcome {
        Ok(text) if confirms(&text, word) => {
            log(format_args!("wake: «{word}» confirmed: [{text}]"));
            Some(true)
        }
        Ok(text) => {
            log(format_args!("wake: «{word}» not confirmed: [{text}]"));
            Some(false)
        }
        Err(err) => {
            log(format_args!("wake: «{word}» not checked: {err}"));
            denied.then_some(false)
        }
    }
}

/// What the stock verifier says of the hit at `hit` in `pcm`; `None` when it
/// cannot tell.
async fn verified(word: &str, v: Arc<Verifier>, pcm: &[i16], hit: usize) -> Option<bool> {
    let Some(start) = hit.checked_sub(v.before()) else {
        log(format_args!("wake: «{word}» too little audio to verify"));
        return None;
    };
    let window = pcm[start..hit + v.after()].to_vec();
    let scored = tokio::task::spawn_blocking(move || v.score(&window).map(|s| (s, v.passes(s))));
    match scored.await.unwrap_or_else(|err| Err(err.into())) {
        Ok((score, passes)) => {
            let not = if passes { "" } else { "not " };
            log(format_args!(
                "wake: «{word}» {not}verified, score {score:.2}"
            ));
            Some(passes)
        }
        Err(err) => {
            log(format_args!("wake: «{word}» not verified: {err:#}"));
            None
        }
    }
}

/// Whether `text` holds `word`: one of its words is at most a third of the
/// letters away from it.
fn confirms(text: &str, word: &str) -> bool {
    let plain = |s: &str| s.to_lowercase().replace('ё', "е");
    let word: Vec<char> = plain(word).chars().collect();
    plain(text)
        .split(|c: char| !c.is_alphabetic())
        .any(|w| distance(&w.chars().collect::<Vec<_>>(), &word) <= word.len() / 3)
}

/// Levenshtein distance.
fn distance(a: &[char], b: &[char]) -> usize {
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut diag = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let next = (diag + usize::from(ca != cb))
                .min(row[j] + 1)
                .min(row[j + 1] + 1);
            diag = row[j + 1];
            row[j + 1] = next;
        }
    }
    row[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::hears;

    #[test]
    fn a_word_is_confirmed_by_its_forms_not_by_its_lookalikes() {
        for text in ["алиса", "алисе включи радио", "ну Алиса"] {
            assert!(confirms(text, "алиса"), "{text}");
        }
        assert!(confirms("яндекс", "яндекс"));
        for text in ["джарвис", "шарвис", "жарвис", "джаровис", "шавис", ""]
        {
            assert!(!confirms(text, "яндекс"), "{text}");
        }
        assert!(!confirms("харис харис", "алиса"));
    }

    /// The verdict on «алиса» with a second of audio around it.
    async fn verdict(verifier: Option<Verifier>, check: Check) -> Option<bool> {
        let suspect = Suspect {
            word: "алиса".into(),
            verifier: verifier.map(Arc::new),
            doubtful: false,
        };
        let (tx, live) = broadcast::channel(64);
        for _ in 0..20 {
            tx.send(Arc::from([0i16; 512])).unwrap();
        }
        said(suspect, vec![0; 32_000], live, check).await
    }

    #[tokio::test]
    async fn the_check_decides_and_its_silence_is_a_yes() {
        assert_eq!(verdict(None, hears(Ok("алиса"))).await, Some(true));
        assert_eq!(verdict(None, hears(Ok("радио"))).await, Some(false));
        assert_eq!(verdict(None, hears(Err("nobody runs"))).await, None);
        // A verifier that does not start has not told either.
        let broken = Some(Verifier::stock("/nonexistent/wake-verify"));
        assert_eq!(verdict(broken, hears(Err("nobody runs"))).await, None);
    }

    #[tokio::test]
    async fn the_check_hears_the_word_and_a_little_after_it() {
        let (tx, mut lengths) = mpsc::unbounded_channel();
        let check: Check = Arc::new(move |mut clip| {
            let tx = tx.clone();
            Box::pin(async move {
                let mut n = 0;
                while let Some(block) = clip.recv().await {
                    n += block.len();
                }
                let _ = tx.send(n);
                Ok("алиса".into())
            })
        });
        assert_eq!(verdict(None, check).await, Some(true));
        let want = samples(BEFORE + AFTER);
        assert!((want..want + 512).contains(&lengths.recv().await.unwrap()));
    }

    #[tokio::test(start_paused = true)]
    async fn a_check_that_never_answers_is_a_yes() {
        let stuck: Check = Arc::new(|_| Box::pin(std::future::pending()));
        assert_eq!(verdict(None, stuck).await, None);
    }

    #[tokio::test(start_paused = true)]
    async fn with_nobody_to_check_it_the_word_is_not_waited_out() {
        let suspect = Suspect {
            word: "алиса".into(),
            verifier: None,
            doubtful: false,
        };
        let (_tx, live) = broadcast::channel(64);
        let started = tokio::time::Instant::now();
        let said = said(suspect, vec![0; 32_000], live, hears(Err("nobody runs"))).await;
        assert_eq!(said, None);
        assert!(started.elapsed() < Duration::from_millis(50));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_verifiers_yes_is_enough_and_its_no_is_not() {
        use std::os::unix::fs::PermissionsExt;
        let dir = stationd_helpers::testing::temp_dir("verdict");
        let answers = |name: &str, bytes: &str| {
            let helper = dir.join(name);
            let script = format!("#!/bin/sh\nhead -c 33280 >/dev/null\nprintf '{bytes}'\n");
            std::fs::write(&helper, script).unwrap();
            std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
            Some(Verifier::stock(helper))
        };
        let (yes, no) = ("\\000\\000\\000\\100", "\\000\\000\\000\\000");
        let radio = || hears(Ok("радио"));
        let nobody = hears(Err("nobody runs"));
        assert_eq!(verdict(answers("a", yes), radio()).await, Some(true));
        let found = verdict(answers("b", no), hears(Ok("алиса"))).await;
        assert_eq!(found, Some(true));
        assert_eq!(verdict(answers("c", no), radio()).await, Some(false));
        assert_eq!(verdict(answers("d", no), nobody).await, Some(false));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
