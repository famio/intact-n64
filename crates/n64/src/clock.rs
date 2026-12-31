//! The clock on Animal Forest's cartridge, which answers beside the controllers: after n64brew's
//! "Joybus Protocol" and libdragon's rtc.c. It goes by the host's time, and keeps what the game
//! set as the difference from that.

use intact_state::snapshot;

use crate::CLOCK;

/// Ticks in a CPU cycle: each fast-forward speed up to 8 divides them.
const TICKS: u64 = 840;
const TICKS_PER_MS: u64 = CLOCK / 1000 * TICKS;
const DAY_MS: i64 = 86_400_000;
/// 2000-01-01 in ms since 1970: what it shows until it is told the time.
const YEAR_2000: i64 = 10_957 * DAY_MS;
/// Further from 1970 than any time it can show, in ms.
const FAR: i64 = 1 << 43;
/// How far the host's time may go back before the clock follows.
const AHEAD_MS: u64 = 60_000;

/// What it is, as it says it itself.
const ID: [u8; 2] = [0x00, 0x10];

/// In byte 0 of block 0: that blocks 1 and 2 take no writes.
const KEEP_MEMORY: u8 = 1;
const KEEP_TIME: u8 = 2;
/// In byte 1: either bit stops it.
const STOP: u8 = 6;
/// The bits block 0 has. What those of bytes 4 and 5 do is not known.
const CONTROL_BITS: [u8; 8] = [KEEP_MEMORY | KEEP_TIME, STOP, 0, 0, 0x7F, 0x3F, 0, 0];

/// What a save file with a clock ends in, after [`LENGTH`] - 16 bytes of it.
const TAIL: &[u8; 16] = b"INTACT N64 RTC 1";
/// How many bytes the clock adds to a save file.
pub const LENGTH: usize = 48;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Clock {
    kept: Kept,
    /// Ticks since the host's time was `host`.
    ticks: u64,
    /// The host's local time in ms since 1970, once it was told.
    host: Option<u64>,
    /// Changes with what the battery keeps, but for the time passing.
    generation: u64,
}
snapshot!(Clock { kept: Kept, ticks: u64, host: Option<u64> } skip { generation });

/// What its battery keeps.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Kept {
    control: [u8; 8],
    /// Block 1.
    memory: [u8; 8],
    /// How many ms it is ahead of the host's time; or, while it is stopped, the time it shows.
    time: i64,
    /// How many days its weekday is ahead of the date's.
    weekday: u8,
}
snapshot!(Kept { control: [u8; 8], memory: [u8; 8], time: i64, weekday: u8 });

impl Default for Kept {
    /// A clock that shows the host's time.
    fn default() -> Self {
        let control = [KEEP_MEMORY | KEEP_TIME, 0, 0, 0, 0, 0, 0, 0];
        Self { control, memory: [0; 8], time: 0, weekday: 0 }
    }
}

impl Kept {
    fn stopped(&self) -> bool {
        self.control[1] & STOP != 0
    }
}

impl Clock {
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Goes on from `old`, whose place a state has given it.
    pub fn follow(&mut self, old: &Self) {
        self.generation = old.generation + (self.kept != old.kept) as u64;
    }

    /// Whether a state left it as one can be.
    pub fn sane(&self) -> bool {
        // As far from the host's time as two times it can show are.
        self.kept.time.unsigned_abs() <= 2 * FAR as u64
            && self.kept.weekday < 7
            && self.ticks < 1 << 62
    }

    /// Runs it on by CPU cycles, of a console that is `speed` times too fast.
    pub fn run(&mut self, cycles: u64, speed: u32) {
        self.ticks += cycles * TICKS / speed as u64;
    }

    /// The host's time, as far as it knows.
    fn moment(&self) -> u64 {
        self.host.unwrap_or(YEAR_2000 as u64).saturating_add(self.ticks / TICKS_PER_MS)
    }

    /// Takes the host's local time, in ms since 1970, if it is `at_least_ms` behind that or far
    /// ahead of it; whether it jumped.
    pub fn catch_up(&mut self, now_ms: u64, at_least_ms: u64) -> bool {
        let moment = self.moment();
        let off = now_ms.saturating_sub(moment) >= at_least_ms.max(1)
            || moment > now_ms.saturating_add(AHEAD_MS);
        let known = self.host.is_some();
        if off || !known {
            (self.host, self.ticks) = (Some(now_ms), 0);
        }
        off && known
    }

