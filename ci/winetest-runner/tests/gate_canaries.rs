//! Canaries for the merge gate: pairs of fake builds (main and a PR) where
//! the right verdict is known, run through the gate from end to end. A
//! change to the gate that lets one of these through, or blocks a clean
//! one, fails here before it can weaken the real gate.
//!
//! This file is also the gate's specification for the next gate change: a
//! PR's gate must pass the *base commit's* copy of this file (pr.yml), so
//! cases here can be added by a PR but not dropped or loosened by the PR
//! they would catch. That is why the cases only go through
//! [`gate::local`] (two trees in, a verdict out) and the `wtgate` binary.
//!
//! Each fake build's `wine` reads `<tree>/behaviour`: one `unit mode` per
//! line. Modes: `pass`, `fail:<line>[xN][,...]` (failing checks in
//! `<unit>.c`, N times each), `bail` (passes after 2 checks instead of 9),
//! `skip:<line>`, `mismatch` (passes, but a Rust module's check mode
//! reports a difference from C), `childcrash:<line>` (fails at line 3 and a child crash at
//! `<line>`), `crash`, `every<k>:<r>` (fails at line 7 on run n of this build when
//! n % k == r, counting from 0: a flaky test with a known rate).
//!
//! Modes that depend on what else ran in the same prefix, as real test
//! files do: `after:<unit>` (fails at line 6 once `<unit>` has run in this
//! prefix), `cold` (fails at line 6 the first time it runs in a prefix),
//! `poison` (passes, and leaves state behind) with `ifpoison` (fails at
//! line 6 in a prefix where a `poison` file ran).
//!
//! Modes for runs that stop before the end of the file, and for what a
//! run that gets further finds there: `hang` (never ends: a timeout),
//! `failcrash:<line>` (a failing check at `<line>`, then a crash, so no
//! summary line), `todo:<n>` (passes, with n checks marked todo),
//! `reach:<n>:<line>` (passes, with n todo checks and a skip at `<line>`),
//! `finishevery<k>:<r>:<n>` (hangs, except on run number r mod k of this
//! build, which passes with n todo checks).

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use winetest_runner::gate;
use winetest_runner::record::Record;
use winetest_runner::{Config, discover};

const FAKE_WINE: &str = r#"#!/bin/sh
case "$1" in wineboot.exe) mkdir -p "$WINEPREFIX"; exit 0;; esac
UNIT="$2"
TREE=$(dirname "$0")
MODE=$(awk -v u="$UNIT" '$1 == u { print $2 }' "$TREE/behaviour")
summary() { [ "$1" = 1 ] && noun=failure || noun=failures
  echo "0abc:$UNIT: ${EXECUTED:-9} tests executed (${TODO:-0} marked as todo, 0 as flaky, $1 $noun), 0 skipped."; }
