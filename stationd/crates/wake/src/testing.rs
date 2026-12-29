use std::sync::Arc;

use stationd_core::MIC_RATE;
use stationd_helpers::audio::{OPUS_RATE, OggReader, resample};

use crate::Check;

/// A recognizer that hears `text` in everything.
pub fn hears(text: Result<&str, &str>) -> Check {
    let text = text.map(str::to_owned).map_err(str::to_owned);
    Arc::new(move |_| {
        let text = text.clone();
        Box::pin(async move { text })
    })
}

pub fn recording(ogg: &[u8]) -> Vec<i16> {
    let pcm = OggReader::new().push(ogg).unwrap();
    resample(&pcm, OPUS_RATE, MIC_RATE)
}