    /// What it shows, in ms since 1970.
    fn time(&self) -> i64 {
        if self.kept.stopped() {
            return self.kept.time;
        }
        (self.moment().min(FAR as u64) as i64 + self.kept.time).clamp(-FAR, FAR)
    }

    fn change(&mut self, change: impl FnOnce(&mut Kept)) {
        let old = self.kept.clone();
        change(&mut self.kept);
        self.generation += (self.kept != old) as u64;
    }

    /// Has it show `time` from now on, with this for block 0.
    fn set(&mut self, time: i64, control: [u8; 8]) {
        let moment = self.moment().min(FAR as u64) as i64;
        self.change(|kept| {
            kept.control = control;
            kept.time = if kept.stopped() { time } else { time - moment };
        });
    }

    fn status(&self) -> u8 {
        // Neither its battery nor its crystal ever fails.
        if self.kept.stopped() { 0x80 } else { 0 }
    }

    /// Its answer to a command, all of which are its alone.
    pub fn answer(&mut self, command: &[u8]) -> Option<Vec<u8>> {
        match *command {
            [6, ..] => Some(vec![ID[0], ID[1], self.status()]),
            [7, block, ..] => {
                let mut answer = self.block(block & 3).to_vec();
                answer.push(self.status());
                Some(answer)
            }
            [8, block, ref bytes @ ..] => {
                // Through at once, where a console takes some milliseconds.
                self.write(block & 3, bytes.first_chunk()?);
                Some(vec![self.status()])
            }
            _ => None,
        }
    }

    fn block(&self, block: u8) -> [u8; 8] {
        match block {
            0 => self.kept.control,
            1 => self.kept.memory,
            2 => self.date(),
            _ => [0; 8],
        }
    }

    fn write(&mut self, block: u8, bytes: &[u8; 8]) {
        let keeps = |bit| self.kept.control[0] & bit != 0;
        match block {
            0 => {
                let control = std::array::from_fn(|n| bytes[n] & CONTROL_BITS[n]);
                if (control[1] & STOP != 0) == self.kept.stopped() {
                    self.change(|kept| kept.control = control);
                } else {
                    self.set(self.time(), control);
                }
            }
            1 if !keeps(KEEP_MEMORY) => self.change(|kept| kept.memory = *bytes),
            // Whether it takes the time while it runs is not known.
            2 if !keeps(KEEP_TIME) => self.set_date(bytes),
            _ => {}
        }
    }

    /// Second, minute, hour, day, weekday from Sunday on, month, year, and centuries since 1900.
    fn date(&self) -> [u8; 8] {
        let time = self.time();
        let days = time.div_euclid(DAY_MS);
        let second = time.rem_euclid(DAY_MS) / 1000;
        let (year, month, day) = civil_from_days(days);
        let year = (year - 1900).rem_euclid(200);
        [
            to_bcd(second % 60),
            to_bcd(second / 60 % 60),
            // The top bit is always there.
            to_bcd(second / 3600) | 0x80,
            to_bcd(day),
            (weekday(days) + self.kept.weekday) % 7,
            to_bcd(month),
            to_bcd(year % 100),
            to_bcd(year / 100),
        ]
    }

    fn set_date(&mut self, bytes: &[u8; 8]) {
        let [second, minute, hour, day, week, month, year, century] = *bytes;
        let year = 1900 + from_bcd(century).min(1) * 100 + from_bcd(year).min(99);
        let month = from_bcd(month & 0x1F).clamp(1, 12);
        let days = days_from_civil(year, month, from_bcd(day & 0x3F).clamp(1, 31));
        let minutes = from_bcd(hour & 0x3F).min(23) * 60 + from_bcd(minute & 0x7F).min(59);
        let seconds = minutes * 60 + from_bcd(second & 0x7F).min(59);
        self.set(days * DAY_MS + seconds * 1000, self.kept.control);
        self.change(|kept| kept.weekday = (week % 8 + 7 - weekday(days)) % 7);
    }

