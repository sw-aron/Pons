//! Per-phase timing for profiling slow operations.
//!
//! Set `PONS_TIMING=1` and operations that use a [`Phases`] print how long
//! each phase took, in milliseconds, to stderr:
//!
//! ```text
//! pons timing lane new: adopt=12 snapshot main=410 ... total=1630
//! ```

use std::time::Instant;

/// Whether `PONS_TIMING` asks for timings.
pub(crate) fn enabled() -> bool {
    matches!(
        std::env::var("PONS_TIMING").ok().as_deref().map(str::trim),
        Some("1" | "on" | "true" | "yes")
    )
}

/// Records the time between successive [`Phases::mark`] calls and prints
/// them when dropped, if timing is enabled. Costs nothing otherwise.
pub(crate) struct Phases {
    label: &'static str,
    start: Instant,
    last: Instant,
    phases: Option<Vec<(&'static str, u128)>>,
}

impl Phases {
    pub(crate) fn new(label: &'static str) -> Self {
        let now = Instant::now();
        Phases {
            label,
            start: now,
            last: now,
            phases: enabled().then(Vec::new),
        }
    }

    /// End the current phase and name it.
    pub(crate) fn mark(&mut self, phase: &'static str) {
        if let Some(phases) = &mut self.phases {
            let now = Instant::now();
            phases.push((phase, now.duration_since(self.last).as_millis()));
            self.last = now;
        }
    }
}

impl Drop for Phases {
    fn drop(&mut self) {
        if let Some(phases) = &self.phases {
            let mut line = format!("pons timing {}:", self.label);
            for (name, ms) in phases {
                line.push_str(&format!(" {name}={ms}"));
            }
            line.push_str(&format!(" total={}", self.start.elapsed().as_millis()));
            eprintln!("{line}");
        }
    }
}
