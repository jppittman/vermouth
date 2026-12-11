//! Canaries for the merge gate: pairs of fake builds (main and a PR) where
//! the right verdict is known, run through the same compare-and-confirm
//! path CI uses. A change to the gate that lets one of these through, or
//! blocks a clean one, fails here before it can weaken the real gate.
//!
//! Each fake build's `wine` reads `<tree>/behaviour`: one `unit mode` per
//! line. Modes: `pass`, `fail:<line>[xN][,...]` (failing checks in
//! `<unit>.c`, N times each), `bail` (passes after 2 checks instead of 9),
//! `skip:<line>`, `mismatch` (passes, but a Rust module's check mode
//! reports a difference from C), `childcrash:<line>` (fails at line 3 and a child crash at
//! `<line>`), `crash`, `every<k>:<r>` (fails at line 7 on run n of this build when
//! n % k == r, counting from 0: a flaky test with a known rate).

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use winetest_runner::gate::{self, Baseline, Builds, Decision, TreeSiteMap};
use winetest_runner::record::Record;
use winetest_runner::run::{ensure_prefix, run_unit_record};
use winetest_runner::{Config, discover};

const FAKE_WINE: &str = r#"#!/bin/sh
case "$1" in wineboot.exe) mkdir -p "$WINEPREFIX"; exit 0;; esac
UNIT="$2"
TREE=$(dirname "$0")
MODE=$(awk -v u="$UNIT" '$1 == u { print $2 }' "$TREE/behaviour")
summary() { [ "$1" = 1 ] && noun=failure || noun=failures
  echo "0abc:$UNIT: ${EXECUTED:-9} tests executed (0 marked as todo, 0 as flaky, $1 $noun), 0 skipped."; }
case "$MODE" in
  pass) summary 0; exit 0;;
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

fn config(tree: &Path, scratch: &Path) -> Config {
    Config {
        wine: tree.join("wine"),
        prefix: scratch.join("prefix"),
        scratch: scratch.to_path_buf(),
        tree: tree.to_path_buf(),
        timeout: Duration::from_secs(5),
        winedebug: "-all".into(),
        display: None,
        report_flaky: false,
        known_failures: Default::default(),
        extra_env: vec![],
    }
}

/// One full run of `tree`: a record per test file.
fn full_run(tree: &Path, scratch: &Path) -> BTreeMap<String, Record> {
    let c = config(tree, scratch);
    ensure_prefix(&c).unwrap();
    discover::discover(tree)
        .unwrap()
        .iter()
        .map(|u| {
            let (r, _) = run_unit_record(&c, u).unwrap();
            (r.trial.clone(), r)
        })
        .collect()
}

#[derive(Debug, PartialEq)]
enum Verdict {
    Pass,
    Block,
}

/// The gate's whole decision for a PR: compare one PR run with a baseline of
/// three main runs, confirm candidates, block on any regression, unresolved
/// candidate or missing test file.
fn gate(
    base: &[(&str, &str)],
    base_src: &[(&str, &str)],
    pr: &[(&str, &str)],
    pr_src: &[(&str, &str)],
) -> Verdict {
    let root = tempfile::tempdir().unwrap();
    let base_tree = tree(root.path(), "base", base, base_src);
    let pr_tree = tree(root.path(), "pr", pr, pr_src);
    let mut b = Baseline::default();
    for i in 0..3 {
        b.add_run(full_run(&base_tree, &root.path().join(format!("base-run{i}"))).values());
    }
    let pr_run = full_run(&pr_tree, &root.path().join("pr-run"));
    let units = discover::discover(&pr_tree).unwrap();
    let map = TreeSiteMap::new(&base_tree, &pr_tree, &units);
    let cmp = gate::compare(&b, &pr_run, &map);
    if !cmp.missing.is_empty() {
        return Verdict::Block;
    }
    let template = config(&pr_tree, &root.path().join("t"));
    let builds = Builds::new(
        &template,
        &base_tree,
        &pr_tree,
        &root.path().join("confirm"),
        None,
    )
    .unwrap();
    let confirmed = gate::confirm(
        &b,
        &builds,
        &map,
        cmp.candidates,
        Duration::from_secs(120),
        &mut |_| {},
    )
    .unwrap();
    if confirmed
        .iter()
        .any(|c| c.decision != Some(Decision::Clear))
    {
        Verdict::Block
    } else {
        Verdict::Pass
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