    /// What a save file has of it: nothing while it is as it was made, showing the host's time.
    pub fn file(&self) -> Option<[u8; LENGTH]> {
        let Kept { control, memory, time, weekday } = &self.kept;
        (self.kept != Kept::default()).then(|| {
            let mut file = [0; LENGTH];
            file[..8].copy_from_slice(control);
            file[8..16].copy_from_slice(memory);
            file[16..24].copy_from_slice(&time.to_le_bytes());
            file[24] = *weekday;
            file[LENGTH - TAIL.len()..].copy_from_slice(TAIL);
            file
        })
    }

    pub fn load(&mut self, file: &[u8; LENGTH]) {
        let part = |at: usize| std::array::from_fn::<u8, 8, _>(|n| file[at + n]);
        self.change(|kept| {
            *kept = Kept {
                control: std::array::from_fn(|n| file[n] & CONTROL_BITS[n]),
                memory: part(8),
                time: i64::from_le_bytes(part(16)).clamp(-FAR, FAR),
                weekday: file[24] % 7,
            }
        });
    }
}

/// A save file without the clock at its end, and that.
pub fn split(file: &[u8]) -> (&[u8], Option<&[u8; LENGTH]>) {
    match file.split_last_chunk() {
        Some((rest, clock)) if clock.ends_with(TAIL) => (rest, Some(clock)),
        _ => (file, None),
    }
}

fn from_bcd(byte: u8) -> i64 {
    (byte >> 4) as i64 * 10 + (byte & 0xF) as i64
}

fn to_bcd(value: i64) -> u8 {
    (value / 10 * 16 + value % 10) as u8
}

/// Of a day counted from 1970-01-01, a Thursday; 0 is a Sunday.
fn weekday(days: i64) -> u8 {
    (days + 4).rem_euclid(7) as u8
}

