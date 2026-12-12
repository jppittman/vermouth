//! A machine-readable result for one run of one test file, for the CI gate.
//!
//! The pass/fail verdict libtest sees is too coarse to gate on: a file that
//! already fails can gain a new failing check, or go from failing to
//! crashing. A [`Record`] keeps the state, the counts and the set of failing
//! check sites (`font.c:1234`), so the gate can compare runs site by site.

use std::collections::{BTreeMap, BTreeSet};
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
    /// From the summary line; 0 when there is none.
    pub executed: u32,
    pub todo: u32,
    pub skipped: u32,
    pub failures: u32,
    /// `file:line` of every failing check (including todo_wine checks that
    /// unexpectedly passed, and child processes that failed or crashed),
    /// with how many times it failed.
    pub fail_sites: BTreeMap<String, u32>,
    /// `file:line` of every `skip()`.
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
        let s = summary.unwrap_or_default();
        let mut fail_sites = BTreeMap::new();
        let mut skip_sites = BTreeSet::new();
        for line in output.lines() {
            match classify(line) {
                Some((site, Kind::Fail)) => *fail_sites.entry(site).or_insert(0) += 1,
                Some((site, Kind::Skip)) => {
                    skip_sites.insert(site);
                }
                None => {}
            }
        }
        Record {
            trial,
            state,
            executed: s.executed,
            todo: s.todo,
            skipped: s.skipped,
            failures: s.failures,
            fail_sites,
            skip_sites,
            duration_ms: duration.as_millis() as u64,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Fail,
    Skip,
}

/// Reads one line as `wine/test.h` prints a located message,
/// `file.c:123: <message>` (`winetest_print_location`), and says whether
/// it reports a failure or a skip. Context pushed with
/// `winetest_push_context` comes after the message type, so it does not
/// disturb the location.
pub fn classify(line: &str) -> Option<(String, Kind)> {
    let line = line.strip_suffix('\r').unwrap_or(line);
    if let Some(m) = mismatch(line) {
        return Some((m, Kind::Fail));
    }
    let (file, rest) = line.split_once(':')?;
    let is_source = [".c", ".h", ".cpp"].iter().any(|ext| file.ends_with(ext))
        && !file.is_empty()
        && file
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b));
    if !is_source {
        return None;
    }
    let (num, msg) = rest.split_once(": ")?;
    if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let kind = if msg.starts_with("Test failed: ")
        || msg.starts_with("Test succeeded inside todo block: ")
        || (msg.starts_with("unhandled exception ") && msg.contains(" in child process "))
        || msg.trim_end().ends_with(" failures in child process")
    {
        Kind::Fail
    } else if msg.starts_with("Tests skipped: ") {
        Kind::Skip
    } else {
        return None;
    };
    Some((format!("{file}:{num}"), kind))
}

/// A Rust module's check mode (`VERMOUTH_CHECK=1`) reporting that its
/// result differs from the C code's:
/// `0124:err:vermouth:check_report dib mismatch: solid_rects, 8`.
/// The site is `vermouth:<module> mismatch: <what>`, without the pid and
/// the reporting function, which say nothing about what differed.
pub fn mismatch(line: &str) -> Option<String> {
    let at = line.find("err:vermouth:")?;
    let rest = &line[at + "err:vermouth:".len()..];
    let (_function, what) = rest.split_once(' ')?;
    what.contains(" mismatch: ")
        .then(|| format!("vermouth:{}", what.trim_end()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUT: &str = "font.c:10: Test failed: got 1\n\
        font.c:20: Test succeeded inside todo block: ctx: ok\n\
        font.c:50: unhandled exception c0000005 in child process 0abc\n\
        font.c:60: 2 failures in child process\n\
        font.c:70: Test succeeded inside flaky todo block: fine\n\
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
            r.fail_sites
                .iter()
                .map(|(s, n)| (s.as_str(), *n))
                .collect::<Vec<_>>(),
            [
                ("font.c:10", 2),
                ("font.c:20", 1),
                ("font.c:50", 1),
                ("font.c:60", 1)
            ]
        );
        assert_eq!(r.failures, 3);
        assert_eq!(r.skip_sites.len(), 1);
        assert_eq!((r.executed, r.todo, r.skipped), (9, 1, 1));
    }

    #[test]
    fn check_mode_mismatch_is_a_failing_site() {
        let out = "0124:err:vermouth:check_report dib mismatch: solid_rects, 8\n\
            0124:err:vermouth:check_report dib mismatch: solid_rects, 8\n\
            0124:err:vermouth:init something else entirely\n\
            0100:font: 9 tests executed (0 marked as todo, 0 as flaky, 0 failures), 0 skipped.\n";
        let r = Record::new("t".into(), "font", Exit::Code(0), out, Duration::ZERO);
        assert_eq!(r.state, State::Pass);
        assert_eq!(
            r.fail_sites.into_iter().collect::<Vec<_>>(),
            [("vermouth:dib mismatch: solid_rects, 8".to_string(), 2)]
        );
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
