//! Parsing of the line `wine/test.h` prints when a test file finishes:
//!
//! ```text
//! 0abc:atom: 1234 tests executed (5 marked as todo, 0 as flaky, 2 failures), 3 skipped.
//! 0abc:atom:1.234 1234 tests executed (5 marked as todo, 0 as flaky, 1 failure), 3 skipped.
//! ```
//!
//! The second form appears when `WINETEST_TIME=1`. The parser is strict: any
//! deviation from this shape is "no summary", which the runner treats as an
//! incomplete run rather than guessing at counts.

/// Counts from one summary line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Summary {
    pub pid: u32,
    pub executed: u32,
    /// Checks inside `todo_wine` blocks that failed, as expected.
    pub todo: u32,
    pub flaky: u32,
    /// Plain failures plus `todo_wine` checks that unexpectedly passed.
    pub failures: u32,
    pub skipped: u32,
}

/// Parses one line, which must be the summary for `test_name`.
pub fn parse_line(line: &str, test_name: &str) -> Option<Summary> {
    let line = line.strip_suffix('\r').unwrap_or(line);
    let (pid, rest) = line.split_once(':')?;
    if pid.len() < 4 || !pid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let pid = u32::from_str_radix(pid, 16).ok()?;
    let rest = rest.strip_prefix(test_name)?.strip_prefix(':')?;
    // Optional elapsed time ("1.234"), then exactly one space.
    let (elapsed, rest) = rest.split_once(' ')?;
    if !elapsed.is_empty() && !is_elapsed(elapsed) {
        return None;
    }
    let (executed, rest) = number(rest)?;
    let rest = rest.strip_prefix(" tests executed (")?;
    let (todo, rest) = number(rest)?;
    let rest = rest.strip_prefix(" marked as todo, ")?;
    let (flaky, rest) = number(rest)?;
    let rest = rest.strip_prefix(" as flaky, ")?;
    let (failures, rest) = number(rest)?;
    let noun = if failures == 1 {
        " failure), "
    } else {
        " failures), "
    };
    let rest = rest.strip_prefix(noun)?;
    let (skipped, rest) = number(rest)?;
    if rest != " skipped." {
        return None;
    }
    Some(Summary {
        pid,
        executed,
        todo,
        flaky,
        failures,
        skipped,
    })
}

/// Finds the summary of the test's own process: the last summary line for
/// `test_name`. Child processes a test spawns print their summaries first,
/// and the parent folds their failures into its own count.
pub fn find(output: &str, test_name: &str) -> Option<Summary> {
    output.lines().rev().find_map(|l| parse_line(l, test_name))
}

/// Whether `line` is `wine/test.h` reporting that `test_name` itself died
/// of an exception: `0abc:atom: unhandled exception c0000005 at 0000...`.
/// Look-alike text a test prints about exceptions it provokes is not.
pub fn is_crash_line(line: &str, test_name: &str) -> bool {
    let parse = || -> Option<()> {
        let (pid, rest) = line.split_once(':')?;
        if pid.len() < 4 || !pid.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let rest = rest.strip_prefix(test_name)?.strip_prefix(':')?;
        let (elapsed, rest) = rest.split_once(' ')?;
        if !elapsed.is_empty() && !is_elapsed(elapsed) {
            return None;
        }
        let code = rest
            .strip_prefix("unhandled exception ")?
            .split_once(" at ")?
            .0;
        (code.len() == 8 && code.bytes().all(|b| b.is_ascii_hexdigit())).then_some(())
    };
    parse().is_some()
}

fn number(s: &str) -> Option<(u32, &str)> {
    let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    if end == 0 || (end > 1 && s.starts_with('0')) {
        return None;
    }
    Some((s[..end].parse().ok()?, &s[end..]))
}

