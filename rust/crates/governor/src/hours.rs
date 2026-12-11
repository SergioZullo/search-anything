//! "Index only at set hours": a port of `IndexHours` (Sources/DigUpKit/IndexHours.swift), checked against it on a
//! spring-forward and a fall-back night (see tests/hours.rs).

use serde::{Deserialize, Serialize};

/// From `start` to `end`, minutes after midnight, across midnight when `end` comes first. The same two: all day.
/// Same fields as the shell's `Hours`, so settings load as they are.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hours {
    pub start: u32,
    pub end: u32,
}

impl Default for Hours {
    /// 01:00-07:00: the night, when a Mac that's left on has nothing else to do.
    fn default() -> Hours {
        Hours::NIGHT
    }
}

impl Hours {
    pub const NIGHT: Hours = Hours {
        start: 60,
        end: 420,
    };

    /// As Swift's init: any number wraps into one day.
    pub fn new(start: i64, end: i64) -> Hours {
        Hours {
            start: start.rem_euclid(1440) as u32,
            end: end.rem_euclid(1440) as u32,
        }
    }

    /// Both ends inside one day.
    pub fn is_normal(self) -> bool {
        self.start < 1440 && self.end < 1440
    }

    pub fn normalized(self) -> Hours {
        Hours::new(self.start.into(), self.end.into())
    }

    /// Whether indexing may run at `minute` after local midnight. Looks only at the clock's face, as Swift does, so
    /// a time a clock change skips counts as inside once the clock has passed it, and a time that comes twice
    /// counts both times.
    pub fn contains(self, minute: u32) -> bool {
        let Hours { start, end } = self.normalized();
        let minute = minute % 1440;
        if start == end {
            true
        } else if start < end {
            minute >= start && minute < end
        } else {
            minute >= start || minute < end
        }
    }

    /// Minutes on the clock's face until `contains` changes, or None for all day. Over a clock change the real
    /// time is an hour more or less, which is why callers recheck within a minute rather than sleep this long
    /// (Swift asks the calendar for the next real time instead).
    pub fn minutes_until_change(self, minute: u32) -> Option<u32> {
        let Hours { start, end } = self.normalized();
        if start == end {
            return None;
        }
        let target = if self.contains(minute) { end } else { start };
        let minute = minute % 1440;
        Some((target + 1440 - minute) % 1440)
    }
}
