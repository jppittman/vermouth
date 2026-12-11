//! The merge gate: does a PR build fail Wine's conformance tests in any way
//! main's build does not?
//!
//! The baseline is not a file in the tree. It is main's own results for the
//! PR's base commit: [`Baseline`] merges several full runs of main's build
//! into the envelope of what each test file did there: its states, failing
//! sites and how often each failed, failure, executed and todo counts, and
//! skips. A run outside that envelope raises [`Signal`]s, and a PR run with
//! any signal is a *candidate*. Candidates are re-run on both builds side
//! by side, and rejected only when the PR build shows the same signal and
//! main's build does not ([`decide`]). Nothing in here knows any test by
//! name: every rule applies to every trial alike.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use similar::{DiffTag, TextDiff};

use crate::config::Config;
use crate::discover::{self, TestUnit};
use crate::record::{Record, State};
use crate::run;

/// What main's runs saw for one trial: the envelope a PR must stay inside.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub runs: u32,
    /// How many runs ended in each state.
    pub states: BTreeMap<State, u32>,
    /// Per failing site: in how many runs it failed, and the most times it
    /// failed in one run.
    pub fail_sites: BTreeMap<String, SiteSeen>,
    pub skip_sites: BTreeSet<String>,
    pub max_failures: u32,
    pub max_todo: u32,
    /// Fewest checks executed by a run that finished (pass or fail).
    pub min_executed: Option<u32>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiteSeen {
    pub runs: u32,
    pub max_hits: u32,
}

impl Seen {
    pub fn add(&mut self, r: &Record) {
        self.runs += 1;
        *self.states.entry(r.state).or_insert(0) += 1;
        for (site, &hits) in &r.fail_sites {
            let s = self.fail_sites.entry(site.clone()).or_default();
            s.runs += 1;
            s.max_hits = s.max_hits.max(hits);
        }
        self.skip_sites.extend(r.skip_sites.iter().cloned());
        self.max_failures = self.max_failures.max(r.failures);
        self.max_todo = self.max_todo.max(r.todo);
        if finished(r.state) {
            self.min_executed = Some(self.min_executed.map_or(r.executed, |m| m.min(r.executed)));
        }
    }

    pub fn best(&self) -> State {
        self.states.keys().min().copied().unwrap_or(State::Pass)
    }

    pub fn worst(&self) -> State {
        self.states.keys().max().copied().unwrap_or(State::Pass)
    }
}

fn finished(s: State) -> bool {
    matches!(s, State::Pass | State::Fail)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Baseline {
    /// How many full runs were merged.
    pub runs: u32,
    pub trials: BTreeMap<String, Seen>,
}

impl Baseline {
    /// Merges full runs, one directory of `<trial>.json` records each.
    pub fn from_runs(dirs: &[PathBuf]) -> Result<Self, String> {
        let mut b = Baseline::default();
        for dir in dirs {
            let records = read_records(dir)?;
            if records.is_empty() {
                return Err(format!("{}: no records", dir.display()));
            }
            b.add_run(records.values());
        }
        Ok(b)
    }

    pub fn add_run<'a>(&mut self, records: impl IntoIterator<Item = &'a Record>) {
        self.runs += 1;
        for r in records {
            self.trials.entry(r.trial.clone()).or_default().add(r);
        }
    }
}

/// One way a run fell outside main's envelope for its trial.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Signal {
    /// Ended worse than any main run, or crashed or timed out where some
    /// main run did not. (A crash or timeout hides everything after it, so
    /// one bad main run must not excuse it.)
    State(State),
    /// A check failed that never failed on main (`new:` prefix: on a line
    /// the PR wrote).
    NewSite(String),
    /// A check failed more times in one run than on main: a table-driven
    /// test broke more rows at the same line.
    MoreHits(String),
    /// More failures in total than main ever had.
    MoreFailures,
    /// Finished having executed fewer checks than main ever did: a test
    /// that now bails out early, e.g. `win_skip` on a missing export.
    FewerExecuted,
    /// A `skip()` main never reached.
    NewSkip(String),
    /// More `todo_wine` checks than main ever had.
    MoreTodo,
}

impl std::fmt::Display for Signal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Signal::State(s) => write!(f, "{}", format!("{s:?}").to_lowercase()),
            Signal::NewSite(s) => write!(f, "new failure {s}"),
            Signal::MoreHits(s) => write!(f, "more failures at {s}"),
            Signal::MoreFailures => write!(f, "more failures"),
            Signal::FewerExecuted => write!(f, "fewer checks executed"),
            Signal::NewSkip(s) => write!(f, "new skip {s}"),
            Signal::MoreTodo => write!(f, "more todo"),
        }
    }
}

