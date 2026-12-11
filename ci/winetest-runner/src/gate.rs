//! The merge gate: does a PR build fail Wine's conformance tests in any way
//! main's build does not?
//!
//! The baseline is not a file in the tree. It is main's own results for the
//! PR's base commit: [`Baseline`] merges several full runs of main's build,
//! so a trial's known states and failing sites are the union of what those
//! runs saw. A PR run is compared with it trial by trial and site by site;
//! anything worse is a *candidate*. Candidates are re-run on both builds,
//! side by side, and rejected only when the PR build shows the problem and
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

/// What main's runs saw for one trial.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub runs: u32,
    pub states: BTreeSet<State>,
    pub fail_sites: BTreeSet<String>,
}

impl Seen {
    pub fn worst(&self) -> State {
        self.states.iter().max().copied().unwrap_or(State::Pass)
    }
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
            b.runs += 1;
            for r in records.into_values() {
                let seen = b.trials.entry(r.trial.clone()).or_default();
                seen.runs += 1;
                seen.states.insert(r.state);
                seen.fail_sites.extend(r.fail_sites);
            }
        }
        Ok(b)
    }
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
        let (file, line) = site.rsplit_once(':')?;
        let line: usize = line.parse().ok()?;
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

/// Something the PR run did that main's runs never did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub trial: String,
    /// The worst state main's runs reached (`Pass` for a new trial).
    pub base_worst: State,
    pub pr_state: State,
    /// Failing sites main never showed, in main's line numbers, or the
    /// PR's own `file:line` (prefixed `new:`) for lines the PR wrote.
    pub new_sites: BTreeSet<String>,
}

impl Candidate {
    /// Whether one run of either build shows this candidate's problem. `map`
    /// translates the run's sites to main's numbering (identity for main).
    fn shown_by(&self, r: &Record, map: &dyn Fn(&str) -> String) -> bool {
        r.state > self.base_worst
            || r.fail_sites
                .iter()
                .any(|s| self.new_sites.contains(&map(s)))
    }

    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if self.pr_state > self.base_worst {
            parts.push(format!("{:?} -> {:?}", self.base_worst, self.pr_state).to_lowercase());
        }
        if !self.new_sites.is_empty() {
            let shown: Vec<&str> = self.new_sites.iter().take(5).map(String::as_str).collect();
            let more = self.new_sites.len().saturating_sub(5);
            let mut s = format!("new failing checks: {}", shown.join(", "));
            if more > 0 {
                s.push_str(&format!(" and {more} more"));
            }
            parts.push(s);
        }
        parts.join("; ")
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
        let (base_worst, base_sites) = match base.trials.get(trial) {
            Some(seen) => (seen.worst(), Some(&seen.fail_sites)),
            None => (State::Pass, None),
        };
        let new_sites: BTreeSet<String> = r
            .fail_sites
            .iter()
            .map(|s| map_site(map, trial, s))
            .filter(|s| base_sites.is_none_or(|b| !b.contains(s)))
            .collect();
        if r.state > base_worst || !new_sites.is_empty() {
            out.candidates.push(Candidate {
                trial: trial.clone(),
                base_worst,
                pr_state: r.state,
                new_sites,
            });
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
/// - Second round: one-sided Fisher exact test at [`P_REJECT`].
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
    if fisher_greater(pr_bad, n, base_bad, n) < P_REJECT {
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

/// Two builds to re-run candidates on, each with its own prefix and
/// wineserver so the runs cannot disturb each other.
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
        let (base, base_units) = side(base_tree, "confirm-base")?;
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
                done.pr_bad += c.shown_by(&pr_rec, &|s| map_site(map, &c.trial, s)) as u32;
                done.base_bad += c.shown_by(&base_rec, &|s| s.to_owned()) as u32;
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

    fn rec(trial: &str, state: State, sites: &[&str]) -> Record {
        Record {
            trial: trial.into(),
            state,
            executed: 1,
            todo: 0,
            skipped: 0,
            fail_sites: sites.iter().map(|s| s.to_string()).collect(),
            skip_sites: BTreeSet::new(),
            duration_ms: 0,
        }
    }

    fn baseline(runs: &[&[Record]]) -> Baseline {
        let mut b = Baseline::default();
        for run in runs {
            b.runs += 1;
            for r in *run {
                let seen = b.trials.entry(r.trial.clone()).or_default();
                seen.runs += 1;
                seen.states.insert(r.state);
                seen.fail_sites.extend(r.fail_sites.clone());
            }
        }
        b
    }

    fn pr(records: Vec<Record>) -> BTreeMap<String, Record> {
        records.into_iter().map(|r| (r.trial.clone(), r)).collect()
    }

    #[test]
    fn union_of_base_runs_is_not_a_candidate() {
        let b = baseline(&[
            &[rec("a", State::Pass, &[])],
            &[rec("a", State::Fail, &["a.c:1"])],
        ]);
        let c = compare(
            &b,
            &pr(vec![rec("a", State::Fail, &["a.c:1"])]),
            &SameSources,
        );
        assert!(c.candidates.is_empty());
    }

    #[test]
    fn new_site_in_failing_file_and_worse_state_are_candidates() {
        let b = baseline(&[&[
            rec("a", State::Fail, &["a.c:1"]),
            rec("b", State::Fail, &["b.c:1"]),
        ]]);
        let c = compare(
            &b,
            &pr(vec![
                rec("a", State::Fail, &["a.c:1", "a.c:2"]),
                rec("b", State::Crash, &["b.c:1"]),
            ]),
            &SameSources,
        );
        assert_eq!(c.candidates.len(), 2);
        assert_eq!(
            c.candidates[0].new_sites.iter().collect::<Vec<_>>(),
            ["a.c:2"]
        );
        assert_eq!(c.candidates[1].pr_state, State::Crash);
    }

    #[test]
    fn missing_and_new_trials() {
        let b = baseline(&[&[rec("a", State::Pass, &[]), rec("gone", State::Pass, &[])]]);
        let c = compare(
            &b,
            &pr(vec![
                rec("a", State::Pass, &[]),
                rec("new", State::Fail, &["n.c:1"]),
            ]),
            &SameSources,
        );
        assert_eq!(c.missing, ["gone"]);
        assert_eq!(c.candidates.len(), 1);
        assert_eq!(c.candidates[0].trial, "new");
    }

    #[test]
    fn line_map_follows_inserted_lines() {
        let base = "a\nb\nc\n";
        let pr = "a\nNEW\nb\nc\n";
        let m = line_map(base, pr);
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
    }

    #[test]
    fn fisher_matches_known_values() {
        // 5/5 vs 0/5: 1 / C(10,5) = 1/252.
        assert!((fisher_greater(5, 5, 0, 5) - 1.0 / 252.0).abs() < 1e-12);
        // Equal counts are not significant.
        assert!(fisher_greater(3, 10, 3, 10) > 0.5);
    }
}