// Howard Hinnant's days_from_civil and civil_from_days, counted from 1970-01-01.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 { shifted + 3 } else { shifted - 9 };
    (year_of_era + era * 400 + (month <= 2) as i64, month, day)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// 2026-12-27 13:50:35, a Sunday.
    const NOW: u64 = 1_798_379_435_000;
    const SHOWN: [u8; 8] = [0x35, 0x50, 0x93, 0x27, 0, 0x12, 0x26, 1];

    /// One whose clock is as no console leaves it.
    pub fn odd() -> Clock {
        let mut clock = told();
        clock.kept.time = i64::MIN;
        clock
    }

    fn told() -> Clock {
        let mut clock = Clock::default();
        assert!(!clock.catch_up(NOW, 1000));
        clock
    }

    fn write(clock: &mut Clock, block: u8, bytes: [u8; 8]) -> u8 {
        clock.answer(&[&[8, block], &bytes[..]].concat()).unwrap()[0]
    }

    fn read(clock: &mut Clock, block: u8) -> [u8; 8] {
        let answer = clock.answer(&[7, block]).unwrap();
        assert_eq!(answer.len(), 9);
        *answer.first_chunk().unwrap()
    }

    /// Sets it as libdragon does.
    fn set(clock: &mut Clock, time: [u8; 8]) {
        assert_eq!(write(clock, 0, [0, 4, 0, 0, 0, 0, 0, 0]), 0x80);
        assert_eq!(write(clock, 2, time), 0x80);
        assert_eq!(write(clock, 0, [3, 0, 0, 0, 0, 0, 0, 0]), 0);
    }

    #[test]
    fn shows_the_hosts_time() {
        let mut clock = told();
        assert_eq!(clock.answer(&[6]), Some(vec![0, 0x10, 0]));
        assert_eq!(clock.answer(&[0]), None);
        // Only two bits of a block's number count.
        assert_eq!([read(&mut clock, 2), read(&mut clock, 6)], [SHOWN; 2]);
        assert_eq!(read(&mut clock, 0), [3, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!([read(&mut clock, 1), read(&mut clock, 3)], [[0; 8]; 2]);
        assert_eq!(clock.file(), None);
        for speed in 1..=8 {
            clock.run(CLOCK * speed as u64, speed);
        }
        assert_eq!(read(&mut clock, 2)[..2], [0x43, 0x50]);
    }

    #[test]
    fn follows_the_host_when_it_is_far_off() {
        let mut clock = told();
        assert!(!clock.catch_up(NOW + 999, 1000));
        assert!(!clock.catch_up(NOW - AHEAD_MS, 1000));
        assert_eq!(read(&mut clock, 2), SHOWN);
        assert!(clock.catch_up(NOW + 1000, 1000));
        assert_eq!(read(&mut clock, 2)[0], 0x36);
        assert!(clock.catch_up(NOW - 3_600_000, 1000));
        assert_eq!(read(&mut clock, 2)[..3], [0x35, 0x50, 0x92]);
        assert_eq!(clock.generation(), 0);
    }

    #[test]
    fn a_time_set_goes_on_from_there() {
        let mut clock = told();
        // Protected, as it is when nobody changes it.
        write(&mut clock, 2, [0; 8]);
        write(&mut clock, 1, [1; 8]);
        assert_eq!((read(&mut clock, 2), clock.generation()), (SHOWN, 0));
        // 2000-02-29, a Tuesday, a second before midnight.
        let eve = [0x59, 0x59, 0xA3, 0x29, 2, 2, 0, 1];
        set(&mut clock, eve);
        assert_eq!(read(&mut clock, 2), eve);
        let set_once = clock.generation();
        assert_ne!(set_once, 0);
        clock.run(CLOCK, 1);
        assert_eq!(read(&mut clock, 2), [0, 0, 0x80, 1, 3, 3, 0, 1]);
        // Off for a day, with the battery alone.
        let file = clock.file().unwrap();
        let mut later = Clock::default();
        later.load(&file);
        later.catch_up(NOW + DAY_MS as u64, 1000);
        assert_eq!(read(&mut later, 2), [0x59, 0x59, 0xA3, 1, 3, 3, 0, 1]);
        assert_eq!((later.file(), clock.generation()), (Some(file), set_once));
    }

    #[test]
    fn stands_still_while_it_is_stopped() {
        let mut clock = told();
        for stop in [2, 4] {
            assert_eq!(write(&mut clock, 0, [0, stop, 9, 9, 0xFF, 0xFF, 9, 9]), 0x80);
            assert_eq!(read(&mut clock, 0), [0, stop, 0, 0, 0x7F, 0x3F, 0, 0]);
            clock.run(5 * CLOCK, 1);
            clock.catch_up(NOW + 60_000, 1000);
            assert_eq!((read(&mut clock, 2), clock.answer(&[6]).unwrap()[2]), (SHOWN, 0x80));
        }
        let mut other = told();
        other.load(&clock.file().unwrap());
        for clock in [&mut clock, &mut other] {
            write(clock, 1, *b"a memory");
            write(clock, 0, [3, 0, 0, 0, 0, 0, 0, 0]);
            assert_eq!((read(clock, 2), read(clock, 1)), (SHOWN, *b"a memory"));
            clock.run(CLOCK, 1);
            assert_eq!(read(clock, 2)[0], 0x36);
        }
    }

    #[test]
    fn its_weekday_is_what_it_was_set_to() {
        let mut clock = told();
        set(&mut clock, [0, 0, 0x80, 0x27, 5, 0x12, 0x26, 1]);
        clock.run(3 * 86_400 * CLOCK, 1);
        assert_eq!(read(&mut clock, 2)[3..5], [0x30, 1]);
    }

    #[test]
    fn takes_any_bytes_for_a_time() {
        let mut clock = told();
        for byte in 0..=255 {
            set(&mut clock, [byte; 8]);
            let shown = read(&mut clock, 2);
            assert!(shown.iter().all(|byte| byte & 0xF < 10), "{shown:x?}");
        }
        clock.load(&[0xFF; LENGTH]);
        read(&mut clock, 2);
        clock.catch_up(u64::MAX, 0);
        clock.run(CLOCK, 1);
        write(&mut clock, 0, [0; 8]);
        read(&mut clock, 2);
        assert!(clock.sane());
        for time in [i64::MIN, i64::MAX] {
            clock.kept.time = time;
            assert!(!clock.sane());
        }
    }

    #[test]
    fn dates_agree_both_ways() {
        // 1900-01-01, a Monday, to 2099-12-31, a Thursday.
        let (first, last) = (days_from_civil(1900, 1, 1), days_from_civil(2099, 12, 31));
        assert_eq!((weekday(first), weekday(last), last - first), (1, 4, 73_048));
        for days in first..=last {
            let (year, month, day) = civil_from_days(days);
            assert_eq!(days_from_civil(year, month, day), days);
        }
    }
}
