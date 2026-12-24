use serde::{Deserialize, Serialize};

use crate::{ModelError, ensure};

/// How loud one part of a song is, and how it is filtered.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StemLevel {
    /// `1.0` = as in the original, `0.0` = silent.
    pub volume: f32,
    pub mute: bool,
    /// While any stem is solo, only those are heard.
    pub solo: bool,
    /// From `-1.0`, only the lowest sounds, to `1.0`, only the highest. `0.0` =
    /// off.
    pub filter: f32,
}

impl Default for StemLevel {
    fn default() -> Self {
        Self {
            volume: 1.0,
            mute: false,
            solo: false,
            filter: 0.0,
        }
    }
}

/// The parts of a song that has been separated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stem {
    Drums,
    Bass,
    Vocals,
    /// Everything else.
    Other,
}

impl Stem {
    pub const ALL: [Self; 4] = [Self::Drums, Self::Bass, Self::Vocals, Self::Other];
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StemMix {
    pub drums: StemLevel,
    pub bass: StemLevel,
    pub vocals: StemLevel,
    pub other: StemLevel,
}

impl StemMix {
    pub fn get(&self, stem: Stem) -> &StemLevel {
        match stem {
            Stem::Drums => &self.drums,
            Stem::Bass => &self.bass,
            Stem::Vocals => &self.vocals,
            Stem::Other => &self.other,
        }
    }

    pub fn get_mut(&mut self, stem: Stem) -> &mut StemLevel {
        match stem {
            Stem::Drums => &mut self.drums,
            Stem::Bass => &mut self.bass,
            Stem::Vocals => &mut self.vocals,
            Stem::Other => &mut self.other,
        }
    }

    /// Volume that is left after mute and solo.
    pub fn gain(&self, stem: Stem) -> f32 {
        let any_solo = Stem::ALL.iter().any(|s| self.get(*s).solo);
        let level = self.get(stem);
        // Mute wins, so that a click on it always silences.
        if level.mute || (any_solo && !level.solo) {
            0.0
        } else {
            level.volume
        }
    }

    pub fn validate(&self) -> Result<(), ModelError> {
        Stem::ALL.iter().try_for_each(|stem| {
            let level = self.get(*stem);
            ensure(
                (0.0..=1.0).contains(&level.volume),
                "stem",
                "volume must be between 0 and 1",
            )?;
            ensure(
                (-1.0..=1.0).contains(&level.filter),
                "stem",
                "filter must be between -1 and 1",
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mute_and_solo_work_together() {
        let mut mix = StemMix::default();
        let gains = |mix: &StemMix| Stem::ALL.map(|s| mix.gain(s));
        assert_eq!(gains(&mix), [1.0; 4]);
        mix.bass.volume = 0.5;
        mix.drums.mute = true;
        assert_eq!(gains(&mix), [0.0, 0.5, 1.0, 1.0]);
        mix.bass.solo = true;
        mix.drums.solo = true;
        assert_eq!(gains(&mix), [0.0, 0.5, 0.0, 0.0]);
    }

    #[test]
    fn impossible_levels_are_refused() {
        let mut mix = StemMix::default();
        assert!(mix.validate().is_ok());
        mix.vocals.volume = f32::NAN;
        assert!(mix.validate().is_err());
        mix = StemMix::default();
        mix.other.filter = -1.5;
        assert!(mix.validate().is_err());
    }
}
