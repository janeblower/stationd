use std::f32::consts::TAU;

pub const RATE: u32 = 22_050;
/// Well below full scale: it is played to fall asleep to.
const LEVEL: f32 = 0.25;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Rain,
    Sea,
    White,
    Pink,
    Brown,
}

impl Kind {
    pub fn from_key(key: &str) -> Option<Self> {
        Some(match key {
            "rain" => Self::Rain,
            "sea" => Self::Sea,
            "white" => Self::White,
            "pink" => Self::Pink,
            "brown" => Self::Brown,
            _ => return None,
        })
    }
}

/// Noise generators: Paul Kellet's pink filter, a leaky integrator for
/// brown, random drops over pink for rain, and slow swells of brown for sea.
pub struct Noise {
    kind: Kind,
    rng: u64,
    pink: [f32; 3],
    brown: f32,
    drop: f32,
    t: u64,
}

impl Noise {
    pub fn new(kind: Kind, seed: u64) -> Self {
        Self {
            kind,
            rng: seed,
            pink: [0.0; 3],
            brown: 0.0,
            drop: 0.0,
            t: 0,
        }
    }

    fn white(&mut self) -> f32 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        (self.rng >> 40) as f32 / (1u64 << 23) as f32 - 1.0
    }

    fn pink(&mut self, w: f32) -> f32 {
        let p = &mut self.pink;
        p[0] = 0.997_65 * p[0] + w * 0.099_046;
        p[1] = 0.963 * p[1] + w * 0.296_516_4;
        p[2] = 0.57 * p[2] + w * 1.052_691_3;
        (p[0] + p[1] + p[2] + w * 0.184_8) * 0.25
    }

    fn brown(&mut self, w: f32) -> f32 {
        self.brown = (self.brown + 0.02 * w) / 1.02;
        self.brown * 3.5
    }

    fn sample(&mut self) -> f32 {
        let w = self.white();
        self.t += 1;
        match self.kind {
            Kind::White => w * 0.5,
            Kind::Pink => self.pink(w),
            Kind::Brown => self.brown(w),
            Kind::Rain => {
                let bed = self.pink(w) * 0.6;
                if self.white() > 0.998 {
                    self.drop = 0.3 + 0.4 * self.white().abs();
                }
                self.drop *= 0.996;
                bed + w * self.drop
            }
            Kind::Sea => {
                let wave_s = 9.0;
                let phase = self.t as f32 / (RATE as f32 * wave_s);
                let swell = 0.2 + 0.8 * (0.5 - 0.5 * (TAU * phase).cos());
                let surf = self.pink(w) * 0.3 * swell * swell;
                self.brown(w) * swell + surf
            }
        }
    }

    pub fn chunk(&mut self, samples: usize) -> Vec<i16> {
        (0..samples)
            .map(|_| {
                let s = (self.sample() * LEVEL).clamp(-1.0, 1.0);
                (s * f32::from(i16::MAX)) as i16
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use stationd_core::legacy::NOISES;

    use super::*;

    fn rms(x: &[i16]) -> f64 {
        (x.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / x.len() as f64).sqrt()
    }

    #[test]
    fn every_noise_is_audible_but_soft() {
        for (key, _) in NOISES {
            let kind = Kind::from_key(key).unwrap();
            let pcm = Noise::new(kind, 12345).chunk(RATE as usize * 20);
            let level = rms(&pcm);
            assert!((300.0..8000.0).contains(&level), "{key}: rms {level}");
            let peak = pcm.iter().map(|s| s.unsigned_abs()).max().unwrap();
            assert!(peak < i16::MAX as u16, "{key} clips");
        }
    }

    #[test]
    fn brown_noise_is_darker_than_white() {
        let diff = |kind| {
            let pcm = Noise::new(kind, 7).chunk(RATE as usize);
            let d: Vec<i16> = pcm.windows(2).map(|w| w[1].saturating_sub(w[0])).collect();
            rms(&d) / rms(&pcm)
        };
        assert!(diff(Kind::Brown) < diff(Kind::Pink));
        assert!(diff(Kind::Pink) < diff(Kind::White));
    }
}
