//! Six clocks for one request, and the numbers a speed table is made of.

use std::time::Instant;

/// The moments a request passes, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// The screen was read.
    Looked,
    /// The model's first words arrived.
    FirstToken,
    /// The first whole command line was known.
    FirstLine,
    /// The safety rules had looked at that line.
    Checked,
    /// The first line that acts had run.
    Acted,
    /// A new look showed the result that was asked for.
    Verified,
}

impl Mark {
    pub const ALL: [(Mark, &'static str); 6] = [
        (Mark::Looked, "looked"),
        (Mark::FirstToken, "first token"),
        (Mark::FirstLine, "first line"),
        (Mark::Checked, "checked"),
        (Mark::Acted, "acted"),
        (Mark::Verified, "verified"),
    ];
}

/// Times one request, from [`Clock::start`].
#[derive(Debug, Clone)]
pub struct Clock {
    start: Instant,
    at: [Option<Instant>; Mark::ALL.len()],
}

impl Clock {
    pub fn start() -> Clock {
        Clock {
            start: Instant::now(),
            at: Default::default(),
        }
    }

    /// Only the first time counts.
    pub fn mark(&mut self, mark: Mark) {
        self.at[mark as usize].get_or_insert_with(Instant::now);
    }

    /// Milliseconds from the start, or None for a moment that never came.
    pub fn ms(&self, mark: Mark) -> Option<f64> {
        let at = self.at[mark as usize]?;
        Some(at.duration_since(self.start).as_secs_f64() * 1000.0)
    }

    /// Milliseconds this part took: from the last moment before it that came.
    pub fn part(&self, mark: Mark) -> Option<f64> {
        let before = (0..mark as usize).rev().find_map(|i| self.at[i]).unwrap_or(self.start);
        Some(self.at[mark as usize]?.duration_since(before).as_secs_f64() * 1000.0)
    }
}

/// The value a share `q` (0 to 1) of `values` stays under, read between the two
/// nearest ones, as Freefall's speed tables do. None when there are no values.
pub fn percentile(values: &[f64], q: f64) -> Option<f64> {
    let mut v = values.to_vec();
    v.sort_by(f64::total_cmp);
    let last = v.len().checked_sub(1)?;
    let at = last as f64 * q.clamp(0.0, 1.0);
    let low = at as usize;
    Some(v[low] + (v[(low + 1).min(last)] - v[low]) * at.fract())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_match_freefall() {
        let v = [40.0, 10.0, 30.0, 20.0];
        assert_eq!(percentile(&v, 0.5), Some(25.0));
        assert!((percentile(&v, 0.95).unwrap() - 38.5).abs() < 1e-9);
        assert_eq!(percentile(&v, 0.0), Some(10.0));
        assert_eq!(percentile(&v, 1.0), Some(40.0));
        assert_eq!(percentile(&[7.0], 0.95), Some(7.0));
        assert_eq!(percentile(&[], 0.5), None);
    }

    #[test]
    fn a_clock_keeps_the_first_time_and_admits_what_never_came() {
        let mut clock = Clock::start();
        clock.mark(Mark::Acted);
        let first = clock.ms(Mark::Acted).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        clock.mark(Mark::Acted);
        assert_eq!(clock.ms(Mark::Acted), Some(first));
        clock.mark(Mark::Verified);
        assert!(clock.ms(Mark::Verified).unwrap() >= first + 5.0);
        assert_eq!(clock.ms(Mark::FirstToken), None);
        assert_eq!(clock.part(Mark::FirstToken), None);
        // Nothing was looked at or asked, so acting took all of it so far.
        assert_eq!(clock.part(Mark::Acted), clock.ms(Mark::Acted));
        let whole = clock.part(Mark::Acted).unwrap() + clock.part(Mark::Verified).unwrap();
        assert!((whole - clock.ms(Mark::Verified).unwrap()).abs() < 1e-6);
    }

    #[test]
    fn every_mark_has_its_own_place() {
        for (i, (mark, _)) in Mark::ALL.iter().enumerate() {
            assert_eq!(*mark as usize, i);
        }
    }
}