state() { echo "$UNIT.c:6: Test failed: state left in the prefix"; summary 1; exit 1; }
RAN="$WINEPREFIX/ran.$UNIT"; FIRST=1; [ -e "$RAN" ] && FIRST=0; : > "$RAN"
case "$MODE" in
  after:*) [ -e "$WINEPREFIX/ran.${MODE#after:}" ] && state; summary 0; exit 0;;
  cold) [ $FIRST = 1 ] && state; summary 0; exit 0;;
  poison) : > "$WINEPREFIX/poison"; summary 0; exit 0;;
  ifpoison) [ -e "$WINEPREFIX/poison" ] && state; summary 0; exit 0;;
  pass) summary 0; exit 0;;
  hang) exec sleep 600;;
  failcrash:*) echo "$UNIT.c:${MODE#failcrash:}: Test failed: before the crash"
    echo "0abc:$UNIT: unhandled exception c0000005 at 0000000000001234"; exit 5;;
  todo:*) TODO=${MODE#todo:}; summary 0; exit 0;;
  reach:*) spec=${MODE#reach:}; TODO=${spec%%:*}
    echo "$UNIT.c:${spec#*:}: Tests skipped: no device"; summary 0; exit 0;;
  finishevery*)
    spec=${MODE#finishevery}; k=${spec%%:*}; spec=${spec#*:}; r=${spec%%:*}; TODO=${spec#*:}
    n=$(cat "$TREE/n.$UNIT" 2>/dev/null || echo 0); echo $((n + 1)) > "$TREE/n.$UNIT"
    [ $((n % k)) = "$r" ] || exec sleep 600
    summary 0; exit 0;;
  mismatch) echo "0124:err:vermouth:check_report dib mismatch: solid_rects, 8"; summary 0; exit 0;;
  bail) EXECUTED=2; summary 0; exit 0;;
  skip:*) echo "$UNIT.c:${MODE#skip:}: Tests skipped: no device"; summary 0; exit 0;;
  childcrash:*) echo "$UNIT.c:3: Test failed: no"
    echo "$UNIT.c:${MODE#childcrash:}: unhandled exception c0000005 in child process 0104"; summary 2; exit 2;;
  crash) echo "0abc:$UNIT: unhandled exception c0000005 at 0000000000001234"; exit 5;;
  every*)
    spec=${MODE#every}; k=${spec%%:*}; r=${spec#*:}
    n=$(cat "$TREE/n.$UNIT" 2>/dev/null || echo 0); echo $((n + 1)) > "$TREE/n.$UNIT"
    if [ $((n % k)) = "$r" ]; then echo "$UNIT.c:7: Test failed: sometimes"; summary 1; exit 1; fi
    summary 0; exit 0;;
  fail:*)
    lines=$(echo "${MODE#fail:}" | tr ',' ' '); k=0
    for item in $lines; do
      l=${item%x*}; n=1; [ "$item" != "$l" ] && n=${item#*x}
      i=0; while [ $i -lt "$n" ]; do echo "$UNIT.c:$l: Test failed: row $i"; i=$((i + 1)); k=$((k + 1)); done
    done
    summary $k; exit $k;;
esac
exit 99
"#;

/// A fake built tree with test files `units`, each with a source file of
/// `src_lines` lines, behaving as `behaviour` says.
fn tree(root: &Path, name: &str, behaviour: &[(&str, &str)], src: &[(&str, &str)]) -> PathBuf {
    let tree = root.join(name);
    let tests = tree.join("dlls/fake/tests");
    fs::create_dir_all(tests.join("x86_64-windows")).unwrap();
    fs::create_dir_all(tree.join("server")).unwrap();
    fs::write(tests.join("x86_64-windows/fake_test.exe"), "").unwrap();
    let list: String = behaviour
        .iter()
        .map(|(u, _)| format!("    {{ \"{u}\", func_{u} }},\n"))
        .collect();
    fs::write(tests.join("testlist.c"), list).unwrap();
    let modes: String = behaviour
        .iter()
        .map(|(u, m)| format!("{u} {m}\n"))
        .collect();
    fs::write(tree.join("behaviour"), modes).unwrap();
    for (unit, text) in src {
        fs::write(tests.join(format!("{unit}.c")), text).unwrap();
    }
    for (path, body) in [
        ("wine", FAKE_WINE),
        ("server/wineserver", "#!/bin/sh\nexit 0\n"),
    ] {
        let path = tree.join(path);
        fs::write(&path, body).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    tree
}

#[derive(Debug, PartialEq)]
enum Verdict {
    Pass,
    Block,
}

/// The gate's whole decision for a PR, as CI makes it: a baseline of three
/// full runs of main's build, one full run of the PR's, replays of both for
/// whatever that run makes a candidate, and a block on any regression,
/// unsettled candidate or missing test file.
fn gate(
    base: &[(&str, &str)],
    base_src: &[(&str, &str)],
    pr: &[(&str, &str)],
    pr_src: &[(&str, &str)],
) -> Verdict {
    gate_within(Duration::from_secs(5), base, base_src, pr, pr_src)
}

/// [`gate`] with the time a test file is given before it is killed.
fn gate_within(
    timeout: Duration,
    base: &[(&str, &str)],
    base_src: &[(&str, &str)],
    pr: &[(&str, &str)],
    pr_src: &[(&str, &str)],
) -> Verdict {
    let root = tempfile::tempdir().unwrap();
    let base_tree = tree(root.path(), "base", base, base_src);
    let pr_tree = tree(root.path(), "pr", pr, pr_src);
    let scratch = root.path().join("scratch");
    let template = Config::for_tree(&pr_tree, &scratch, timeout);
    let a = gate::local(&template, &base_tree, &pr_tree, &scratch, 3).unwrap();
    match a.verdict() {
        gate::Verdict::Pass => Verdict::Pass,
        _ => Verdict::Block,
    }
}

const SRC: &[(&str, &str)] = &[("a", "l1\nl2\nl3\nl4\nl5\n")];

#[test]
fn clean_pr_passes() {
    let s = [("a", "fail:3"), ("b", "pass")];
    assert_eq!(gate(&s, SRC, &s, SRC), Verdict::Pass);
}

#[test]
fn pass_to_fail_blocks() {
    assert_eq!(
        gate(&[("a", "pass")], SRC, &[("a", "fail:3")], SRC),
        Verdict::Block
    );
}

#[test]
fn new_failing_check_in_an_already_failing_file_blocks() {
    assert_eq!(
        gate(&[("a", "fail:3")], SRC, &[("a", "fail:3,5")], SRC),
        Verdict::Block
    );
}

#[test]
fn fail_to_crash_blocks() {
    assert_eq!(
        gate(&[("a", "fail:3")], SRC, &[("a", "crash")], SRC),
        Verdict::Block
    );
}

#[test]
fn test_file_that_stops_running_blocks() {
    assert_eq!(
        gate(&[("a", "pass"), ("b", "pass")], SRC, &[("a", "pass")], SRC),
        Verdict::Block
    );
}

#[test]
fn new_test_file_that_fails_blocks() {
    assert_eq!(
        gate(
            &[("a", "pass")],
            SRC,
            &[("a", "pass"), ("n", "fail:1")],
            SRC
        ),
        Verdict::Block
    );
}

#[test]
fn equally_flaky_on_both_builds_passes() {
    // Fails one run in four on both builds. Main's three baseline runs
    // happen to miss it and the PR's one run hits it, so it is a candidate,
    // and the side-by-side re-runs must clear it.
    assert_eq!(
        gate(&[("a", "every4:3")], SRC, &[("a", "every4:0")], SRC),
        Verdict::Pass
    );
}

#[test]
fn deterministic_break_of_a_flaky_test_blocks() {
    // Sometimes fails on main (and the baseline saw it); always crashes on the PR.
    assert_eq!(
        gate(&[("a", "every2:1")], SRC, &[("a", "crash")], SRC),
        Verdict::Block
    );
}

#[test]
fn edited_test_source_does_not_shift_known_failures() {
    // The PR inserts a line above line 3, so the same failing check is
    // reported at line 4. It is still the same, known failure.
    let pr_src = [("a", "l1\nl2\nnew\nl3\nl4\nl5\n")];
    assert_eq!(
        gate(&[("a", "fail:3")], SRC, &[("a", "fail:4")], &pr_src),
        Verdict::Pass
    );
}

#[test]
fn failing_check_on_a_line_the_pr_wrote_blocks() {
    let pr_src = [("a", "l1\nl2\nnew\nl3\nl4\nl5\n")];
    assert_eq!(
        gate(&[("a", "fail:3")], SRC, &[("a", "fail:3,4")], &pr_src),
        Verdict::Block
    );
}

#[test]
fn more_rows_failing_at_an_already_failing_line_blocks() {
    assert_eq!(
        gate(&[("a", "fail:3x2")], SRC, &[("a", "fail:3x9")], SRC),
        Verdict::Block
    );
}

#[test]
fn test_that_now_bails_out_early_blocks() {
    // Still "passes", with far fewer checks: e.g. win_skip on a missing export.
    assert_eq!(
        gate(&[("a", "pass")], SRC, &[("a", "bail")], SRC),
        Verdict::Block
    );
}

#[test]
fn new_skip_blocks() {
    assert_eq!(
        gate(&[("a", "pass")], SRC, &[("a", "skip:4")], SRC),
        Verdict::Block
    );
}

#[test]
fn child_crash_in_an_already_failing_file_blocks() {
    assert_eq!(
        gate(&[("a", "fail:3")], SRC, &[("a", "childcrash:5")], SRC),
        Verdict::Block
    );
}

#[test]
fn check_mode_mismatch_blocks_even_when_the_test_passes() {
    assert_eq!(
        gate(&[("a", "pass")], SRC, &[("a", "mismatch")], SRC),
        Verdict::Block
    );
}

// A test file's result depends on what ran before it and beside it in the
// same prefix. The gate must judge a candidate under the conditions it was
// seen in: replaying the whole suite on both builds, never the one file on
// its own. (The first gate re-ran candidates alone, in a prefix it reused.
// It passed the next three PRs: none reproduces that way.)

#[test]
fn regression_that_needs_another_test_to_have_run_blocks() {
    assert_eq!(
        gate(
            &[("a", "pass"), ("b", "pass")],
            SRC,
            &[("a", "pass"), ("b", "after:a")],
            SRC
        ),
        Verdict::Block
    );
}

#[test]
fn regression_only_in_a_fresh_prefix_blocks() {
    assert_eq!(
        gate(
            &[("a", "pass"), ("b", "pass")],
            SRC,
            &[("a", "pass"), ("b", "cold")],
            SRC
        ),
        Verdict::Block
    );
}

#[test]
fn test_broken_by_what_the_pr_makes_another_test_leave_behind_blocks() {
    // The failing file behaves the same on both builds; the PR changed its
    // neighbour.
    assert_eq!(
        gate(
            &[("a", "pass"), ("b", "ifpoison")],
            SRC,
            &[("a", "poison"), ("b", "ifpoison")],
            SRC
        ),
        Verdict::Block
    );
}

#[test]
fn state_dependent_failures_main_has_too_pass() {
    let s = [("a", "poison"), ("b", "ifpoison"), ("c", "cold")];
    assert_eq!(gate(&s, SRC, &s, SRC), Verdict::Pass);
}

// Main's runs differ from each other, so one PR run is outside the
// envelope of three main runs for some files on every PR. That must cost
// replays, never the verdict, however many files it is.

#[test]
fn many_flaky_files_at_once_pass() {
    let names = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l"];
    // Main's three baseline runs miss every one; the PR's first run hits
    // every one.
    let base: Vec<(&str, &str)> = names.iter().map(|n| (*n, "every4:3")).collect();
    let pr: Vec<(&str, &str)> = names.iter().map(|n| (*n, "every4:0")).collect();
    assert_eq!(gate(&base, SRC, &pr, SRC), Verdict::Pass);
}

#[test]
fn rare_flake_on_both_builds_passes() {
    assert_eq!(
        gate(&[("a", "every8:5")], SRC, &[("a", "every8:0")], SRC),
        Verdict::Pass
    );
}

#[test]
fn new_flake_in_half_the_runs_blocks() {
    assert_eq!(
        gate(&[("a", "pass")], SRC, &[("a", "every2:0")], SRC),
        Verdict::Block
    );
}

#[test]
fn regression_among_flaky_files_blocks() {
    assert_eq!(
        gate(
            &[("a", "every4:3"), ("b", "every4:3"), ("c", "pass")],
            SRC,
            &[("a", "every4:0"), ("b", "every4:0"), ("c", "fail:2")],
            SRC
        ),
        Verdict::Block
    );
}

// A run that crashed or timed out says nothing about the checks after the
// point where it stopped. When no run of main's build gets to the end of a
// file and the PR's does, the PR's run reaches checks main's never did.
// The todo checks and skips it finds there are not regressions: there is
// nothing to compare them with. (The gate that compared them anyway
// blocked the PR that fixed a timeout, for the 44 todo checks behind it.)
// A failing check there is still the PR's to answer for: nothing shows
// main fails it too, and once merged it would be main's baseline.

/// Test files that hang are killed after this long.
const SHORT: Duration = Duration::from_secs(2);

#[test]
fn file_that_now_finishes_is_not_blamed_for_the_todo_checks_it_reaches() {
    assert_eq!(
        gate_within(SHORT, &[("a", "hang")], SRC, &[("a", "todo:44")], SRC),
        Verdict::Pass
    );
}

#[test]
fn file_that_no_longer_crashes_is_not_blamed_for_the_skips_it_reaches() {
    assert_eq!(
        gate(&[("a", "crash")], SRC, &[("a", "reach:7:4")], SRC),
        Verdict::Pass
    );
}

#[test]
fn failure_main_showed_before_it_crashed_is_not_new_when_the_file_finishes() {
    // Main's runs print the failing check and die before the summary line,
    // so they never report a failure count. The PR's run has the same one
    // failure and gets to the end.
    assert_eq!(
        gate(&[("a", "failcrash:3")], SRC, &[("a", "fail:3")], SRC),
        Verdict::Pass
    );
}

#[test]
fn failing_check_in_a_file_that_now_finishes_blocks() {
    assert_eq!(
        gate_within(SHORT, &[("a", "hang")], SRC, &[("a", "fail:5")], SRC),
        Verdict::Block
    );
}

#[test]
fn check_mode_mismatch_in_a_file_that_no_longer_crashes_blocks() {
    assert_eq!(
        gate(&[("a", "crash")], SRC, &[("a", "mismatch")], SRC),
        Verdict::Block
    );
}

#[test]
fn second_failing_check_behind_the_one_main_crashed_after_blocks() {
    assert_eq!(
        gate(&[("a", "failcrash:3")], SRC, &[("a", "fail:3,5")], SRC),
        Verdict::Block
    );
    assert_eq!(
        gate(&[("a", "failcrash:3")], SRC, &[("a", "fail:3x4")], SRC),
        Verdict::Block
    );
}

#[test]
fn more_todo_checks_than_main_runs_that_finished_blocks() {
    assert_eq!(
        gate(&[("a", "pass")], SRC, &[("a", "todo:3")], SRC),
        Verdict::Block
    );
}

#[test]
fn more_todo_checks_in_a_file_main_finishes_only_sometimes_blocks() {
    // Main's build gets to the end of the file every other run, with no
    // todo checks. Those runs are something to compare with.
    assert_eq!(
        gate_within(
            SHORT,
            &[("a", "finishevery2:0:0")],
            SRC,
            &[("a", "todo:3")],
            SRC
        ),
        Verdict::Block
    );
}

#[test]
fn file_main_finishes_only_sometimes_with_the_same_todo_checks_passes() {
    // Main's build finishes one run in three, with four todo checks, and
    // the baseline saw it once. The PR's build always finishes, with the
    // same four.
    assert_eq!(
        gate_within(
            SHORT,
            &[("a", "finishevery3:0:4")],
            SRC,
            &[("a", "todo:4")],
            SRC
        ),
        Verdict::Pass
    );
}

// The same verdicts from the `wtgate` binary, fed records the way CI feeds
// it: the first run split into shards, replays arriving in rounds.

struct Cli {
    root: tempfile::TempDir,
    base_tree: PathBuf,
    pr_tree: PathBuf,
    replays: usize,
}

impl Cli {
    fn new(base: &[(&str, &str)], pr: &[(&str, &str)]) -> Self {
        let root = tempfile::tempdir().unwrap();
        let base_tree = tree(root.path(), "base", base, SRC);
        let pr_tree = tree(root.path(), "pr", pr, SRC);
        let cli = Cli {
            root,
            base_tree,
            pr_tree,
            replays: 0,
        };
        // Main's baseline, through `wtgate baseline`.
        let mut args = vec!["baseline".to_owned(), cli.path("baseline.json")];
        for i in 0..3 {
            let dir = format!("main-{i}");
            cli.write(&dir, &cli.run(&cli.base_tree, &dir));
            args.push(cli.path(&dir));
        }
        assert!(Command::new(WTGATE).args(&args).status().unwrap().success());
        // The PR's first run: each test file in a shard of its own.
        for (shard, (trial, r)) in cli.run(&cli.pr_tree, "first").into_iter().enumerate() {
            cli.write(&format!("records/{shard}"), &BTreeMap::from([(trial, r)]));
        }
        cli
    }

    fn path(&self, rel: &str) -> String {
        self.root.path().join(rel).display().to_string()
    }

    fn run(&self, tree: &Path, tag: &str) -> BTreeMap<String, Record> {
        let scratch = self.root.path().join("scratch");
        let config = Config::for_tree(tree, &scratch, Duration::from_secs(5));
        let units = discover::discover(tree)
            .unwrap()
            .into_iter()
            .map(|u| (u.trial_name(), u))
            .collect();
        gate::full_run(&config, &units, tag).unwrap()
    }

    fn write(&self, dir: &str, records: &BTreeMap<String, Record>) {
        let dir = self.root.path().join(dir);
        fs::create_dir_all(&dir).unwrap();
        for (trial, r) in records {
            let name = format!("{}.json", trial.replace("::", "-"));
            fs::write(dir.join(name), serde_json::to_string(r).unwrap()).unwrap();
        }
    }

    /// `wtgate check`: its exit code and, with `plan`, the plan it wrote.
    fn check(&self, plan: bool) -> (i32, serde_json::Value) {
        let (code, plan, _) = self.check_report(plan);
        (code, plan)
    }

    /// [`Cli::check`], and the report it printed.
    fn check_report(&self, plan: bool) -> (i32, serde_json::Value, String) {
        let mut cmd = Command::new(WTGATE);
        cmd.arg("check")
            .args(["--baseline", &self.path("baseline.json")])
            .args(["--records", &self.path("records")])
            .args(["--replays", &self.path("replays")])
            .args(["--base-tree", &self.base_tree.display().to_string()])
            .args(["--pr-tree", &self.pr_tree.display().to_string()])
            .env_remove("GITHUB_STEP_SUMMARY");
        if plan {
            cmd.args(["--plan", &self.path("plan.json")]);
        }
        let output = cmd.output().unwrap();
        let code = output.status.code().unwrap();
        let report = String::from_utf8_lossy(&output.stdout).into_owned();
        let plan = fs::read_to_string(self.path("plan.json"))
            .ok()
            .filter(|_| plan)
            .map_or(serde_json::Value::Null, |s| {
                serde_json::from_str(&s).unwrap()
            });
        (code, plan, report)
    }

    /// Does what the plan asks: replays each listed shard on both builds.
    fn replay(&mut self, plan: &serde_json::Value) {
        for shard in plan["shards"].as_array().unwrap() {
            for _ in 0..plan["pairs"].as_u64().unwrap() {
                self.replays += 1;
                let dir = format!("replays/{}/{}", shard.as_str().unwrap(), self.replays);
                self.write(&format!("{dir}/pr"), &self.run(&self.pr_tree, "replay"));
                self.write(&format!("{dir}/base"), &self.run(&self.base_tree, "replay"));
            }
        }
    }
}

const WTGATE: &str = env!("CARGO_BIN_EXE_wtgate");

#[test]
fn cli_clean_pr_needs_no_replays() {
    let s = [("a", "fail:3"), ("b", "pass")];
    let cli = Cli::new(&s, &s);
    let (code, plan) = cli.check(true);
    assert_eq!((code, plan["verdict"].as_str()), (0, Some("pass")));
    assert_eq!(cli.check(false).0, 0);
}

#[test]
fn cli_regression_blocks_after_one_round_of_replays_of_its_shard() {
    let mut cli = Cli::new(
        &[("a", "pass"), ("b", "pass")],
        &[("a", "pass"), ("b", "fail:3")],
    );
    let (code, plan) = cli.check(true);
    assert_eq!((code, plan["verdict"].as_str()), (0, Some("more")));
    // Only the shard the candidate ran in (the second), and a first round.
    assert_eq!(plan["shards"], serde_json::json!(["1"]));
    assert_eq!(plan["pairs"], 5);
    // Without its replays the gate fails closed.
    assert_eq!(cli.check(false).0, 1);
    cli.replay(&plan);
    let (code, plan) = cli.check(true);
    assert_eq!((code, plan["verdict"].as_str()), (1, Some("block")));
    assert_eq!(cli.check(false).0, 1);
}

#[test]
fn cli_flaky_file_passes_after_two_rounds() {
    let mut cli = Cli::new(&[("a", "every4:3")], &[("a", "every4:0")]);
    let (_, plan) = cli.check(true);
    assert_eq!(
        (plan["verdict"].as_str(), &plan["pairs"]),
        (Some("more"), &5.into())
    );
    cli.replay(&plan);
    let (code, plan) = cli.check(true);
    assert_eq!((code, plan["verdict"].as_str()), (0, Some("more")));
    assert_eq!(plan["pairs"], 15);
    // Out of replays here, the final verdict is a block, not a pass.
    assert_eq!(cli.check(false).0, 1);
    cli.replay(&plan);
    let (code, plan) = cli.check(true);
    assert_eq!((code, plan["verdict"].as_str()), (0, Some("pass")));
    assert_eq!(cli.check(false).0, 0);
}

#[test]
fn cli_test_file_missing_from_the_first_run_blocks() {
    let cli = Cli::new(&[("a", "pass"), ("b", "pass")], &[("a", "pass")]);
    assert_eq!(cli.check(true).0, 1);
    assert_eq!(cli.check(false).0, 1);
}

#[test]
fn cli_half_a_replay_is_an_error() {
    let mut cli = Cli::new(&[("a", "pass")], &[("a", "fail:3")]);
    let (_, plan) = cli.check(true);
    cli.replay(&plan);
    fs::remove_dir_all(cli.root.path().join("replays/0/1/base")).unwrap();
    assert_eq!(cli.check(true).0, 2);
    assert_eq!(cli.check(false).0, 2);
}

#[test]
fn cli_file_that_now_finishes_passes_without_replays_and_is_reported() {
    let cli = Cli::new(
        &[("a", "crash"), ("b", "pass")],
        &[("a", "reach:7:4"), ("b", "pass")],
    );
    let (code, plan, report) = cli.check_report(true);
    assert_eq!((code, plan["verdict"].as_str()), (0, Some("pass")));
    // What it reached is not compared, so it has to be said.
    let line = "- `x86_64::fake::a`: 9 checks, 7 todo, 1 skip site(s)";
    assert!(report.contains(line), "{report}");
    assert_eq!(cli.check(false).0, 0);
}

#[test]
fn cli_failing_check_in_a_file_that_now_finishes_blocks() {
    let mut cli = Cli::new(&[("a", "crash")], &[("a", "fail:5")]);
    let (code, plan) = cli.check(true);
    assert_eq!((code, plan["verdict"].as_str()), (0, Some("more")));
    cli.replay(&plan);
    let (code, plan) = cli.check(true);
    assert_eq!((code, plan["verdict"].as_str()), (1, Some("block")));
}

// The plan also says which CI job makes which replay. However they are
// shared out, the jobs of a shard make exactly the replays it needs.
#[test]
fn cli_plan_shares_a_shards_replays_out_over_jobs() {
    let mut cli = Cli::new(&[("a", "every4:3")], &[("a", "every4:0")]);
    for round in [5, 15] {
        let (_, plan) = cli.check(true);
        assert_eq!(plan["pairs"], round);
        let jobs = plan["jobs"].as_array().unwrap();
        assert!(!jobs.is_empty() && jobs.len() <= 16, "{plan}");
        assert!(jobs.iter().all(|j| j["shard"] == "0"), "{plan}");
        let pairs: u64 = jobs.iter().map(|j| j["pairs"].as_u64().unwrap()).sum();
        assert_eq!(pairs, round, "{plan}");
        let mut numbers: Vec<u64> = jobs.iter().map(|j| j["job"].as_u64().unwrap()).collect();
        numbers.dedup();
        assert_eq!(numbers.len(), jobs.len(), "{plan}");
        cli.replay(&plan);
    }
    let (code, plan) = cli.check(true);
    assert_eq!((code, plan["verdict"].as_str()), (0, Some("pass")));
    assert_eq!(plan["jobs"], serde_json::json!([]));
}
