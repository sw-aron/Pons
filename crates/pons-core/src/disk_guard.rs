//! The disk guard's settings and levels (lane storage, stage 2). The guard
//! itself (measuring, cleaning, refusing starts) lives in `pons-api`.
//!
//! Stored per machine in `~/.pons/disk-guard.toml` (or
//! `$PONS_HOME/disk-guard.toml`); only the owner changes it.
//!
//! ```toml
//! enabled = true
//! warn_percent = 15.0   # warn below 15% free ...
//! warn_gb = 30.0        # ... or 30 GB, whichever is smaller
//! act_percent = 8.0     # clean finished lanes below 8% ...
//! act_gb = 15.0         # ... or 15 GB, whichever is smaller
//! starts_allowed_until = 0  # the owner's override (unix seconds)
//! ```
//!
//! A level's line on a volume is the smaller of its two parts, so a big
//! volume isn't called low with hundreds of gigabytes free and a small one
//! isn't left to fill up. A part set to 0 is left out; both 0 switches the
//! level off. While both levels are on, each part the warning has needs an
//! action part of the same kind no larger than it, so the action line is
//! never above the warning line on any volume.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::registry::pons_home;

/// Decimal gigabytes, as sizes are shown everywhere in Pons.
pub const GB: f64 = 1_000_000_000.0;

pub const DEFAULT_WARN_PERCENT: f64 = 15.0;
pub const DEFAULT_WARN_GB: f64 = 30.0;
pub const DEFAULT_ACT_PERCENT: f64 = 8.0;
pub const DEFAULT_ACT_GB: f64 = 15.0;

/// How low free space is on a volume.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// Above the warning line.
    Ok,
    /// Below the warning line: the owner is told.
    Warn,
    /// Below the action line: finished lanes' build output is cleaned.
    Act,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Ok => "ok",
            Level::Warn => "warn",
            Level::Act => "act",
        }
    }
}

/// The guard's settings for this machine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GuardSettings {
    /// Off: nothing is measured on a schedule, cleaned or refused.
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default = "warn_percent")]
    pub warn_percent: f64,
    #[serde(default = "warn_gb")]
    pub warn_gb: f64,
    #[serde(default = "act_percent")]
    pub act_percent: f64,
    #[serde(default = "act_gb")]
    pub act_gb: f64,
    /// Until when (unix seconds) agents start even though free space is
    /// below the action line: the owner's override. 0: none.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub starts_allowed_until: i64,
}

fn yes() -> bool {
    true
}
fn warn_percent() -> f64 {
    DEFAULT_WARN_PERCENT
}
fn warn_gb() -> f64 {
    DEFAULT_WARN_GB
}
fn act_percent() -> f64 {
    DEFAULT_ACT_PERCENT
}
fn act_gb() -> f64 {
    DEFAULT_ACT_GB
}
fn is_zero(n: &i64) -> bool {
    *n == 0
}

impl Default for GuardSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            warn_percent: DEFAULT_WARN_PERCENT,
            warn_gb: DEFAULT_WARN_GB,
            act_percent: DEFAULT_ACT_PERCENT,
            act_gb: DEFAULT_ACT_GB,
            starts_allowed_until: 0,
        }
    }
}