/// Every way `r` falls outside `seen` (`None`: main has no such trial).
/// `map` translates `r`'s sites to main's line numbers.
pub fn signals(r: &Record, seen: Option<&Seen>, map: &dyn Fn(&str) -> String) -> BTreeSet<Signal> {
    let mut out = BTreeSet::new();
    let Some(seen) = seen else {
        if r.state != State::Pass {
            out.insert(Signal::State(r.state));
        }
        return out;
    };
    if r.state > seen.worst() || (!finished(r.state) && r.state > seen.best()) {
        out.insert(Signal::State(r.state));
    }
    for (site, &hits) in &r.fail_sites {
        let site = map(site);
        match seen.fail_sites.get(&site) {
            None => out.insert(Signal::NewSite(site)),
            Some(s) if hits > s.max_hits => out.insert(Signal::MoreHits(site)),
            Some(_) => false,
        };
    }
    for site in &r.skip_sites {
        let site = map(site);
        if !seen.skip_sites.contains(&site) {
            out.insert(Signal::NewSkip(site));
        }
    }
    if r.failures > seen.max_failures {
        out.insert(Signal::MoreFailures);
    }
    if r.todo > seen.max_todo {
        out.insert(Signal::MoreTodo);
    }
    if finished(r.state) && seen.min_executed.is_some_and(|m| r.executed < m) {
        out.insert(Signal::FewerExecuted);
    }
    out
}

/// Reads every `*.json` record in `dir`, keyed by trial.
pub fn read_records(dir: &Path) -> Result<BTreeMap<String, Record>, String> {
    let mut out = BTreeMap::new();
    let entries = fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for entry in entries {
        let path = entry.map_err(|e| e.to_string())?.path();
        if path.extension().is_some_and(|e| e == "json") {
            let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let r: Record =
                serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
            if let Some(old) = out.insert(r.trial.clone(), r) {
                return Err(format!(
                    "{}: duplicate record for {}",
                    dir.display(),
                    old.trial
                ));
            }
        }
    }
    Ok(out)
}

/// Translates a PR-side failing site (`font.c:1234`) to the line it has in
/// main's source, so editing a test file does not make every failing check
/// below the edit look new. `None` for a line the PR added or changed.
pub trait SiteMap {
    fn to_base(&self, trial: &str, site: &str) -> Option<String>;
}

/// Identity: both builds come from the same test sources.
pub struct SameSources;

impl SiteMap for SameSources {
    fn to_base(&self, _: &str, site: &str) -> Option<String> {
        Some(site.to_owned())
    }
}

/// Maps lines through a diff of each test source file in the two trees.
pub struct TreeSiteMap {
    base_tree: PathBuf,
    pr_tree: PathBuf,
    /// Test directory relative to the tree, by trial.
    test_dirs: HashMap<String, PathBuf>,
    cache: std::sync::Mutex<HashMap<PathBuf, Option<HashMap<usize, usize>>>>,
}

impl TreeSiteMap {
    pub fn new(base_tree: &Path, pr_tree: &Path, pr_units: &[TestUnit]) -> Self {
        let test_dirs = pr_units
            .iter()
            .filter_map(|u| {
                let dir = u.exe.parent()?.parent()?.strip_prefix(pr_tree).ok()?;
                Some((u.trial_name(), dir.to_path_buf()))
            })
            .collect();
        TreeSiteMap {
            base_tree: base_tree.to_path_buf(),
            pr_tree: pr_tree.to_path_buf(),
            test_dirs,
            cache: Default::default(),
        }
    }

    /// PR line -> base line for one source file; `None` if it differs in
    /// a way that cannot be read (missing on one side). Identity when equal.
    fn line_map(&self, rel: &Path) -> Option<HashMap<usize, usize>> {
        let mut cache = self.cache.lock().unwrap();
        cache
            .entry(rel.to_path_buf())
            .or_insert_with(|| {
                let base = fs::read_to_string(self.base_tree.join(rel)).ok()?;
                let pr = fs::read_to_string(self.pr_tree.join(rel)).ok()?;
                Some(line_map(&base, &pr))
            })
            .clone()
    }
}

