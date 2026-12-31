//! Moving through the hour grid with the keyboard, and moving events in it
//! with the pointer. The window draws what these work out.
use chrono::{Duration, NaiveDate};

/// The minutes one key press or one step of a drag covers.
pub const SLOT: i32 = 30;
pub const SNAP: i32 = 15;
const DAY: i32 = 24 * 60;

/// The slot of the hour grid the keyboard is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    pub day: NaiveDate,
    pub minute: i32,
}
impl Slot {
    pub fn new(day: NaiveDate, minute: i32) -> Self {
        Self {
            day,
            minute: minute.clamp(0, DAY - SLOT) / SLOT * SLOT,
        }
    }
    /// `by` slots later, on the same day.
    pub fn later(self, by: i32) -> Self {
        Self::new(self.day, self.minute + by * SLOT)
    }
    pub fn hour(self) -> u32 {
        self.minute as u32 / 60
    }
    pub fn past_hour(self) -> u32 {
        self.minute as u32 % 60
    }
    /// Whether an event of the day from `start` to `end`, in minutes, is here.
    pub fn holds(self, start: i32, end: i32) -> bool {
        start < self.minute + SLOT && end.max(start + 1) > self.minute
    }
}

/// The minutes of a drag, in steps, that keep the start on its day.
pub fn snapped(start: i32, minutes: i32) -> i32 {
    let step = (f64::from(minutes) / f64::from(SNAP)).round() as i32 * SNAP;
    step.clamp(-start, (DAY - SNAP - start).max(0))
}

/// The time between two moments moved as one: both move, the length stays.
pub fn shift(days: i32, minutes: i32) -> Duration {
    Duration::days(i64::from(days)) + Duration::minutes(i64::from(minutes))
}
