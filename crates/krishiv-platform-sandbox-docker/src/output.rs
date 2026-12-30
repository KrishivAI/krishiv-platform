// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a sandbox printed, read from the engine's log of its container.
//!
//! The engine gives a log from a second on, as a row of entries that each have a time, and keeps its newest part
//! only. So a place is a second and how many entries since then were read; the time of the last of them shows
//! whether the engine still has them all. An entry is a line, or a part of one longer than 16 KiB.

use std::collections::BTreeMap;
use std::ops::ControlFlow;

use jiff::Timestamp;
use krishiv_platform_sandbox_backend::{
    OutputLine, OutputPiece, OutputPlace, Pieces, SandboxError,
};

use crate::engine::{Engine, EngineError};

/// How many seconds before the last entry a place starts. The engine takes standard output and standard error in
/// two rows, so an entry can come after one that is a little younger.
const SLACK: i64 = 1;

/// How far a log was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Place {
    /// The second it is read from.
    since: i64,
    /// The entries from there on that were read.
    seen: u64,
    /// The time of the last of them.
    last: Timestamp,
}

impl Place {
    fn write(&self) -> OutputPlace {
        let last = self.last.as_nanosecond();
        OutputPlace(format!("{}:{}:{last}", self.since, self.seen))
    }

    fn read(place: &OutputPlace) -> Option<Self> {
        let mut parts = place.0.split(':');
        let since = parts.next()?.parse().ok()?;
        let seen = parts.next()?.parse().ok()?;
        let last = Timestamp::from_nanosecond(parts.next()?.parse().ok()?).ok()?;
        parts.next().is_none().then_some(Self { since, seen, last })
    }
}

/// What a read does with the entries it had before.
#[derive(Debug, Clone, Copy)]
enum Skip {
    /// It counts them.
    Count(Place),
    /// The engine dropped some of them, so it goes by their time.
    UpTo(Timestamp),
    /// There are none.
    Nothing,
}

/// One pass over the log.
struct Pass {
    skip: Skip,
    since: i64,
    /// The entries read from `since` on, by their second.
    seconds: BTreeMap<i64, u64>,
    count: u64,
    last: Option<Timestamp>,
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
    fn new(skip: Skip) -> Self {
        let mut pieces = Pieces::default();
        let since = match skip {
            Skip::Count(place) => place.since,
            Skip::UpTo(last) => {
                pieces.lose();
                last.as_second()
            }
            Skip::Nothing => 0,
        };
        Self {
            skip,
            since,
            seconds: BTreeMap::new(),
            count: 0,
            last: None,
            pieces,
            stopped: None,
        }
    }

    /// The place after the entries read so far.
    fn place(&self) -> Option<Place> {
        let last = self.last?;
        let since = self.since.max(last.as_second() - SLACK);
        Some(Place {
            since,
            seen: self.seconds.range(since..).map(|(_, count)| count).sum(),
            last,
        })
    }

    fn entry(&mut self, entry: &[u8]) -> ControlFlow<()> {
        let Some((at, text)) = timed(entry) else {
            return self.stop(Stop::Unreadable);
        };
        let new = match self.skip {
            Skip::Count(place) if self.count < place.seen => {
                if self.count + 1 == place.seen && at != place.last {
                    return self.stop(Stop::Moved);
                }
                false
            }
            Skip::UpTo(last) => at > last,
            Skip::Count(_) | Skip::Nothing => true,
        };
        // The end of a line whose parts came before has nothing of its own.
        if new && !text.is_empty() {
            let line = OutputLine {
                at: Some(at),
                text: text.strip_suffix(b"\n").unwrap_or(text).to_vec(),
            };
            let before = self.place();
            let before =
                || before.map_or_else(|| OutputPlace(String::new()), |place| place.write());
            if !self.pieces.push(line, before) {
                return self.stop(Stop::Full);
            }
        }
        *self.seconds.entry(at.as_second()).or_default() += 1;
        self.count += 1;
        self.last = Some(at);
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
            && self.count < place.seen
        {
            self.stopped = Some(Stop::Moved);
        }
        if let Some(why @ (Stop::Moved | Stop::Unreadable)) = self.stopped {
            return Err(why);
        }
        let place = self.place();
        let pieces = self
            .pieces
            .finish(|| place.map_or_else(|| OutputPlace(String::new()), |place| place.write()));
        Ok((pieces, self.stopped.is_none()))
    }
}

/// An entry's time and text.
fn timed(entry: &[u8]) -> Option<(Timestamp, &[u8])> {
    let space = entry.iter().position(|byte| *byte == b' ')?;
    let at = str::from_utf8(&entry[..space]).ok()?.parse().ok()?;
    Some((at, &entry[space + 1..]))
}

/// The output of the container `name` after `from`, and whether that is all there is now.
pub(crate) async fn read<E: Engine>(
    engine: &E,
    name: &str,
    from: Option<&OutputPlace>,
) -> Result<(Vec<OutputPiece>, bool), SandboxError> {
    let skip = match from {
        None => Skip::Nothing,
        Some(place) => Skip::Count(
            Place::read(place)
                .ok_or_else(|| crate::invalid("the place in the output is not this backend's"))?,
        ),
    };
    let got = match (pass(engine, name, skip).await?, skip) {
        (Err(Stop::Moved), Skip::Count(place)) => {
            pass(engine, name, Skip::UpTo(place.last)).await?
        }
        (got, _) => got,
    };
    got.map_err(|_| crate::unavailable("the engine's log has an entry without a time"))
}

async fn pass<E: Engine>(
    engine: &E,
    name: &str,
    skip: Skip,
) -> Result<Result<(Vec<OutputPiece>, bool), Stop>, SandboxError> {
    let mut pass = Pass::new(skip);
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
        let mut pass = Pass::new(skip);
        for entry in log {
            if timed(entry).is_some_and(|(at, _)| at.as_second() < pass.since) {
                continue;
            }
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
        };
        assert_eq!(Place::read(&place.write()), Some(place));
        for wrong in ["", "1:2", "1:2:3:4", "1:-2:3", "x:1:2"] {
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
        let (rest, _) = read(&log[1..], Skip::UpTo(place.last)).unwrap();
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
    fn an_entry_without_a_time_is_an_error() {
        let log = [b"no time\n".to_vec()];
        assert_eq!(read(&log, Skip::Nothing), Err(Stop::Unreadable));
    }
}