/// For each line of `pr` that is unchanged from `base`, its line in `base`
/// (both 1-based).
pub fn line_map(base: &str, pr: &str) -> HashMap<usize, usize> {
    let diff = TextDiff::from_lines(base, pr);
    let mut map = HashMap::new();
    for op in diff.ops() {
        if op.tag() == DiffTag::Equal {
            let (old, new) = (op.old_range(), op.new_range());
            for (o, n) in old.zip(new) {
                map.insert(n + 1, o + 1);
            }
        }
    }
    map
}

impl SiteMap for TreeSiteMap {
    fn to_base(&self, trial: &str, site: &str) -> Option<String> {
        // Sites that are not `file:line` (check-mode mismatches) carry no
        // line number and map to themselves.
        let Some((file, line)) = site
            .rsplit_once(':')
            .and_then(|(f, l)| Some((f, l.parse::<usize>().ok()?)))
        else {
            return Some(site.to_owned());
        };
        let Some(dir) = self.test_dirs.get(trial) else {
            return Some(site.to_owned());
        };
        // A site in a file we cannot find (a shared header elsewhere) keeps
        // its number: equal sources are the common case.
        let Some(map) = self.line_map(&dir.join(file)) else {
            return Some(site.to_owned());
        };
        map.get(&line).map(|l| format!("{file}:{l}"))
    }
}

/// A trial whose PR run raised signals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub trial: String,
    pub signals: BTreeSet<Signal>,
}

impl Candidate {
    /// Whether a run shows one of this candidate's signals. A state signal
    /// is matched by any state at least as bad.
    fn shown_by(&self, run: &BTreeSet<Signal>) -> bool {
        run.iter().any(|s| match s {
            Signal::State(st) => self
                .signals
                .iter()
                .any(|c| matches!(c, Signal::State(cs) if st >= cs)),
            other => self.signals.contains(other),
        })
    }

    pub fn describe(&self) -> String {
        let all: Vec<String> = self.signals.iter().map(Signal::to_string).collect();
        let mut s = all.iter().take(6).cloned().collect::<Vec<_>>().join(", ");
        if all.len() > 6 {
            s.push_str(&format!(" and {} more", all.len() - 6));
        }
        s
    }
}

fn map_site(map: &dyn SiteMap, trial: &str, site: &str) -> String {
    map.to_base(trial, site)
        .unwrap_or_else(|| format!("new:{site}"))
}

#[derive(Debug, Default)]
pub struct Comparison {
    pub candidates: Vec<Candidate>,
    /// Trials main ran that the PR did not: tests that stopped running.
    pub missing: Vec<String>,
    pub compared: usize,
}

/// Compares one PR run with the baseline.
pub fn compare(base: &Baseline, pr: &BTreeMap<String, Record>, map: &dyn SiteMap) -> Comparison {
    let mut out = Comparison {
        missing: base
            .trials
            .keys()
            .filter(|t| !pr.contains_key(*t))
            .cloned()
            .collect(),
        ..Default::default()
    };
    for (trial, r) in pr {
        out.compared += 1;
        let signals = signals(r, base.trials.get(trial), &|s| map_site(map, trial, s));
        if !signals.is_empty() {
            out.candidates.push(Candidate {
                trial: trial.clone(),
                signals,
            });
        }
    }
    out
}

/// Signals raised in every one of `runs` (full runs of a new main commit)
/// and absent from `parent`: deterministic regressions that reached main.
pub fn escapes(
    parent: &Baseline,
    runs: &[BTreeMap<String, Record>],
) -> BTreeMap<String, BTreeSet<Signal>> {
    let mut out = BTreeMap::new();
    let Some((first, rest)) = runs.split_first() else {
        return out;
    };
    for (trial, r) in first {
        let id = |s: &str| s.to_owned();
        let mut common = signals(r, parent.trials.get(trial), &id);
        for other in rest {
            let theirs = other
                .get(trial)
                .map(|o| signals(o, parent.trials.get(trial), &id))
                .unwrap_or_default();
            common.retain(|s| theirs.contains(s));
        }
        if !common.is_empty() {
            out.insert(trial.clone(), common);
        }
    }
    for trial in parent.trials.keys() {
        if runs.iter().all(|r| !r.contains_key(trial)) {
            out.insert(trial.clone(), BTreeSet::from([Signal::State(State::Crash)]));
        }
    }
    out
}

/// Re-runs needed before a verdict, per side.
pub const FIRST_ROUND: u32 = 5;
pub const SECOND_ROUND: u32 = 20;
/// One-sided Fisher exact p-value below which a mixed result rejects.
pub const P_REJECT: f64 = 0.01;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Reject,
    Clear,
    /// Run more: the first round was mixed.
    More,
}

