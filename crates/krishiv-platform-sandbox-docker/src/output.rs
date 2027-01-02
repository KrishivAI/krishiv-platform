// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a sandbox printed, read from the engine's log of its container.
//!
//! The engine gives a log from a second on, as a row of entries that each have a time, and keeps its newest part
//! only. So a place is a second and how many entries since then were read; a digest of them shows whether the engine
//! still has them all. The agent's first note holds a mark that was made for this container and that nothing in the
//! sandbox knows, so a log that begins with another line has lost its oldest part before the first read. The note itself
//! is not output. An entry is a line, or a part of one longer than 16 KiB. All parts of a line have the time of
//! the first, so a place starts no later than a line whose end was not read yet.
//!
//! Entries with the same time and the same bytes cannot be told apart: when the engine drops one of those and adds
//! another, the loss does not show.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::ControlFlow;

use jiff::Timestamp;
use krishiv_platform_sandbox_backend::{
    OutputLine, OutputPiece, OutputPlace, Pieces, SandboxError,
};
use krishiv_sandbox_protocol::start_note;

use crate::engine::{Engine, EngineError};

/// How many seconds before the newest entry a place starts, at least. The engine takes standard output and standard error in
/// two rows, so an entry can come after one that is a little younger.
const SLACK: i64 = 1;

/// How far a log was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Place {
    /// The second it is read from.
    since: i64,
    /// The entries from there on that were read.
    seen: u64,
    /// The time of the newest of them.
    last: Timestamp,
    /// The sum of their hashes.
    digest: u64,
}

impl Place {
    fn write(&self) -> OutputPlace {
        let last = self.last.as_nanosecond();
        OutputPlace(format!(
            "{}:{}:{last}:{:x}",
            self.since, self.seen, self.digest
        ))
    }

    fn read(place: &OutputPlace) -> Option<Self> {
        let mut parts = place.0.split(':');
        let since = parts.next()?.parse().ok()?;
        let seen = parts.next()?.parse().ok()?;
        let last = Timestamp::from_nanosecond(parts.next()?.parse().ok()?).ok()?;
        let digest = u64::from_str_radix(parts.next()?, 16).ok()?;
        parts.next().is_none().then_some(Self {
            since,
            seen,
            last,
            digest,
        })
    }
}

/// What a read does with the entries it had before.
#[derive(Debug, Clone, Copy)]
enum Skip {
    /// It counts them.
    Count(Place),
    /// The engine dropped some of them, so it goes by their time.
    UpTo(Place),
    /// There are none.
    Nothing,
}

/// Entries that were read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Tally {
    count: u64,
    digest: u64,
}

impl Tally {
    fn add(&mut self, other: Self) {
        self.count += other.count;
        self.digest = self.digest.wrapping_add(other.digest);
    }

    fn of(entry: &[u8]) -> Self {
        Self {
            count: 1,
            digest: hash(entry),
        }
    }
}