fn is_elapsed(s: &str) -> bool {
    let Some((whole, frac)) = s.split_once('.') else {
        return false;
    };
    !whole.is_empty()
        && whole.bytes().all(|b| b.is_ascii_digit())
        && frac.len() == 3
        && frac.bytes().all(|b| b.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain() {
        let s = parse_line(
            "0124:atom: 1234 tests executed (5 marked as todo, 0 as flaky, 2 failures), 3 skipped.",
            "atom",
        );
        assert_eq!(
            s,
            Some(Summary {
                pid: 0x124,
                executed: 1234,
                todo: 5,
                flaky: 0,
                failures: 2,
                skipped: 3
            })
        );
    }

    #[test]
    fn timed_and_singular() {
        let s = parse_line(
            "00ff:atom:12.345 7 tests executed (0 marked as todo, 1 as flaky, 1 failure), 0 skipped.\r",
            "atom",
        )
        .unwrap();
        assert_eq!((s.executed, s.flaky, s.failures), (7, 1, 1));
    }

    #[test]
    fn rejects_near_misses() {
        let name = "atom";
        for line in [
            // wrong test
            "0124:atomic: 1 tests executed (0 marked as todo, 0 as flaky, 0 failures), 0 skipped.",
            // grammar mismatch
            "0124:atom: 1 tests executed (0 marked as todo, 0 as flaky, 1 failures), 0 skipped.",
            "0124:atom: 1 tests executed (0 marked as todo, 0 as flaky, 0 failure), 0 skipped.",
            // trailing junk
            "0124:atom: 1 tests executed (0 marked as todo, 0 as flaky, 0 failures), 0 skipped. x",
            // missing pid, bad pid, short pid
            "atom: 1 tests executed (0 marked as todo, 0 as flaky, 0 failures), 0 skipped.",
            "zzzz:atom: 1 tests executed (0 marked as todo, 0 as flaky, 0 failures), 0 skipped.",
            "12:atom: 1 tests executed (0 marked as todo, 0 as flaky, 0 failures), 0 skipped.",
            // signs, leading zeros, overflow, double space, bad elapsed
            "0124:atom: -1 tests executed (0 marked as todo, 0 as flaky, 0 failures), 0 skipped.",
            "0124:atom: 01 tests executed (0 marked as todo, 0 as flaky, 0 failures), 0 skipped.",
            "0124:atom: 99999999999 tests executed (0 marked as todo, 0 as flaky, 0 failures), 0 skipped.",
            "0124:atom:  1 tests executed (0 marked as todo, 0 as flaky, 0 failures), 0 skipped.",
            "0124:atom:1.2 1 tests executed (0 marked as todo, 0 as flaky, 0 failures), 0 skipped.",
            // the "Silenced" line that precedes the summary
            "0124:atom: Silenced 3 todos, 1 skips and 0 traces.",
        ] {
            assert_eq!(parse_line(line, name), None, "{line}");
        }
    }

    #[test]
    fn crash_lines() {
        assert!(is_crash_line(
            "0100:atom: unhandled exception c0000005 at 00006FFFFFC81234",
            "atom"
        ));
        assert!(is_crash_line(
            "0100:atom:1.500 unhandled exception 80000003 at 0000000140001000",
            "atom"
        ));
        for line in [
            "0020 unhandled exception c0000005 at 000000014014CE1F rip 000000014014CE1F",
            "0100:other: unhandled exception c0000005 at 00006FFFFFC81234",
            "atom.c:12: unhandled exception c0000005 in child process 0104",
            "0100:atom: unhandled exception c05 at 1234",
        ] {
            assert!(!is_crash_line(line, "atom"), "{line}");
        }
    }

    #[test]
    fn last_summary_wins() {
        let out = "\
0200:atom: 3 tests executed (0 marked as todo, 0 as flaky, 1 failure), 0 skipped.
atom.c:10: 1 failures in child process
0100:atom: 9 tests executed (2 marked as todo, 0 as flaky, 2 failures), 1 skipped.
";
        let s = find(out, "atom").unwrap();
        assert_eq!((s.pid, s.failures, s.todo, s.skipped), (0x100, 2, 2, 1));
    }
}
