//! A machine-readable result for one run of one test file, for the CI gate.
//!
//! The pass/fail verdict libtest sees is too coarse to gate on: a file that
//! already fails can gain a new failing check, or go from failing to
//! crashing. A [`Record`] keeps the state, the counts and the set of failing
//! check sites (`font.c:1234`), so the gate can compare runs site by site.

use std::collections::BTreeSet;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::run::Exit;
use crate::summary;

/// How a run ended, from best to worst. The order is what "worse" means.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    Pass,
    /// Finished with a summary line, but with failures or a disagreeing exit code.
    Fail,
    /// Did not finish: an unhandled exception, a signal, or no summary line.
    Crash,
    Timeout,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub trial: String,
    pub state: State,
    pub executed: u32,
    pub todo: u32,
    pub skipped: u32,
    /// `file:line` of every check that failed (including todo_wine checks
    /// that unexpectedly passed), deduplicated.
    pub fail_sites: BTreeSet<String>,
    /// `file:line` of every `skip()`, deduplicated.
    pub skip_sites: BTreeSet<String>,
    pub duration_ms: u64,
}

impl Record {
    pub fn new(trial: String, unit: &str, exit: Exit, output: &str, duration: Duration) -> Self {
        let summary = summary::find(output, unit);
        let crashed = output.lines().any(|l| summary::is_crash_line(l, unit));
        let state = match exit {
            Exit::TimedOut(_) => State::Timeout,
            Exit::Signal(_) => State::Crash,
            Exit::Code(_) if crashed => State::Crash,
            Exit::Code(code) => match summary {
                None => State::Crash,
                Some(s) if s.failures == 0 && code == 0 => State::Pass,
                Some(_) => State::Fail,
            },
        };
        let (executed, todo, skipped) =
            summary.map_or((0, 0, 0), |s| (s.executed, s.todo, s.skipped));
        Record {
            trial,
            state,
            executed,
            todo,
            skipped,
            fail_sites: sites(
                output,
                &[": Test failed: ", ": Test succeeded inside todo block: "],
            ),
            skip_sites: sites(output, &[": Tests skipped: "]),
            duration_ms: duration.as_millis() as u64,
        }
    }
}

/// `file:line` for every line containing one of `markers`, in the form
/// `wine/test.h` prints: `[pid:]file.c:123: Test failed: ...`.
pub fn sites(output: &str, markers: &[&str]) -> BTreeSet<String> {
    output
        .lines()
        .filter_map(|l| {
            let at = markers.iter().filter_map(|m| l.find(m)).min()?;
            site(&l[..at])
        })
        .collect()
}

fn site(prefix: &str) -> Option<String> {
    let prefix = prefix.trim();
    let (rest, line) = prefix.rsplit_once(':')?;
    if line.is_empty() || !line.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let file = rest
        .rsplit(|c: char| c == ':' || c.is_whitespace())
        .next()?;
    let is_source = [".c", ".h", ".cpp", ".idl"]
        .iter()
        .any(|ext| file.ends_with(ext));
    is_source.then(|| format!("{file}:{line}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUT: &str = "font.c:10: Test failed: got 1\n\
        0124:font.c:20: Test succeeded inside todo block: ok\n\
        font.c:10: Test failed: got 2\n\
        font.c:30: Tests skipped: no Arial\n\
        font.c:40: a trace that says: Test failed: but is not one\n\
        0100:font: 9 tests executed (1 marked as todo, 0 as flaky, 3 failures), 1 skipped.\n";

    #[test]
    fn fail_and_skip_sites() {
        let r = Record::new(
            "x::gdi32::font".into(),
            "font",
            Exit::Code(3),
            OUT,
            Duration::ZERO,
        );
        assert_eq!(r.state, State::Fail);
        assert_eq!(
            r.fail_sites.iter().map(String::as_str).collect::<Vec<_>>(),
            ["font.c:10", "font.c:20"]
        );
        assert_eq!(r.skip_sites.len(), 1);
        assert_eq!((r.executed, r.todo, r.skipped), (9, 1, 1));
    }

    #[test]
    fn states_order_and_classify() {
        assert!(
            State::Pass < State::Fail
                && State::Fail < State::Crash
                && State::Crash < State::Timeout
        );
        let pass =
            "0100:font: 9 tests executed (0 marked as todo, 0 as flaky, 0 failures), 0 skipped.\n";
        let rec = |exit, out| Record::new("t".into(), "font", exit, out, Duration::ZERO).state;
        assert_eq!(rec(Exit::Code(0), pass), State::Pass);
        assert_eq!(rec(Exit::Code(1), pass), State::Fail);
        assert_eq!(rec(Exit::Code(0), "no summary\n"), State::Crash);
        assert_eq!(rec(Exit::Signal(11), pass), State::Crash);
        assert_eq!(
            rec(Exit::TimedOut(Duration::from_secs(1)), pass),
            State::Timeout
        );
        let crash = format!("0100:font: unhandled exception c0000005 at 0000000000401000\n{pass}");
        assert_eq!(rec(Exit::Code(5), &crash), State::Crash);
    }
}