/// FNV-1a. A place outlives the process, so its hash must be the same in every build.
fn hash(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// One pass over the log.
struct Pass {
    skip: Skip,
    /// The agent's first note; `None` for a container without a mark.
    first: Option<Vec<u8>>,
    since: i64,
    /// The entries read from `since` on, by their second.
    seconds: BTreeMap<i64, Tally>,
    all: Tally,
    /// The time of the newest entry.
    last: Option<Timestamp>,
    /// The times of the lines whose end was not read yet: one of each stream at most.
    open: BTreeSet<Timestamp>,
    pieces: Pieces,
    /// Why it ended before the log did.
    stopped: Option<Stop>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    /// The answer is full.
    Full,
    /// The entries are not those of the place.
    Moved,
    /// An entry without a time.
    Unreadable,
}

impl Pass {
    fn new(skip: Skip, mark: Option<&str>) -> Self {
        let mut pieces = Pieces::default();
        let since = match skip {
            Skip::Count(place) => place.since,
            Skip::UpTo(place) => {
                pieces.lose();
                place.since
            }
            Skip::Nothing => 0,
        };
        Self {
            skip,
            first: mark.map(|mark| format!("{}\n", start_note(mark)).into_bytes()),
            since,
            seconds: BTreeMap::new(),
            all: Tally::default(),
            last: None,
            open: BTreeSet::new(),
            pieces,
            stopped: None,
        }
    }

    /// The place after the entries read so far.
    fn place(&self) -> Option<Place> {
        let last = self.last?;
        let mut since = last.as_second() - SLACK;
        if let Some(open) = self.open.first() {
            since = since.min(open.as_second());
        }
        let since = self.since.max(since);
        let mut read = Tally::default();
        for (_, second) in self.seconds.range(since..) {
            read.add(*second);
        }
        Some(Place {
            since,
            seen: read.count,
            last,
            digest: read.digest,
        })
    }

    fn written(&self) -> OutputPlace {
        let place = self.place();
        place.map_or_else(|| OutputPlace(String::new()), |place| place.write())
    }

    fn entry(&mut self, entry: &[u8]) -> ControlFlow<()> {
        let Some((at, text)) = timed(entry) else {
            return self.stop(Stop::Unreadable);
        };
        // The engine may give older entries too, once one of `since` came.
        if at.as_second() < self.since {
            return ControlFlow::Continue(());
        }
        let new = match self.skip {
            Skip::Count(place) => self.all.count >= place.seen,
            Skip::UpTo(place) => at > place.last,
            Skip::Nothing => true,
        };
        let note = self.first.as_deref() == Some(text);
        if matches!(self.skip, Skip::Nothing) && self.last.is_none() && !note {
            self.pieces.lose();
        }
        // The end of a line whose parts came before has nothing of its own.
        if new && !note && !text.is_empty() {
            let line = OutputLine {
                at: Some(at),
                text: text.strip_suffix(b"\n").unwrap_or(text).to_vec(),
            };
            let mut pieces = std::mem::take(&mut self.pieces);
            let taken = pieces.push(line, || self.written());
            self.pieces = pieces;
            if !taken {
                return self.stop(Stop::Full);
            }
        }
        let read = Tally::of(entry);
        self.seconds.entry(at.as_second()).or_default().add(read);
        self.all.add(read);
        self.last = self.last.max(Some(at));
        if text.ends_with(b"\n") {
            self.open.remove(&at);
        } else {
            self.open.insert(at);
        }
        if let Skip::Count(place) = self.skip
            && self.all.count == place.seen
            && self.all.digest != place.digest
        {
            return self.stop(Stop::Moved);
        }
        ControlFlow::Continue(())
    }

    fn stop(&mut self, why: Stop) -> ControlFlow<()> {
        self.stopped = Some(why);
        ControlFlow::Break(())
    }

    /// The log ended, or [`Self::entry`] stopped it.
    fn finish(mut self) -> Result<(Vec<OutputPiece>, bool), Stop> {
        if let Skip::Count(place) = self.skip
            && self.stopped.is_none()
            && self.all.count < place.seen
        {
            self.stopped = Some(Stop::Moved);
        }
        if let Some(why @ (Stop::Moved | Stop::Unreadable)) = self.stopped {
            return Err(why);
        }
        let all = self.stopped.is_none();
        if self.last.is_none() {
            // Nothing is there, so there is no place to go on from either.
            return Ok((Vec::new(), all));
        }
        let pieces = std::mem::take(&mut self.pieces);
        Ok((pieces.finish(|| self.written()), all))
    }
}

/// An entry's time and text.
fn timed(entry: &[u8]) -> Option<(Timestamp, &[u8])> {
    let space = entry.iter().position(|byte| *byte == b' ')?;
    let at = str::from_utf8(&entry[..space]).ok()?.parse().ok()?;
    Some((at, &entry[space + 1..]))
}

/// The output of the container `name`, whose agent begins with the note of `mark`, after `from`, and whether that is all there is now.
pub(crate) async fn read<E: Engine>(
    engine: &E,
    name: &str,
    mark: Option<&str>,
    from: Option<&OutputPlace>,
) -> Result<(Vec<OutputPiece>, bool), SandboxError> {
    let skip = match from {
        None => Skip::Nothing,
        Some(place) => Skip::Count(
            Place::read(place)
                .ok_or_else(|| crate::invalid("the place in the output is not this backend's"))?,
        ),
    };
    let got = match (pass(engine, name, mark, skip).await?, skip) {
        (Err(Stop::Moved), Skip::Count(place)) => {
            pass(engine, name, mark, Skip::UpTo(place)).await?
        }
        (got, _) => got,
    };
    got.map_err(|_| crate::unavailable("the engine's log has an entry without a time"))
}

async fn pass<E: Engine>(
    engine: &E,
    name: &str,
    mark: Option<&str>,
    skip: Skip,
) -> Result<Result<(Vec<OutputPiece>, bool), Stop>, SandboxError> {
    let mut pass = Pass::new(skip, mark);
    // The engine's API takes 32 bits.
    let since = i32::try_from(pass.since).unwrap_or(i32::MAX);
    engine
        .log(name, since, &mut |entry| pass.entry(entry))
        .await
        .map_err(|e| match e {
            EngineError::NotFound(_) => SandboxError::NotFound,
            e => crate::engine_error(&e),
        })?;
    Ok(pass.finish())
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "tests")]

    use krishiv_platform_sandbox_backend::{OUTPUT_PIECES, PIECE_LINES};

    use super::*;

    /// An entry printed `ms` milliseconds after a fixed time.
    fn entry(ms: i64, text: &str) -> Vec<u8> {
        let at = Timestamp::from_millisecond(1_800_000_000_000 + ms).unwrap();
        format!("{at:.9} {text}").into_bytes()
    }

    /// One read of a log, as the engine gives it.
    fn read(log: &[Vec<u8>], skip: Skip) -> Result<(Vec<OutputPiece>, bool), Stop> {
        let mut pass = Pass::new(skip, Some("m1"));
        for entry in log {
            if pass.entry(entry).is_break() {
                break;
            }
        }
        pass.finish()
    }

    fn texts(pieces: &[OutputPiece]) -> Vec<String> {
        let lines = pieces.iter().flat_map(|piece| &piece.lines);
        lines
            .map(|line| String::from_utf8(line.text.clone()).unwrap())
            .collect()
    }

    fn end(pieces: &[OutputPiece]) -> Place {
        Place::read(&pieces.last().unwrap().next).unwrap()
    }

    fn after(pieces: &[OutputPiece]) -> Skip {
        Skip::Count(end(pieces))
    }

    #[test]
    fn a_place_is_read_back() {
        let place = Place {
            since: 5,
            seen: 7,
            last: Timestamp::from_nanosecond(6_000_000_001).unwrap(),
            digest: u64::MAX,
        };
        assert_eq!(Place::read(&place.write()), Some(place));
        for wrong in ["", "1:2:3", "1:2:3:4:5", "1:-2:3:4", "x:1:2:3", "1:2:3:x"] {
            assert_eq!(Place::read(&OutputPlace(wrong.to_owned())), None, "{wrong}");
        }
    }

    #[test]
    fn a_read_goes_on_where_the_last_one_ended() {
        // The third entry is a little older than the second: the other stream's.
        let mut log = vec![
            entry(0, "a\n"),
            entry(2_100, "b\n"),
            entry(1_990, "c\n"),
            entry(2_100, "d\n"),
        ];
        let (first, all) = read(&log, Skip::Nothing).unwrap();
        assert!(all);
        assert_eq!(texts(&first), ["a", "b", "c", "d"]);
        assert_eq!(first[0].lines[0].at, timed(&log[0]).map(|(at, _)| at));

        let (none, all) = read(&log, after(&first)).unwrap();
        assert!(all && none.is_empty());

        log.extend([entry(2_100, "e\n"), entry(9_000, "f\n")]);
        let (second, _) = read(&log, after(&first)).unwrap();
        assert_eq!(texts(&second), ["e", "f"]);
        assert!(!second[0].lost);

        log.push(entry(9_000, "g\n"));
        let (third, _) = read(&log, after(&second)).unwrap();
        assert_eq!(texts(&third), ["g"]);
    }

    #[test]
    fn every_place_of_a_long_log_leads_on() {
        let count = PIECE_LINES * OUTPUT_PIECES + 5;
        let log: Vec<_> = (0..count)
            .map(|n| entry(i64::try_from(n / 7).unwrap(), &format!("{n}\n")))
            .collect();
        let (first, all) = read(&log, Skip::Nothing).unwrap();
        assert!(!all);
        assert_eq!(first.len(), OUTPUT_PIECES);
        let (rest, all) = read(&log, after(&first)).unwrap();
        assert!(all);
        assert_eq!(texts(&rest).len(), 5);
        // A place in the middle leads on too.
        let (again, _) = read(&log, after(&first[..1])).unwrap();
        assert_eq!(texts(&again)[0], PIECE_LINES.to_string());
    }

    #[test]
    fn dropped_entries_show_as_a_loss() {
        let log: Vec<_> = (0..6).map(|n| entry(n * 100, &format!("{n}\n"))).collect();
        let (first, _) = read(&log[..4], Skip::Nothing).unwrap();
        let place = end(&first);
        // One of the counted entries is gone; or all, with as many new ones in their place.
        let later: Vec<_> = (6..12).map(|n| entry(n * 100, &format!("{n}\n"))).collect();
        for left in [&log[1..], &log[4..], &later[..]] {
            assert_eq!(read(left, Skip::Count(place)), Err(Stop::Moved));
        }
        let (rest, _) = read(&log[1..], Skip::UpTo(place)).unwrap();
        assert_eq!(texts(&rest), ["4", "5"]);
        assert!(rest[0].lost);
        let (on, _) = read(&log[1..], after(&rest)).unwrap();
        assert!(on.is_empty());
    }

    #[test]
    fn a_long_lines_parts_are_lines_and_its_bare_end_is_none() {
        let log = [
            entry(0, "part"),
            entry(0, ""),
            entry(1, "\n"),
            entry(2, "x y\n"),
        ];
        let (got, _) = read(&log, Skip::Nothing).unwrap();
        assert_eq!(texts(&got), ["part", "", "x y"]);
        let (none, _) = read(&log, after(&got)).unwrap();
        assert!(none.is_empty());
    }

    #[test]
    fn the_rest_of_a_long_line_is_read_however_late_it_comes() {
        // The parts of a line all have the time of the first one.
        let mut log = vec![entry(0, "part 1"), entry(9_000, "other\n")];
        let (first, _) = read(&log, Skip::Nothing).unwrap();
        assert_eq!(texts(&first), ["part 1", "other"]);
        log.push(entry(0, "part 2"));
        let (second, _) = read(&log, after(&first)).unwrap();
        assert_eq!(texts(&second), ["part 2"]);
        log.extend([entry(20_000, "more\n"), entry(0, "part 3\n")]);
        let (third, _) = read(&log, after(&second)).unwrap();
        assert_eq!(texts(&third), ["more", "part 3"]);
        assert!(!second[0].lost && !third[0].lost);
        // The line has ended, so the place no longer waits for it.
        let newest = timed(&log[3]).unwrap().0;
        assert_eq!(end(&third).since, newest.as_second() - SLACK);
        let (none, all) = read(&log, after(&third)).unwrap();
        assert!(all && none.is_empty());
    }

    #[test]
    fn a_first_read_after_the_engine_dropped_entries_shows_the_loss() {
        let whole = [entry(0, "krishiv-sandboxd: started m1\n"), entry(1, "a\n")];
        let (got, _) = read(&whole, Skip::Nothing).unwrap();
        assert_eq!(texts(&got), ["a"]);
        assert!(got.iter().all(|piece| !piece.lost));
        // Nothing but the note yet: no line, no loss, and the next read begins again.
        assert_eq!(read(&whole[..1], Skip::Nothing), Ok((Vec::new(), true)));
        // A task can print what looks like a note, but not this one.
        for forged in [
            "krishiv-sandboxd: ready\n",
            "krishiv-sandboxd: started m2\n",
        ] {
            let (got, _) = read(&[entry(1, forged)], Skip::Nothing).unwrap();
            assert!(got[0].lost, "{forged}");
        }
        let (got, _) = read(&whole[1..], Skip::Nothing).unwrap();
        assert_eq!(texts(&got), ["a"]);
        assert!(got[0].lost);
        // It is said once.
        let (rest, _) = read(&[entry(1, "a\n"), entry(2, "b\n")], after(&got)).unwrap();
        assert_eq!(texts(&rest), ["b"]);
        assert!(!rest[0].lost);
        assert_eq!(read(&[], Skip::Nothing), Ok((Vec::new(), true)));
    }

    #[test]
    fn a_part_dropped_among_parts_of_the_same_time_shows_as_a_loss() {
        let part = |n: u8| entry(0, &format!("part {n}"));
        let (first, _) = read(&[part(1), part(2)], Skip::Nothing).unwrap();
        let place = end(&first);
        let log = [part(2), part(3)];
        assert_eq!(read(&log, Skip::Count(place)), Err(Stop::Moved));
        // No later time tells that the third is new, but the loss is said, once, and the reading goes on.
        let (lost, all) = read(&log, Skip::UpTo(place)).unwrap();
        assert!(all && lost.len() == 1 && lost[0].lost && lost[0].lines.is_empty());
        let (none, _) = read(&log, after(&lost)).unwrap();
        assert!(none.is_empty());
        let log = [part(2), part(3), entry(0, "part 4\n")];
        let (on, _) = read(&log, after(&lost)).unwrap();
        assert_eq!(texts(&on), ["part 4"]);
    }

    #[test]
    fn an_empty_log_after_a_place_gives_nothing() {
        let (first, _) = read(&[entry(0, "a\n")], Skip::Nothing).unwrap();
        let place = end(&first);
        assert_eq!(read(&[], Skip::Count(place)), Err(Stop::Moved));
        assert_eq!(read(&[], Skip::UpTo(place)), Ok((Vec::new(), true)));
    }

    #[test]
    fn older_entries_than_asked_for_are_not_counted() {
        let log = [entry(0, "a\n"), entry(5_000, "b\n")];
        let (first, _) = read(&log, Skip::Nothing).unwrap();
        // The engine gives them behind the first entry of the second it was asked for.
        let log = [entry(5_000, "b\n"), entry(0, "a\n"), entry(5_001, "c\n")];
        let (rest, _) = read(&log, after(&first)).unwrap();
        assert_eq!(texts(&rest), ["c"]);
    }

    #[test]
    fn an_entry_without_a_time_is_an_error() {
        let log = [b"no time\n".to_vec()];
        assert_eq!(read(&log, Skip::Nothing), Err(Stop::Unreadable));
    }
}