/// A level's line on a volume of `total` bytes: the smaller of `percent`
/// of it and `gb`, leaving out a part that's 0. `None`: the level is off.
pub fn line(percent: f64, gb: f64, total: u64) -> Option<u64> {
    let by_percent = (percent > 0.0).then(|| (total as f64 * percent / 100.0) as u64);
    let by_size = (gb > 0.0).then_some((gb * GB) as u64);
    match (by_percent, by_size) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

impl GuardSettings {
    /// Below this many free bytes, the owner is told.
    pub fn warn_below(&self, total: u64) -> Option<u64> {
        line(self.warn_percent, self.warn_gb, total)
    }

    /// Below this many free bytes, finished lanes are cleaned. Never above
    /// the warning line (a hand-edited file isn't checked), so acting
    /// always means warning too and cleanup's target is above where it
    /// started.
    pub fn act_below(&self, total: u64) -> Option<u64> {
        let act = line(self.act_percent, self.act_gb, total)?;
        Some(match self.warn_below(total) {
            Some(warn) => act.min(warn),
            None => act,
        })
    }

    /// How low `free` of `total` bytes is.
    pub fn level(&self, total: u64, free: u64) -> Level {
        if self.act_below(total).is_some_and(|line| free < line) {
            Level::Act
        } else if self.warn_below(total).is_some_and(|line| free < line) {
            Level::Warn
        } else {
            Level::Ok
        }
    }

    /// Whether the owner's override lets agents start at `now`.
    pub fn starts_allowed(&self, now: i64) -> bool {
        self.starts_allowed_until > now
    }

    /// Thresholds that make sense: percentages within 0-100, sizes not
    /// negative, and acting no earlier than warning on any volume.
    pub fn validate(&self) -> Result<(), String> {
        for (name, value) in [
            ("warn_percent", self.warn_percent),
            ("act_percent", self.act_percent),
        ] {
            if !(0.0..=100.0).contains(&value) {
                return Err(format!("{name} must be between 0 and 100 (got {value})"));
            }
        }
        for (name, value) in [("warn_gb", self.warn_gb), ("act_gb", self.act_gb)] {
            if !value.is_finite() || value < 0.0 {
                return Err(format!("{name} must be 0 or more (got {value})"));
            }
        }
        // A part left out is no line at all, so each part the warning has
        // needs an action part of the same kind no larger than it: acting
        // by size alone would act first on a small volume (15 GB is above
        // 15% of 50 GB), by percentage alone on a large one. Turning a
        // whole level off is fine.
        let warning = self.warn_percent > 0.0 || self.warn_gb > 0.0;
        let acting = self.act_percent > 0.0 || self.act_gb > 0.0;
        if warning && acting {
            for (act_name, act, warn_name, warn, volume) in [
                (
                    "act_percent",
                    self.act_percent,
                    "warn_percent",
                    self.warn_percent,
                    "small",
                ),
                ("act_gb", self.act_gb, "warn_gb", self.warn_gb, "large"),
            ] {
                if warn <= 0.0 {
                    continue;
                }
                if act <= 0.0 {
                    return Err(format!(
                        "{act_name} is off but {warn_name} is {warn}: on a {volume} volume cleaning would start before the warning. Set {act_name} to {warn} or less, or turn {warn_name} off too"
                    ));
                }
                if act > warn {
                    return Err(format!(
                        "{act_name} ({act}) is above {warn_name} ({warn}): cleaning would start before the warning"
                    ));
                }
            }
        }
        Ok(())
    }
}

pub fn settings_path() -> PathBuf {
    pons_home().join("disk-guard.toml")
}

/// This machine's settings (the defaults when there's no file).
pub fn read_settings() -> Result<GuardSettings, String> {
    let path = settings_path();
    match std::fs::read_to_string(&path) {
        Ok(text) => toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(GuardSettings::default()),
        Err(e) => Err(format!("reading {}: {e}", path.display())),
    }
}

/// Save the settings (checked first). Written by rename, so a reader never
/// sees half a file.
pub fn save_settings(settings: &GuardSettings) -> Result<(), String> {
    settings.validate()?;
    let path = settings_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    }
    let text = toml::to_string(settings).map_err(|e| e.to_string())?;
    let tmp = path.with_extension(format!("toml.{}", std::process::id()));
    std::fs::write(&tmp, text).map_err(|e| format!("writing {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("writing {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const G: u64 = 1_000_000_000;

    /// The smaller part wins: a 2 TB volume warns at 30 GB (not 300), a
    /// 100 GB one at 15 GB (not 30).
    #[test]
    fn a_line_is_the_smaller_part() {
        let s = GuardSettings::default();
        assert_eq!(s.warn_below(2000 * G), Some(30 * G));
        assert_eq!(s.warn_below(100 * G), Some(15 * G));
        assert_eq!(s.act_below(2000 * G), Some(15 * G));
        assert_eq!(s.act_below(100 * G), Some(8 * G));
        assert_eq!(line(0.0, 20.0, 100 * G), Some(20 * G));
        assert_eq!(line(10.0, 0.0, 100 * G), Some(10 * G));
        assert_eq!(line(0.0, 0.0, 100 * G), None);
    }

    #[test]
    fn levels() {
        let s = GuardSettings::default();
        assert_eq!(s.level(1000 * G, 31 * G), Level::Ok);
        assert_eq!(s.level(1000 * G, 29 * G), Level::Warn);
        assert_eq!(s.level(1000 * G, 14 * G), Level::Act);
        let off = GuardSettings {
            act_percent: 0.0,
            act_gb: 0.0,
            ..s
        };
        assert_eq!(off.level(1000 * G, 1), Level::Warn);
        assert!(Level::Act > Level::Warn && Level::Warn > Level::Ok);
    }

    #[test]
    fn nonsense_is_refused() {
        let s = GuardSettings::default();
        assert!(s.validate().is_ok());
        for bad in [
            GuardSettings {
                warn_percent: 120.0,
                ..s.clone()
            },
            GuardSettings {
                act_gb: -1.0,
                ..s.clone()
            },
            GuardSettings {
                act_percent: 20.0,
                ..s.clone()
            },
            GuardSettings {
                act_gb: 40.0,
                ..s.clone()
            },
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
        }
        // Warning by size only: acting by percentage is fine.
        let size_only = GuardSettings {
            warn_percent: 0.0,
            ..s
        };
        assert!(size_only.validate().is_ok());
    }

    /// A part left out (0) counts as no line, not a line at zero: acting
    /// without a part warning has would act first on some volume.
    #[test]
    fn leaving_out_an_action_part_cannot_invert_the_lines() {
        let s = GuardSettings::default();
        for bad in [
            // Act by size alone: 15 GB, above a 50 GB volume's 7.5 GB warning.
            GuardSettings {
                act_percent: 0.0,
                ..s.clone()
            },
            // Act by percentage alone: 8% of 2 TB, above a 30 GB warning.
            GuardSettings {
                act_gb: 0.0,
                ..s.clone()
            },
        ] {
            let err = bad.validate().expect_err(&format!("{bad:?}"));
            assert!(err.contains("before the warning"), "{err}");
        }
        // Turning acting or warning off entirely stays allowed.
        let act_off = GuardSettings {
            act_percent: 0.0,
            act_gb: 0.0,
            ..s.clone()
        };
        assert!(act_off.validate().is_ok());
        let warn_off = GuardSettings {
            warn_percent: 0.0,
            warn_gb: 0.0,
            ..s.clone()
        };
        assert!(warn_off.validate().is_ok());
        // Leaving out the same part on both sides is fine.
        for ok in [
            GuardSettings {
                warn_percent: 0.0,
                act_percent: 0.0,
                ..s.clone()
            },
            GuardSettings {
                warn_gb: 0.0,
                act_gb: 0.0,
                ..s.clone()
            },
        ] {
            assert!(ok.validate().is_ok(), "{ok:?}");
        }
    }

    /// Whatever the file says (it's read without checking), the action
    /// line is never above the warning line, on small and large volumes.
    #[test]
    fn resolved_lines_never_invert() {
        let s = GuardSettings::default();
        let hand_edited = [
            GuardSettings {
                act_percent: 0.0,
                ..s.clone()
            },
            GuardSettings {
                act_gb: 0.0,
                ..s.clone()
            },
            GuardSettings {
                act_percent: 50.0,
                act_gb: 500.0,
                ..s.clone()
            },
        ];
        for bad in hand_edited {
            for total in [50 * G, 100 * G, 2000 * G] {
                let (warn, act) = (bad.warn_below(total), bad.act_below(total));
                assert!(
                    act.unwrap() <= warn.unwrap(),
                    "{bad:?} on {total}: act {act:?} > warn {warn:?}"
                );
                // 10 GB free on 50 GB is above warning (7.5): not acting.
                if total == 50 * G {
                    assert_eq!(bad.level(total, 10 * G), Level::Ok, "{bad:?}");
                }
            }
        }
    }

    #[test]
    fn a_file_needs_only_what_it_changes() {
        let s: GuardSettings = toml::from_str("act_gb = 5.0").unwrap();
        assert_eq!(
            s,
            GuardSettings {
                act_gb: 5.0,
                ..GuardSettings::default()
            }
        );
        assert!(
            !toml::to_string(&s)
                .unwrap()
                .contains("starts_allowed_until")
        );
    }
}