/// The verdict on `pr_bad` of `n` PR runs against `base_bad` of `n` main
/// runs showing the problem.
///
/// - First round: all PR runs bad and no main run bad rejects
///   (p = 0.004); no PR run bad clears; anything else runs more.
/// - Second round: main never showed it (in the baseline, by definition,
///   nor in any re-run) and the PR showed it at least twice: reject.
///   Otherwise a one-sided Fisher exact test at [`P_REJECT`].
pub fn decide(n: u32, pr_bad: u32, base_bad: u32) -> Decision {
    if n < SECOND_ROUND {
        return if pr_bad == n && base_bad == 0 {
            Decision::Reject
        } else if pr_bad == 0 {
            Decision::Clear
        } else {
            Decision::More
        };
    }
    if (base_bad == 0 && pr_bad >= 2) || fisher_greater(pr_bad, n, base_bad, n) < P_REJECT {
        Decision::Reject
    } else {
        Decision::Clear
    }
}

/// P(X >= a) for the PR's bad count under the hypothesis that both builds
/// fail at the same rate, given the totals (one-sided Fisher exact test).
pub fn fisher_greater(a: u32, n1: u32, b: u32, n2: u32) -> f64 {
    let k = a + b;
    let total = n1 + n2;
    let ln_choose = |n: u32, r: u32| ln_fact(n) - ln_fact(r) - ln_fact(n - r);
    let denom = ln_choose(total, k);
    (a..=k.min(n1))
        .filter(|&x| k - x <= n2)
        .map(|x| (ln_choose(n1, x) + ln_choose(n2, k - x) - denom).exp())
        .sum()
}

fn ln_fact(n: u32) -> f64 {
    (1..=n).map(|i| (i as f64).ln()).sum()
}

/// Outcome of confirming one candidate.
#[derive(Debug, Clone)]
pub struct Confirmed {
    pub candidate: Candidate,
    pub runs: u32,
    pub pr_bad: u32,
    pub base_bad: u32,
    /// `None` when the time budget ran out first.
    pub decision: Option<Decision>,
}

/// Two builds to re-run candidates on, each with its own prefix,
/// wineserver and (with `base_display`) X display, so runs going on at the
/// same time cannot steal each other's windows or focus.
pub struct Builds {
    pub base: Config,
    pub pr: Config,
    pub base_units: HashMap<String, TestUnit>,
    pub pr_units: HashMap<String, TestUnit>,
}

impl Builds {
    pub fn new(
        template: &Config,
        base_tree: &Path,
        pr_tree: &Path,
        scratch: &Path,
        base_display: Option<std::ffi::OsString>,
    ) -> Result<Self, String> {
        let side =
            |tree: &Path, name: &str| -> Result<(Config, HashMap<String, TestUnit>), String> {
                let mut c = template.clone();
                c.tree = tree.to_path_buf();
                c.wine = tree.join("wine");
                c.scratch = scratch.join(name);
                c.prefix = c.scratch.join("prefix");
                let units = discover::discover(tree)
                    .map_err(|e| format!("{}: {e}", tree.display()))?
                    .into_iter()
                    .map(|u| (u.trial_name(), u))
                    .collect();
                Ok((c, units))
            };
        let (mut base, base_units) = side(base_tree, "confirm-base")?;
        if base_display.is_some() {
            base.display = base_display;
        }
        let (pr, pr_units) = side(pr_tree, "confirm-pr")?;
        Ok(Builds {
            base,
            pr,
            base_units,
            pr_units,
        })
    }
}

