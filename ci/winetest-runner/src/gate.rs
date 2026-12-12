//! The merge gate: does a PR build fail Wine's conformance tests in any way
//! main's build does not?
//!
//! The baseline is not a file in the tree. It is main's own results for the
//! PR's base commit: [`Baseline`] merges several full runs of main's build
//! into the envelope of what each test file did there: its states, failing
//! sites and how often each failed, failure, executed and todo counts, and
//! skips. A run outside that envelope raises [`Signal`]s, and a PR run with
//! any signal is a *candidate*.
//!
//! A candidate is only a suspicion: main's runs differ from each other, so
//! one more run of anything lands outside the envelope of three somewhere.
//! It is settled by *replays*: the candidate's whole shard run again on
//! both builds, exactly as the suite runs it ([`Pair`]). The PR is blamed
//! only when its build shows the candidate's signals more often than
//! main's does, replay for replay ([`decide`]). The verdict is a pure
//! function of records ([`assess`]). Nothing in here knows any test by
//! name: every rule applies to every trial alike.
//!
//! A run that crashed or timed out stopped somewhere, and says nothing
//! about the checks after that point. So main's runs bound what a PR run
//! may do only as far as they got ([`Signal::is_reach`]):
//!
//! - A *failing* check is evidence against the build that printed it,
//!   wherever it is. A PR run that fails a check no main run showed is
//!   blamed for it even if no main run got that far: nothing shows that
//!   main fails it too, and once merged it would be main's baseline.
//! - A todo check or a skip is not a failure. It only says the run got to
//!   that line, so it counts against a PR only when compared with main
//!   runs that finished. Where none did, the file is reported as newly
//!   finished and its todo and skips become main's baseline at the merge.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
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

    /// Whether any run got to the end of the test file.
    pub fn any_finished(&self) -> bool {
        self.states.keys().any(|s| finished(*s))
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

impl Signal {
    /// A signal that says how far a run got, not that a check failed: a
    /// todo check or a skip that main's runs did not show. A run that
    /// stopped early (crash, timeout) shows fewer of these whatever its
    /// build would do with the rest of the file, so only a run that
    /// finished can show that main does not have them.
    ///
    /// Failures are not like this on purpose. A failing check main never
    /// showed is held against the PR even when main never got that far.
    pub fn is_reach(&self) -> bool {
        matches!(self, Signal::NewSkip(_) | Signal::MoreTodo)
    }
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
    // This run finished and no main run did: it got further than anything
    // it is being compared with.
    let further = finished(r.state) && !seen.any_finished();
    // Failures main's runs account for line by line: the failure count
    // itself comes from the summary line, which a run that did not finish
    // never printed.
    let mut shown_on_main = 0;
    for (site, &hits) in &r.fail_sites {
        let site = map(site);
        match seen.fail_sites.get(&site) {
            None => out.insert(Signal::NewSite(site)),
            Some(s) if hits > s.max_hits => out.insert(Signal::MoreHits(site)),
            Some(_) => {
                shown_on_main += hits;
                false
            }
        };
    }
    let max_failures = if further {
        seen.max_failures.max(shown_on_main)
    } else {
        seen.max_failures
    };
    if r.failures > max_failures {
        out.insert(Signal::MoreFailures);
    }
    // See `Signal::is_reach`.
    if !further {
        for site in &r.skip_sites {
            let site = map(site);
            if !seen.skip_sites.contains(&site) {
                out.insert(Signal::NewSkip(site));
            }
        }
        if r.todo > seen.max_todo {
            out.insert(Signal::MoreTodo);
        }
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

    /// The test directory of a trial in a tree that is not built (a plain
    /// checkout has no test executables to discover): the layout
    /// [`discover`] reads, from the trial's module.
    fn source_dir(&self, trial: &str) -> Option<PathBuf> {
        let module = trial.split("::").nth(1)?;
        ["dlls", "programs"]
            .iter()
            .map(|top| Path::new(top).join(module).join("tests"))
            .find(|dir| self.pr_tree.join(dir).is_dir())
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
        let Some(dir) = self
            .test_dirs
            .get(trial)
            .cloned()
            .or_else(|| self.source_dir(trial))
        else {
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

/// A trial whose PR run raised signals. Either all of them are reach
/// signals ([`Signal::is_reach`]) or none is: the two kinds are settled
/// against different main runs, so a trial that raised both is two
/// candidates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub trial: String,
    pub signals: BTreeSet<Signal>,
}

impl Candidate {
    /// Whether only a main run that finished can show that main does not
    /// do this.
    pub fn is_reach(&self) -> bool {
        self.signals.iter().all(Signal::is_reach)
    }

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
        let (reach, failing): (BTreeSet<_>, BTreeSet<_>) =
            signals.into_iter().partition(Signal::is_reach);
        for signals in [failing, reach] {
            if !signals.is_empty() {
                out.candidates.push(Candidate {
                    trial: trial.clone(),
                    signals,
                });
            }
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

/// Replays of a shard on each build before a verdict: a first look, and
/// the most that are ever run.
pub const FIRST_ROUND: u32 = 5;
pub const SECOND_ROUND: u32 = 20;
/// One-sided Fisher exact p-value below which the PR is blamed.
pub const P_REJECT: f64 = 0.01;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Reject,
    Clear,
    /// Not settled yet: replay more.
    More,
}

/// The verdict on `pr_bad` of `n` PR replays against `base_bad` of `n`
/// main replays showing the problem. One rule at every `n`:
///
/// - Reject when a one-sided Fisher exact test says the PR build shows it
///   more often than main's, at [`P_REJECT`]. 5 of 5 against 0 of 5 is
///   p = 0.004, so a deterministic regression rejects on the first look.
/// - Clear when the first look never reproduced it on the PR build, or
///   when all [`SECOND_ROUND`] replays are in and the test does not reject.
/// - Otherwise replay more.
///
/// There is no shortcut for "main never showed it": 2 of 20 against 0 of
/// 20 is what a test that fails one run in fifteen does on identical
/// builds one time in ten. The tests hold this rule to a false-block rate
/// under 1% at every flake rate.
pub fn decide(n: u32, pr_bad: u32, base_bad: u32) -> Decision {
    decide_observed(n, pr_bad, n, base_bad)
}

/// [`decide`] when only `base_n` of main's `n` replays could have shown
/// the problem (the others stopped before they could: see
/// [`Signal::is_reach`]). The same rule, with main's rate taken over the
/// replays that count. With none, nothing says main does it less often
/// than the PR, so the PR is not blamed.
pub fn decide_observed(n: u32, pr_bad: u32, base_n: u32, base_bad: u32) -> Decision {
    if fisher_greater(pr_bad, n, base_bad, base_n) < P_REJECT {
        Decision::Reject
    } else if n >= SECOND_ROUND || (n >= FIRST_ROUND && pr_bad == 0) {
        Decision::Clear
    } else {
        Decision::More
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

/// One replay: a whole shard run once on each build, the way the suite
/// runs it (same test files one after another, one fresh prefix shared by
/// all of them), one build after the other on the same machine.
///
/// A candidate is never re-run on its own. What a test file does depends
/// on what ran before it in the same prefix, so a re-run
/// in isolation answers a different question: it cannot reproduce a
/// failure that needs the neighbours (and so would clear a real
/// regression), and it fails in ways the suite never does.
#[derive(Debug, Clone, Default)]
pub struct Pair {
    pub pr: BTreeMap<String, Record>,
    pub base: BTreeMap<String, Record>,
}

/// Where one candidate stands after the replays so far.
#[derive(Debug, Clone)]
pub struct Confirmed {
    pub candidate: Candidate,
    pub runs: u32,
    pub pr_bad: u32,
    pub base_bad: u32,
    /// Main's replays that could have shown the candidate: all of them,
    /// except that for a reach candidate only those that finished.
    pub base_runs: u32,
    /// `None`: not settled by the replays so far.
    pub decision: Option<Decision>,
}

impl Confirmed {
    /// Replays still needed to settle this candidate.
    pub fn needed(&self) -> u32 {
        match self.decision {
            Some(_) => 0,
            None if self.runs < FIRST_ROUND => FIRST_ROUND - self.runs,
            None => SECOND_ROUND.saturating_sub(self.runs),
        }
    }
}

/// Counts, over `pairs`, the replays in which each build showed one of
/// the candidate's signals, and decides.
pub fn judge(
    base: &Baseline,
    map: &dyn SiteMap,
    candidate: &Candidate,
    pairs: &[Pair],
) -> Result<Confirmed, String> {
    let mut done = Confirmed {
        candidate: candidate.clone(),
        runs: 0,
        pr_bad: 0,
        base_bad: 0,
        base_runs: 0,
        decision: None,
    };
    let trial = &candidate.trial;
    let Some(seen) = base.trials.get(trial) else {
        // A test file main does not have: it must pass on its own.
        done.decision = Some(Decision::Reject);
        return Ok(done);
    };
    for pair in pairs {
        let record = |side: &BTreeMap<String, Record>, name: &str| {
            side.get(trial)
                .cloned()
                .ok_or(format!("{trial}: no record in a replay of {name}'s build"))
        };
        let (pr, main) = (record(&pair.pr, "the PR")?, record(&pair.base, "main")?);
        done.runs += 1;
        let pr_signals = signals(&pr, Some(seen), &|s| map_site(map, trial, s));
        let base_signals = signals(&main, Some(seen), &|s| s.to_owned());
        done.pr_bad += candidate.shown_by(&pr_signals) as u32;
        let base_shows = candidate.shown_by(&base_signals);
        // A main replay that stopped early has not shown that main lacks
        // a todo or a skip. It has shown nothing about them.
        if base_shows || finished(main.state) || !candidate.is_reach() {
            done.base_runs += 1;
            done.base_bad += base_shows as u32;
        }
    }
    done.decision = match decide_observed(done.runs, done.pr_bad, done.base_runs, done.base_bad) {
        Decision::More => None,
        d => Some(d),
    };
    Ok(done)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    Block,
    /// Candidates remain that the replays so far do not settle.
    More,
}

/// The gate's whole view of a PR: a pure function of records.
#[derive(Debug, Default)]
pub struct Assessment {
    pub compared: usize,
    /// Trials main ran that the PR did not.
    pub missing: Vec<String>,
    /// Every candidate with the shard it ran in.
    pub judged: Vec<(String, Confirmed)>,
    /// Test files that finished in the PR's run where no main run did.
    /// Their failures are judged like any other; their todo checks and
    /// skips have nothing to be compared with and are reported instead.
    pub newly_finished: Vec<NewlyFinished>,
}

/// What a PR run did in a test file no main run got to the end of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewlyFinished {
    pub trial: String,
    pub executed: u32,
    pub todo: u32,
    pub skips: usize,
}

impl Assessment {
    pub fn verdict(&self) -> Verdict {
        let decisions = || self.judged.iter().map(|(_, c)| c.decision);
        if !self.missing.is_empty() || decisions().any(|d| d == Some(Decision::Reject)) {
            Verdict::Block
        } else if decisions().any(|d| d.is_none()) {
            Verdict::More
        } else {
            Verdict::Pass
        }
    }

    /// Per shard with unsettled candidates, how many more replays settle
    /// the one that needs most.
    pub fn needed(&self) -> BTreeMap<String, u32> {
        let mut out = BTreeMap::new();
        for (shard, c) in &self.judged {
            if c.needed() > 0 {
                let n = out.entry(shard.clone()).or_insert(0);
                *n = c.needed().max(*n);
            }
        }
        out
    }
}

/// Replay jobs CI runs at a time: what fits beside a PR's other jobs in
/// the 20 an account may run at once.
pub const REPLAY_MACHINES: usize = 16;

/// One CI job of a replay round: `pairs` replays of `shard` on each build.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReplayJob {
    pub shard: String,
    /// Numbered from 1 within the shard.
    pub job: u32,
    pub pairs: u32,
}

/// Shares `machines` jobs out over the shards that need replays (`needed`,
/// from [`Assessment::needed`]), so that the round is as short as they can
/// make it. A machine runs one test file at a time, so a job takes its
/// shard's running time (`cost`: any unit, here the first run's) times the
/// replays it is given, and the round takes as long as its longest job.
/// Every shard gets a job; each further machine goes to the shard whose
/// jobs are longest, and no shard gets more jobs than it needs replays.
/// With more shards than machines, the jobs queue.
pub fn replay_jobs(
    needed: &BTreeMap<String, u32>,
    cost: &BTreeMap<String, u64>,
    machines: usize,
) -> Vec<ReplayJob> {
    let mut jobs: BTreeMap<&String, u32> = needed
        .iter()
        .filter(|(_, n)| **n > 0)
        .map(|(shard, _)| (shard, 1))
        .collect();
    let longest = |shard: &String, jobs: u32| {
        cost.get(shard).copied().unwrap_or(0).max(1) * u64::from(needed[shard].div_ceil(jobs))
    };
    while (jobs.values().sum::<u32>() as usize) < machines {
        let Some(shard) = jobs
            .iter()
            .filter(|(shard, n)| **n < needed[**shard])
            .max_by_key(|(shard, n)| (longest(shard, **n), std::cmp::Reverse(**shard)))
            .map(|(shard, _)| *shard)
        else {
            break;
        };
        *jobs.get_mut(shard).unwrap() += 1;
    }
    let mut out = Vec::new();
    for (shard, n) in jobs {
        let (each, extra) = (needed[shard] / n, needed[shard] % n);
        for job in 1..=n {
            out.push(ReplayJob {
                shard: shard.clone(),
                job,
                pairs: each + u32::from(job <= extra),
            });
        }
    }
    out
}

/// Judges a PR from records alone: its first full run (`first`, by shard)
/// against main's baseline, then every candidate against the replays of
/// its shard. Nothing is run here, so the same inputs always give the same
/// verdict, and CI can fan the replays out over as many machines as it
/// likes.
pub fn assess(
    base: &Baseline,
    first: &BTreeMap<String, BTreeMap<String, Record>>,
    replays: &BTreeMap<String, Vec<Pair>>,
    map: &dyn SiteMap,
) -> Result<Assessment, String> {
    let mut all = BTreeMap::new();
    let mut shard_of = HashMap::new();
    for (shard, records) in first {
        for (trial, r) in records {
            if all.insert(trial.clone(), r.clone()).is_some() {
                return Err(format!("{trial}: in more than one shard"));
            }
            shard_of.insert(trial.clone(), shard.clone());
        }
    }
    let cmp = compare(base, &all, map);
    let newly_finished = all
        .iter()
        .filter(|(trial, r)| {
            let seen = base.trials.get(*trial);
            finished(r.state) && seen.is_some_and(|s| !s.any_finished())
        })
        .map(|(trial, r)| NewlyFinished {
            trial: trial.clone(),
            executed: r.executed,
            todo: r.todo,
            skips: r.skip_sites.len(),
        })
        .collect();
    let mut out = Assessment {
        compared: cmp.compared,
        missing: cmp.missing,
        judged: Vec::new(),
        newly_finished,
    };
    for c in cmp.candidates {
        let shard = shard_of[&c.trial].clone();
        let pairs = replays.get(&shard).map_or(&[][..], Vec::as_slice);
        let done = judge(base, map, &c, pairs)?;
        out.judged.push((shard, done));
    }
    Ok(out)
}

/// Two builds to replay on this machine, for the canaries and for trying
/// the gate by hand. (CI replays shards with `ci/replay-shard.sh` and
/// judges the records with [`assess`].)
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

    /// Replay number `n`: a full run of each build, alternating which
    /// goes first.
    fn replay(&self, n: usize) -> Result<Pair, String> {
        let tag = format!("replay-{n}");
        let pr = || full_run(&self.pr, &self.pr_units, &tag);
        let base = || full_run(&self.base, &self.base_units, &tag);
        if n.is_multiple_of(2) {
            let pr = pr()?;
            Ok(Pair { pr, base: base()? })
        } else {
            let base = base()?;
            Ok(Pair { pr: pr()?, base })
        }
    }
}

/// One full run of a build on this machine: every test file, in order,
/// sharing one fresh prefix (under `<scratch>/<tag>`) that is thrown away
/// afterwards.
pub fn full_run(
    config: &Config,
    units: &HashMap<String, TestUnit>,
    tag: &str,
) -> Result<BTreeMap<String, Record>, String> {
    let mut c = config.clone();
    c.scratch = config.scratch.join(tag);
    c.prefix = c.scratch.join("prefix");
    run::ensure_prefix(&c)?;
    let mut names: Vec<&String> = units.keys().collect();
    names.sort();
    let mut out = BTreeMap::new();
    for name in names {
        let (record, _) = run::run_unit_record(&c, &units[name])?;
        out.insert(name.clone(), record);
    }
    let _ = fs::remove_dir_all(&c.scratch);
    Ok(out)
}

/// Replays both builds until every candidate is settled or `budget` runs
/// out, which leaves the rest undecided. Kept, with [`Builds`], in the
/// shape the first gate's canaries call: pr.yml runs the base commit's
/// canaries against a PR's gate, and they came before [`local`].
pub fn confirm(
    base: &Baseline,
    builds: &Builds,
    map: &dyn SiteMap,
    candidates: Vec<Candidate>,
    budget: Duration,
    log: &mut dyn FnMut(&str),
) -> Result<Vec<Confirmed>, String> {
    let start = Instant::now();
    let mut pairs = Vec::new();
    loop {
        let judged = candidates
            .iter()
            .map(|c| judge(base, map, c, &pairs))
            .collect::<Result<Vec<_>, _>>()?;
        let needed = judged.iter().map(Confirmed::needed).max().unwrap_or(0);
        let rejected = judged.iter().any(|c| c.decision == Some(Decision::Reject));
        if needed == 0 || rejected || start.elapsed() >= budget {
            for c in &judged {
                log(&describe(c));
            }
            return Ok(judged);
        }
        for _ in 0..needed {
            pairs.push(builds.replay(pairs.len())?);
        }
    }
}

/// One line on a candidate, for logs.
pub fn describe(c: &Confirmed) -> String {
    format!(
        "{}: PR {}/{} vs main {}/{} -> {}",
        c.candidate.trial,
        c.pr_bad,
        c.runs,
        c.base_bad,
        c.base_runs,
        match c.decision {
            Some(Decision::Reject) => "regression",
            Some(_) => "not attributable to the PR",
            None => "not settled",
        }
    )
}

/// The whole gate on two trees on this machine, as CI runs it: a baseline
/// of `main_runs` full runs of main's build, one full run of the PR's,
/// then replays of both until the verdict is in. This is the canaries'
/// only way in, so that they keep describing the gate whatever its insides
/// become: two trees in, a verdict out.
pub fn local(
    template: &Config,
    base_tree: &Path,
    pr_tree: &Path,
    scratch: &Path,
    main_runs: u32,
) -> Result<Assessment, String> {
    let builds = Builds::new(template, base_tree, pr_tree, scratch, None)?;
    let mut baseline = Baseline::default();
    for i in 0..main_runs {
        let run = full_run(&builds.base, &builds.base_units, &format!("main-{i}"))?;
        baseline.add_run(run.values());
    }
    let first = full_run(&builds.pr, &builds.pr_units, "first")?;
    let pr_units = discover::discover(pr_tree).map_err(|e| e.to_string())?;
    let map = TreeSiteMap::new(base_tree, pr_tree, &pr_units);
    let first = BTreeMap::from([(String::new(), first)]);
    let mut replays = BTreeMap::from([(String::new(), Vec::new())]);
    loop {
        let a = assess(&baseline, &first, &replays, &map)?;
        if a.verdict() != Verdict::More {
            return Ok(a);
        }
        let pairs = replays.get_mut("").unwrap();
        for _ in 0..a.needed().values().copied().max().unwrap_or(0) {
            pairs.push(builds.replay(pairs.len())?);
        }
    }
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

    fn jobs_for(needed: &[(&str, u32)], cost: &[(&str, u64)], machines: usize) -> Vec<ReplayJob> {
        let needed = needed.iter().map(|(s, n)| (s.to_string(), *n)).collect();
        let cost = cost.iter().map(|(s, n)| (s.to_string(), *n)).collect();
        replay_jobs(&needed, &cost, machines)
    }

    /// (jobs, replays in all, replays in its longest job) of `shard`.
    fn share(jobs: &[ReplayJob], shard: &str) -> (usize, u32, u32) {
        let pairs: Vec<u32> = jobs
            .iter()
            .filter(|j| j.shard == shard)
            .map(|j| j.pairs)
            .collect();
        (
            pairs.len(),
            pairs.iter().sum(),
            pairs.iter().copied().max().unwrap_or(0),
        )
    }

    #[test]
    fn replay_jobs_give_every_shard_exactly_the_replays_it_needs() {
        let cost = [("1", 300), ("2", 100), ("3", 450), ("4", 0)];
        for machines in [0, 1, 3, 4, 7, 16, 100] {
            for needed in [
                vec![("1", 5), ("2", 5), ("3", 5), ("4", 5)],
                vec![("1", 15), ("3", 2)],
                vec![("2", 14), ("3", 15), ("4", 1), ("5", 3)],
                vec![("3", 20)],
            ] {
                let jobs = jobs_for(&needed, &cost, machines);
                for (shard, n) in &needed {
                    let (count, pairs, _) = share(&jobs, shard);
                    assert_eq!(pairs, *n, "{shard} of {needed:?} on {machines}");
                    assert!(count >= 1 && count as u32 <= *n);
                }
                assert_eq!(
                    jobs.iter().map(|j| j.pairs).sum::<u32>(),
                    needed.iter().map(|n| n.1).sum::<u32>()
                );
                assert!(jobs.iter().all(|j| j.pairs > 0));
                assert!(jobs.len() <= machines.max(needed.len()));
                let mut ids: Vec<_> = jobs.iter().map(|j| (&j.shard, j.job)).collect();
                ids.dedup();
                assert_eq!(ids.len(), jobs.len(), "job numbers are unique in a shard");
            }
        }
        assert!(jobs_for(&[], &cost, 16).is_empty());
        assert!(jobs_for(&[("1", 0)], &cost, 16).is_empty());
    }

    #[test]
    fn replay_jobs_use_every_machine_and_put_them_where_the_time_is() {
        // One shard: a machine per replay, and no more than that.
        let jobs = jobs_for(&[("1", 5)], &[("1", 300)], 16);
        assert_eq!(share(&jobs, "1"), (5, 5, 1));
        // A shard three times as long gets about three times the machines,
        // so that neither's jobs hold the round up.
        let jobs = jobs_for(&[("1", 15), ("2", 15)], &[("1", 300), ("2", 100)], 16);
        assert_eq!(jobs.len(), 16);
        let (long, short) = (share(&jobs, "1"), share(&jobs, "2"));
        assert!(long.0 >= 10, "{jobs:?}");
        let (long, short) = (300 * long.2, 100 * short.2);
        assert!(long.max(short) <= 600, "{jobs:?}");
        // Against an even split's 300 * 2 and 100 * 2: no worse; and far
        // better than one job per shard.
        assert!(long.max(short) < 300 * 15);
        // More shards than machines: one job each, and they queue.
        let needed: Vec<(String, u32)> = (0..20).map(|i| (i.to_string(), 5)).collect();
        let needed: Vec<(&str, u32)> = needed.iter().map(|(s, n)| (s.as_str(), *n)).collect();
        assert_eq!(jobs_for(&needed, &[], 16).len(), 20);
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
        assert_eq!(decide(0, 0, 0), Decision::More);
        assert_eq!(decide(5, 5, 0), Decision::Reject);
        assert_eq!(decide(5, 0, 0), Decision::Clear);
        assert_eq!(decide(5, 0, 3), Decision::Clear);
        assert_eq!(decide(5, 4, 0), Decision::More);
        assert_eq!(decide(5, 5, 1), Decision::More);
        // A first look cut short settles nothing.
        assert_eq!(decide(3, 0, 0), Decision::More);
        assert_eq!(decide(3, 3, 0), Decision::More);
        // A deterministic break on an already flaky trial still rejects.
        assert_eq!(decide(20, 20, 4), Decision::Reject);
        // Same rate on both builds clears.
        assert_eq!(decide(20, 5, 4), Decision::Clear);
        assert_eq!(decide(20, 12, 3), Decision::Reject);
        // Never on main in 20 replays and often on the PR: a new flake.
        assert_eq!(decide(20, 7, 0), Decision::Reject);
        // Twice in 20 against never is what identical builds do; see
        // `no_flake_rate_blocks_identical_builds`.
        assert_eq!(decide(20, 2, 0), Decision::Clear);
    }

    fn binomial(n: u32, k: u32, p: f64) -> f64 {
        let ln_choose = ln_fact(n) - ln_fact(k) - ln_fact(n - k);
        (ln_choose + k as f64 * p.ln() + (n - k) as f64 * (1.0 - p).ln()).exp()
    }

    /// `decide` for every pair of counts out of `n`, indexed `[pr][main]`.
    fn decisions_at(n: u32) -> Vec<Vec<Decision>> {
        (0..=n)
            .map(|a| (0..=n).map(|b| decide(n, a, b)).collect())
            .collect()
    }

    /// The chance the gate ends in Reject for a candidate whose signal
    /// shows in a PR replay with probability `p` and in a main replay with
    /// probability `q`, when the first look comes after `n1` replays and
    /// the last after [`SECOND_ROUND`]. Exact.
    fn reject_probability(n1: u32, p: f64, q: f64) -> f64 {
        let n2 = SECOND_ROUND - n1;
        let (first, last) = (decisions_at(n1), decisions_at(SECOND_ROUND));
        let pmf =
            |n: u32, rate: f64| -> Vec<f64> { (0..=n).map(|k| binomial(n, k, rate)).collect() };
        let (pa1, pb1, pa2, pb2) = (pmf(n1, p), pmf(n1, q), pmf(n2, p), pmf(n2, q));
        let mut total = 0.0;
        for a in 0..=n1 as usize {
            for b in 0..=n1 as usize {
                let seen = pa1[a] * pb1[b];
                match first[a][b] {
                    Decision::Reject => total += seen,
                    Decision::Clear => {}
                    Decision::More => {
                        for a2 in 0..=n2 as usize {
                            for b2 in 0..=n2 as usize {
                                if last[a + a2][b + b2] == Decision::Reject {
                                    total += seen * pa2[a2] * pb2[b2];
                                }
                            }
                        }
                    }
                }
            }
        }
        total
    }

    /// The class behind the first real run of the gate: a test that fails
    /// now and then on main, at whatever rate, must not get a PR blocked
    /// when the PR's build fails it at the same rate. Whatever the size of
    /// the first round (CI rounds it up to fill its machines).
    #[test]
    fn no_flake_rate_blocks_identical_builds() {
        let rates = [0.001, 0.005]
            .into_iter()
            .chain((1..50).map(|i| i as f64 / 50.0));
        for p in rates {
            for n1 in FIRST_ROUND..SECOND_ROUND {
                let r = reject_probability(n1, p, p);
                assert!(
                    r < P_REJECT,
                    "rate {p}, first look at {n1}: blocked with probability {r}"
                );
            }
        }
    }

    /// And the other side: what the PR build breaks must still block.
    #[test]
    fn regressions_are_rejected() {
        let certain = 1.0 - 1e-12;
        for n1 in FIRST_ROUND..SECOND_ROUND {
            // Deterministic: always when main never does it, and nearly
            // always even when main's own runs do it up to half the time.
            assert!(reject_probability(n1, certain, 1e-12) > 0.999);
            for q in [0.1, 0.3, 0.5] {
                let r = reject_probability(n1, certain, q);
                assert!(r > 0.9, "main rate {q}: rejected with probability {r}");
            }
            // A new failure in half the PR's runs, never on main.
            let r = reject_probability(n1, 0.5, 1e-12);
            assert!(r > 0.9, "new 50% flake: rejected with probability {r}");
        }
    }

    fn finished_rec(trial: &str, todo: u32, skips: &[&str]) -> Record {
        let mut r = rec(trial, State::Pass, &[]);
        r.todo = todo;
        r.skip_sites = skips.iter().map(|s| s.to_string()).collect();
        r
    }

    /// The class behind PR #14's false block: no main run got to the end
    /// of the file, so the todo checks and skips of a PR run that did
    /// have nothing to be compared with.
    #[test]
    fn todo_and_skips_are_not_compared_with_runs_that_did_not_finish() {
        for state in [State::Crash, State::Timeout] {
            let mut stopped = rec("a", state, &[]);
            stopped.executed = 0;
            let b = baseline(&[&[stopped.clone()], &[stopped.clone()]]);
            assert!(sigs(&b, finished_rec("a", 44, &["a.c:9"])).is_empty());
            // One main run that finished is something to compare with.
            let b = baseline(&[&[stopped.clone()], &[finished_rec("a", 40, &[])]]);
            assert_eq!(
                sigs(&b, finished_rec("a", 44, &["a.c:9"])),
                BTreeSet::from([Signal::MoreTodo, Signal::NewSkip("a.c:9".into())])
            );
            // A PR run that did not finish either got no further than main.
            let b = baseline(&[&[stopped.clone()]]);
            let mut r = stopped.clone();
            r.skip_sites.insert("a.c:9".into());
            assert_eq!(
                sigs(&b, r),
                BTreeSet::from([Signal::NewSkip("a.c:9".into())])
            );
        }
    }

    /// The hole that rule must not open: a failing check is held against
    /// the PR even where no main run got far enough to pass or fail it.
    #[test]
    fn failures_where_main_never_got_are_still_signals() {
        let stopped = rec("a", State::Timeout, &[]);
        let b = baseline(&[
            std::slice::from_ref(&stopped),
            std::slice::from_ref(&stopped),
        ]);
        assert_eq!(
            sigs(&b, rec("a", State::Fail, &[("a.c:5", 1)])),
            BTreeSet::from([Signal::NewSite("a.c:5".into()), Signal::MoreFailures])
        );
        // A failure count no printed line accounts for.
        let mut r = rec("a", State::Fail, &[]);
        r.failures = 1;
        assert_eq!(sigs(&b, r), BTreeSet::from([Signal::MoreFailures]));
        // A run that did not finish has no summary line, so no failure
        // count: the failures it printed before stopping are what it had.
        let mut died = rec("a", State::Crash, &[("a.c:3", 2)]);
        died.failures = 0;
        let b = baseline(&[&[died]]);
        assert!(sigs(&b, rec("a", State::Fail, &[("a.c:3", 2)])).is_empty());
        assert_eq!(
            sigs(&b, rec("a", State::Fail, &[("a.c:3", 3)])),
            BTreeSet::from([Signal::MoreHits("a.c:3".into()), Signal::MoreFailures])
        );
        assert_eq!(
            sigs(&b, rec("a", State::Fail, &[("a.c:3", 2), ("a.c:5", 1)])),
            BTreeSet::from([Signal::NewSite("a.c:5".into()), Signal::MoreFailures])
        );
    }

    #[test]
    fn a_trial_with_both_kinds_of_signal_is_two_candidates() {
        let b = baseline(&[&[rec("a", State::Pass, &[])]]);
        let mut r = rec("a", State::Fail, &[("a.c:1", 1)]);
        r.todo = 3;
        let c = compare(&b, &pr(vec![r]), &SameSources);
        assert_eq!(c.candidates.len(), 2);
        assert!(!c.candidates[0].is_reach() && c.candidates[1].is_reach());
        assert_eq!(c.candidates[1].signals, BTreeSet::from([Signal::MoreTodo]));
    }

    fn pairs(n: usize, pr: &Record, main: impl Fn(usize) -> Record) -> Vec<Pair> {
        (0..n)
            .map(|i| Pair {
                pr: BTreeMap::from([(pr.trial.clone(), pr.clone())]),
                base: BTreeMap::from([(pr.trial.clone(), main(i))]),
            })
            .collect()
    }

    /// The same class one layer down: main's replays that stop early say
    /// nothing about todo and skips, and everything about failures.
    #[test]
    fn replays_of_main_that_stop_early_do_not_count_against_reach() {
        let stopped = rec("a", State::Timeout, &[]);
        let b = baseline(&[
            &[finished_rec("a", 40, &[])],
            std::slice::from_ref(&stopped),
        ]);
        let judge_one = |pr: &Record, n: usize, main: &dyn Fn(usize) -> Record| {
            let cmp = compare(
                &b,
                &BTreeMap::from([("a".to_owned(), pr.clone())]),
                &SameSources,
            );
            assert_eq!(cmp.candidates.len(), 1);
            judge(&b, &SameSources, &cmp.candidates[0], &pairs(n, pr, main)).unwrap()
        };
        // More todo in every PR replay; main's never finish. Nothing to
        // compare with: more replays, then not blamed.
        let more_todo = finished_rec("a", 44, &[]);
        let c = judge_one(&more_todo, 5, &|_| stopped.clone());
        assert_eq!((c.pr_bad, c.base_runs, c.decision), (5, 0, None));
        let c = judge_one(&more_todo, 20, &|_| stopped.clone());
        assert_eq!(
            (c.pr_bad, c.base_runs, c.decision),
            (20, 0, Some(Decision::Clear))
        );
        // Main's finish one time in four, with as many todo: same thing.
        let c = judge_one(&more_todo, 20, &|i| {
            if i % 4 == 0 {
                finished_rec("a", 44, &[])
            } else {
                stopped.clone()
            }
        });
        assert_eq!(
            (c.base_bad, c.base_runs, c.decision),
            (5, 5, Some(Decision::Clear))
        );
        // Main's finish one time in four *without* them: the PR added them.
        let c = judge_one(&more_todo, 20, &|i| {
            if i % 4 == 0 {
                finished_rec("a", 40, &[])
            } else {
                stopped.clone()
            }
        });
        assert_eq!(
            (c.base_bad, c.base_runs, c.decision),
            (0, 5, Some(Decision::Reject))
        );
        // A new failing check: main's unfinished replays are no excuse.
        let fails = rec("a", State::Fail, &[("a.c:5", 1)]);
        let c = judge_one(&fails, 5, &|_| stopped.clone());
        assert_eq!(
            (c.pr_bad, c.base_runs, c.decision),
            (5, 5, Some(Decision::Reject))
        );
    }

    /// `no_flake_rate_blocks_identical_builds` for reach candidates: both
    /// builds show the signal at rate `p` when they finish, and main's
    /// replays finish at rate `f` (the PR's always do, which is the worst
    /// case: it is what a PR that fixes a crash or a timeout looks like).
    #[test]
    fn no_flake_rate_blocks_a_build_that_finishes_more_often() {
        let (n1, n2) = (FIRST_ROUND as usize, (SECOND_ROUND - FIRST_ROUND) as usize);
        // `decide_observed` at `n` PR replays, indexed [pr bad][main
        // finished][main bad].
        let table = |n: u32| -> Vec<Vec<Vec<Decision>>> {
            (0..=n)
                .map(|a| {
                    (0..=n)
                        .map(|m| (0..=m).map(|b| decide_observed(n, a, m, b)).collect())
                        .collect()
                })
                .collect()
        };
        let (first, last) = (table(FIRST_ROUND), table(SECOND_ROUND));
        let pmf = |n: usize, rate: f64| -> Vec<f64> {
            (0..=n)
                .map(|k| binomial(n as u32, k as u32, rate))
                .collect()
        };
        for f in [0.1, 0.3, 0.6, 0.9] {
            let (m1, m2) = (pmf(n1, f), pmf(n2, f));
            for p in [0.02, 0.1, 0.25, 0.5, 0.75, 0.9, 0.98] {
                let (pa1, pa2) = (pmf(n1, p), pmf(n2, p));
                // Main's bad count among `m` replays that finished.
                let shown: Vec<Vec<f64>> = (0..=n2).map(|m| pmf(m, p)).collect();
                let mut total = 0.0;
                for a in 0..=n1 {
                    for m in 0..=n1 {
                        for b in 0..=m {
                            let seen = pa1[a] * m1[m] * shown[m][b];
                            match first[a][m][b] {
                                Decision::Reject => total += seen,
                                Decision::Clear => {}
                                Decision::More => {
                                    for a2 in 0..=n2 {
                                        for mm in 0..=n2 {
                                            for b2 in 0..=mm {
                                                if last[a + a2][m + mm][b + b2] == Decision::Reject
                                                {
                                                    total +=
                                                        seen * pa2[a2] * m2[mm] * shown[mm][b2];
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                assert!(
                    total < P_REJECT,
                    "finish rate {f}, flake rate {p}: blocked with probability {total}"
                );
            }
        }
    }

    #[test]
    fn newly_finished_files_are_reported() {
        let stopped = rec("a", State::Timeout, &[]);
        let b = baseline(&[&[stopped, rec("b", State::Pass, &[])]]);
        let first = BTreeMap::from([(
            String::new(),
            pr(vec![
                finished_rec("a", 44, &["a.c:9"]),
                rec("b", State::Pass, &[]),
            ]),
        )]);
        let a = assess(&b, &first, &BTreeMap::new(), &SameSources).unwrap();
        assert_eq!(a.verdict(), Verdict::Pass);
        assert_eq!(
            a.newly_finished,
            [NewlyFinished {
                trial: "a".into(),
                executed: 10,
                todo: 44,
                skips: 1
            }]
        );
    }

    #[test]
    fn fisher_matches_known_values() {
        // 5/5 vs 0/5: 1 / C(10,5) = 1/252.
        assert!((fisher_greater(5, 5, 0, 5) - 1.0 / 252.0).abs() < 1e-12);
        assert!(fisher_greater(3, 10, 3, 10) > 0.5);
    }
}