/// Re-runs each candidate on both builds until [`decide`] settles it or
/// `budget` runs out. Runs on the two builds go in parallel.
pub fn confirm(
    base: &Baseline,
    builds: &Builds,
    map: &dyn SiteMap,
    candidates: Vec<Candidate>,
    budget: Duration,
    log: &mut dyn FnMut(&str),
) -> Result<Vec<Confirmed>, String> {
    run::ensure_prefix(&builds.base)?;
    run::ensure_prefix(&builds.pr)?;
    let start = Instant::now();
    let mut out = Vec::new();
    for c in candidates {
        let mut done = Confirmed {
            candidate: c.clone(),
            runs: 0,
            pr_bad: 0,
            base_bad: 0,
            decision: None,
        };
        let pr_unit = builds.pr_units.get(&c.trial);
        let base_unit = builds.base_units.get(&c.trial);
        let Some(pr_unit) = pr_unit else {
            return Err(format!("{}: not in the PR build", c.trial));
        };
        let Some(base_unit) = base_unit else {
            // A trial main does not have: it must pass on its own.
            done.runs = 0;
            done.decision = Some(Decision::Reject);
            log(&format!("{}: new test file and it does not pass", c.trial));
            out.push(done);
            continue;
        };
        let mut target = FIRST_ROUND;
        loop {
            while done.runs < target {
                if start.elapsed() >= budget {
                    break;
                }
                let (pr_rec, base_rec) = thread::scope(|s| {
                    let pr = s.spawn(|| run::run_unit_record(&builds.pr, pr_unit).map(|r| r.0));
                    let base =
                        s.spawn(|| run::run_unit_record(&builds.base, base_unit).map(|r| r.0));
                    (pr.join().unwrap(), base.join().unwrap())
                });
                let (pr_rec, base_rec) = (pr_rec?, base_rec?);
                done.runs += 1;
                let seen = base.trials.get(&c.trial);
                let pr_signals = signals(&pr_rec, seen, &|s| map_site(map, &c.trial, s));
                let base_signals = signals(&base_rec, seen, &|s| s.to_owned());
                done.pr_bad += c.shown_by(&pr_signals) as u32;
                done.base_bad += c.shown_by(&base_signals) as u32;
            }
            if done.runs < target {
                break; // out of time
            }
            match decide(done.runs, done.pr_bad, done.base_bad) {
                Decision::More => target = SECOND_ROUND,
                d => {
                    done.decision = Some(d);
                    break;
                }
            }
        }
        log(&format!(
            "{}: PR {}/{} vs main {}/{} -> {}",
            c.trial,
            done.pr_bad,
            done.runs,
            done.base_bad,
            done.runs,
            match done.decision {
                Some(Decision::Reject) => "regression",
                Some(_) => "not attributable to the PR",
                None => "out of time",
            }
        ));
        out.push(done);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(trial: &str, state: State, sites: &[(&str, u32)]) -> Record {
        Record {
            trial: trial.into(),
            state,
            executed: 10,
            todo: 0,
            skipped: 0,
            failures: sites.iter().map(|s| s.1).sum(),
            fail_sites: sites.iter().map(|(s, n)| (s.to_string(), *n)).collect(),
            skip_sites: BTreeSet::new(),
            duration_ms: 0,
        }
    }

    fn baseline(runs: &[&[Record]]) -> Baseline {
        let mut b = Baseline::default();
        for run in runs {
            b.add_run(run.iter());
        }
        b
    }

    fn pr(records: Vec<Record>) -> BTreeMap<String, Record> {
        records.into_iter().map(|r| (r.trial.clone(), r)).collect()
    }

    fn sigs(b: &Baseline, r: Record) -> BTreeSet<Signal> {
        let c = compare(b, &pr(vec![r]), &SameSources);
        c.candidates.into_iter().flat_map(|c| c.signals).collect()
    }

    #[test]
    fn inside_the_envelope_of_main_runs_is_not_a_candidate() {
        let b = baseline(&[
            &[rec("a", State::Pass, &[])],
            &[rec("a", State::Fail, &[("a.c:1", 1)])],
        ]);
        assert!(sigs(&b, rec("a", State::Fail, &[("a.c:1", 1)])).is_empty());
        assert!(sigs(&b, rec("a", State::Pass, &[])).is_empty());
    }

    #[test]
    fn each_signal() {
        let b = baseline(&[&[rec("a", State::Fail, &[("a.c:1", 2)])]]);
        assert_eq!(
            sigs(&b, rec("a", State::Fail, &[("a.c:1", 2), ("a.c:2", 1)])),
            BTreeSet::from([Signal::NewSite("a.c:2".into()), Signal::MoreFailures])
        );
        assert_eq!(
            sigs(&b, rec("a", State::Fail, &[("a.c:1", 5)])),
            BTreeSet::from([Signal::MoreHits("a.c:1".into()), Signal::MoreFailures])
        );
        let mut r = rec("a", State::Fail, &[("a.c:1", 2)]);
        r.executed = 3;
        r.todo = 1;
        r.skip_sites.insert("a.c:9".into());
        assert_eq!(
            sigs(&b, r),
            BTreeSet::from([
                Signal::FewerExecuted,
                Signal::MoreTodo,
                Signal::NewSkip("a.c:9".into())
            ])
        );
        assert!(sigs(&b, rec("a", State::Crash, &[])).contains(&Signal::State(State::Crash)));
    }

    #[test]
    fn one_bad_main_run_does_not_excuse_a_crash_or_timeout() {
        let b = baseline(&[
            &[rec("a", State::Pass, &[])],
            &[rec("a", State::Timeout, &[])],
        ]);
        assert_eq!(
            sigs(&b, rec("a", State::Timeout, &[])),
            BTreeSet::from([Signal::State(State::Timeout)])
        );
        // But a pass/fail flip is judged by sites, which the union covers.
        let b = baseline(&[
            &[rec("a", State::Pass, &[])],
            &[rec("a", State::Fail, &[("a.c:1", 1)])],
        ]);
        assert!(sigs(&b, rec("a", State::Fail, &[("a.c:1", 1)])).is_empty());
    }

    #[test]
    fn missing_and_new_trials() {
        let b = baseline(&[&[rec("a", State::Pass, &[]), rec("gone", State::Pass, &[])]]);
        let c = compare(
            &b,
            &pr(vec![
                rec("a", State::Pass, &[]),
                rec("new", State::Fail, &[("n.c:1", 1)]),
            ]),
            &SameSources,
        );
        assert_eq!(c.missing, ["gone"]);
        assert_eq!(c.candidates.len(), 1);
        assert_eq!(c.candidates[0].trial, "new");
    }

    #[test]
    fn confirm_matches_only_the_candidates_own_signals() {
        let c = Candidate {
            trial: "a".into(),
            signals: BTreeSet::from([Signal::NewSite("a.c:2".into()), Signal::State(State::Crash)]),
        };
        // Main failing somewhere else does not count as "main shows it too".
        assert!(!c.shown_by(&BTreeSet::from([Signal::NewSite("a.c:3".into())])));
        assert!(c.shown_by(&BTreeSet::from([Signal::NewSite("a.c:2".into())])));
        assert!(c.shown_by(&BTreeSet::from([Signal::State(State::Timeout)])));
        assert!(!c.shown_by(&BTreeSet::from([Signal::State(State::Fail)])));
    }

    #[test]
    fn escapes_need_every_new_run() {
        let parent = baseline(&[&[rec("a", State::Pass, &[]), rec("b", State::Pass, &[])]]);
        let bad = pr(vec![
            rec("a", State::Fail, &[("a.c:1", 1)]),
            rec("b", State::Pass, &[]),
        ]);
        let flaky = pr(vec![
            rec("a", State::Fail, &[("a.c:1", 1)]),
            rec("b", State::Fail, &[("b.c:1", 1)]),
        ]);
        let e = escapes(&parent, &[bad.clone(), flaky, bad]);
        assert_eq!(e.keys().collect::<Vec<_>>(), ["a"]);
    }

    #[test]
    fn line_map_follows_inserted_lines() {
        let m = line_map("a\nb\nc\n", "a\nNEW\nb\nc\n");
        assert_eq!(m.get(&1), Some(&1));
        assert_eq!(m.get(&2), None);
        assert_eq!(m.get(&3), Some(&2));
        assert_eq!(m.get(&4), Some(&3));
    }

    #[test]
    fn decisions() {
        assert_eq!(decide(5, 5, 0), Decision::Reject);
        assert_eq!(decide(5, 0, 0), Decision::Clear);
        assert_eq!(decide(5, 0, 3), Decision::Clear);
        assert_eq!(decide(5, 4, 0), Decision::More);
        assert_eq!(decide(5, 5, 1), Decision::More);
        // A deterministic break on an already flaky trial still rejects.
        assert_eq!(decide(20, 20, 4), Decision::Reject);
        // Same rate on both builds clears.
        assert_eq!(decide(20, 5, 4), Decision::Clear);
        assert_eq!(decide(20, 12, 3), Decision::Reject);
        // Never seen on main, reproduced twice on the PR: a new flake.
        assert_eq!(decide(20, 2, 0), Decision::Reject);
        assert_eq!(decide(20, 1, 0), Decision::Clear);
    }

    #[test]
    fn fisher_matches_known_values() {
        // 5/5 vs 0/5: 1 / C(10,5) = 1/252.
        assert!((fisher_greater(5, 5, 0, 5) - 1.0 / 252.0).abs() < 1e-12);
        assert!(fisher_greater(3, 10, 3, 10) > 0.5);
    }
}
