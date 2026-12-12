//! The CI merge gate. See `winetest_runner::gate`.
//!
//! ```text
//! wtgate baseline OUT.json RUN_DIR...
//!     Merge full runs of main's build (directories of records) into a baseline.
//! wtgate escapes --parent P.json RUN_DIR...
//!     Signals every full run of a new main commit raised that its parent's
//!     baseline never showed: regressions that got past the gate. Exit 1 if any.
//! wtgate check --baseline B.json --records DIR --base-tree T --pr-tree T
//!              [--replays DIR] [--plan OUT.json]
//!     Judge a PR from records: its first full run against the baseline,
//!     then each candidate against the replays of its shard on both builds.
//!     Exit 0 (no regression), 1 (blocked) or 2 (error).
//! ```
//!
//! `check` runs nothing. `--records` holds the PR's first run, one
//! directory of records per shard (or records directly: one shard);
//! `--replays` holds `<shard>/<any name>/{pr,base}/`, one pair of record
//! directories per replay (`ci/replay-shard.sh`). The trees are only read
//! for test sources, to follow failing lines through a PR's edits, so plain
//! checkouts do.
//!
//! With `--plan`, candidates the replays so far do not settle are not a
//! failure yet: the file says which shards to replay and how many times
//! more, shared out over CI jobs ([`gate::replay_jobs`]), and the exit
//! code is 0. Without it they block, so a gate that
//! could not get its replays fails closed.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use winetest_runner::discover;
use winetest_runner::gate::{self, Baseline, Decision, Pair, TreeSiteMap, Verdict};
use winetest_runner::record::Record;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("baseline") if args.len() >= 3 => baseline(&args[1], &args[2..]),
        Some("check") => check(&args[1..]),
        Some("escapes") => escapes(&args[1..]),
        _ => Err("usage: wtgate baseline OUT.json RUN_DIR... | wtgate check --baseline B --records DIR --base-tree T --pr-tree T [--replays DIR] [--plan OUT.json] | wtgate escapes --parent P.json RUN_DIR...".into()),
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("wtgate: {e}");
            ExitCode::from(2)
        }
    }
}

fn baseline(out: &str, dirs: &[String]) -> Result<bool, String> {
    let dirs: Vec<PathBuf> = dirs.iter().map(PathBuf::from).collect();
    let b = Baseline::from_runs(&dirs)?;
    let json = serde_json::to_string_pretty(&b).map_err(|e| e.to_string())?;
    fs::write(out, json).map_err(|e| format!("{out}: {e}"))?;
    let failing = b
        .trials
        .values()
        .filter(|s| s.worst() != winetest_runner::record::State::Pass)
        .count();
    let mixed = b.trials.values().filter(|s| s.states.len() > 1).count();
    println!(
        "baseline: {} runs, {} trials, {failing} not always passing, {mixed} intermittent",
        b.runs,
        b.trials.len()
    );
    Ok(true)
}

fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

/// The subdirectories of `dir`, by name, sorted.
fn subdirs(dir: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
        let path = entry.map_err(|e| e.to_string())?.path();
        if path.is_dir() {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            out.push((name.into_owned(), path));
        }
    }
    out.sort();
    Ok(out)
}

/// The PR's first run: records per shard.
fn read_first(dir: &Path) -> Result<BTreeMap<String, BTreeMap<String, Record>>, String> {
    let shards = subdirs(dir)?;
    let mut out = BTreeMap::new();
    if shards.is_empty() {
        out.insert(String::new(), gate::read_records(dir)?);
    }
    for (shard, path) in shards {
        out.insert(shard, gate::read_records(&path)?);
    }
    if out.values().all(BTreeMap::is_empty) {
        return Err(format!("{}: no records", dir.display()));
    }
    Ok(out)
}

/// Every replay under `dir`, per shard. A replay with one side missing or
/// empty is an error: half a comparison must not count as a clean one.
fn read_replays(dir: &Path) -> Result<BTreeMap<String, Vec<Pair>>, String> {
    let mut out = BTreeMap::new();
    for (shard, path) in subdirs(dir)? {
        let mut pairs = Vec::new();
        for (_, replay) in subdirs(&path)? {
            let side = |name: &str| {
                let records = gate::read_records(&replay.join(name))?;
                if records.is_empty() {
                    return Err(format!("{}/{name}: no records", replay.display()));
                }
                Ok(records)
            };
            pairs.push(Pair {
                pr: side("pr")?,
                base: side("base")?,
            });
        }
        out.insert(shard, pairs);
    }
    Ok(out)
}

fn check(args: &[String]) -> Result<bool, String> {
    let need = |name| flag(args, name).ok_or(format!("missing {name}"));
    let base: Baseline =
        serde_json::from_str(&fs::read_to_string(need("--baseline")?).map_err(|e| e.to_string())?)
            .map_err(|e| format!("baseline: {e}"))?;
    if base.runs == 0 || base.trials.is_empty() {
        return Err("empty baseline".into());
    }
    let first = read_first(Path::new(need("--records")?))?;
    let replays = match flag(args, "--replays") {
        Some(dir) if Path::new(dir).is_dir() => read_replays(Path::new(dir))?,
        _ => BTreeMap::new(),
    };
    let base_tree = fs::canonicalize(need("--base-tree")?).map_err(|e| e.to_string())?;
    let pr_tree = fs::canonicalize(need("--pr-tree")?).map_err(|e| e.to_string())?;
    let plan = flag(args, "--plan");

    let pr_units = discover::discover(&pr_tree).map_err(|e| e.to_string())?;
    let map = TreeSiteMap::new(&base_tree, &pr_tree, &pr_units);
    let a = gate::assess(&base, &first, &replays, &map)?;
    let verdict = a.verdict();
    let needed = a.needed();
    // How long each shard takes to run once, from the first run.
    let cost: BTreeMap<String, u64> = first
        .iter()
        .map(|(shard, records)| (shard.clone(), records.values().map(|r| r.duration_ms).sum()))
        .collect();

    let mut report = String::new();
    let _ = writeln!(report, "## Wine conformance gate\n");
    let _ = writeln!(
        report,
        "Compared {} test files with main's baseline ({} runs, {} files). {} candidate(s), {} missing. {} shard replay(s) on each build so far.\n",
        a.compared,
        base.runs,
        base.trials.len(),
        a.judged.len(),
        a.missing.len(),
        replays.values().map(Vec::len).sum::<usize>(),
    );
    if !a.missing.is_empty() {
        let _ = writeln!(report, "### Tests that stopped running\n");
        for t in &a.missing {
            let _ = writeln!(report, "- `{t}`");
        }
        report.push('\n');
    }
    if !a.judged.is_empty() {
        let _ = writeln!(
            report,
            "| test file | what changed | PR bad | main bad | verdict |\n|---|---|---|---|---|"
        );
        for (_, c) in &a.judged {
            println!("{}", gate::describe(c));
            let verdict = match c.decision {
                Some(Decision::Reject) if c.runs == 0 => "**new test file that does not pass**",
                Some(Decision::Reject) => "**regression**",
                Some(_) if c.pr_bad == 0 => "not reproduced",
                Some(_) if c.base_runs < c.runs => {
                    "main seldom got as far; what did, does it as often"
                }
                Some(_) => "main does it as often",
                None if plan.is_some() => "to be replayed",
                None => "**unresolved: not enough replays**",
            };
            let _ = writeln!(
                report,
                "| `{}` | {} | {}/{} | {}/{} | {verdict} |",
                c.candidate.trial,
                c.candidate.describe(),
                c.pr_bad,
                c.runs,
                c.base_bad,
                c.base_runs
            );
        }
    }
    if !a.newly_finished.is_empty() {
        let _ = writeln!(
            report,
            "\n### Finished here, never on main\n\nNo run of main's build got to the end of these, so their todo checks and skips have nothing to be compared with. They are not held against the PR and become main's baseline when it merges. Failing checks are judged as everywhere else.\n"
        );
        for n in &a.newly_finished {
            let _ = writeln!(
                report,
                "- `{}`: {} checks, {} todo, {} skip site(s)",
                n.trial, n.executed, n.todo, n.skips
            );
        }
    }
    let result = match verdict {
        Verdict::Pass => "no regressions",
        Verdict::Block => "blocked",
        Verdict::More if plan.is_some() => "replays needed",
        Verdict::More => "blocked",
    };
    let _ = writeln!(report, "\n**Result: {result}**");
    print!("{report}");
    if let Some(path) = std::env::var_os("GITHUB_STEP_SUMMARY") {
        let _ = fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(path)
            .and_then(|mut f| f.write_all(report.as_bytes()));
    }
    if let Some(path) = plan {
        let more = verdict == Verdict::More;
        let json = serde_json::json!({
            "verdict": match verdict {
                Verdict::Pass => "pass",
                Verdict::Block => "block",
                Verdict::More => "more",
            },
            "shards": if more { needed.keys().cloned().collect() } else { Vec::new() },
            "pairs": if more { needed.values().copied().max().unwrap_or(0) } else { 0 },
            // The CI jobs that make those replays (replay.yml's matrix).
            "jobs": if more { gate::replay_jobs(&needed, &cost, gate::REPLAY_MACHINES) } else { Vec::new() },
        });
        fs::write(path, json.to_string()).map_err(|e| format!("{path}: {e}"))?;
        return Ok(verdict != Verdict::Block);
    }
    Ok(verdict == Verdict::Pass)
}

fn escapes(args: &[String]) -> Result<bool, String> {
    let parent = flag(args, "--parent").ok_or("missing --parent")?;
    let parent: Baseline =
        serde_json::from_str(&fs::read_to_string(parent).map_err(|e| e.to_string())?)
            .map_err(|e| format!("parent baseline: {e}"))?;
    let dirs: Vec<&String> = args
        .iter()
        .skip_while(|a| *a != "--parent")
        .skip(2)
        .collect();
    if dirs.is_empty() {
        return Err("no run directories".into());
    }
    let runs = dirs
        .iter()
        .map(|d| gate::read_records(Path::new(d.as_str())))
        .collect::<Result<Vec<_>, _>>()?;
    let found = gate::escapes(&parent, &runs);
    let mut report = String::from("## Regressions that reached main\n\n");
    if found.is_empty() {
        report.push_str(
            "None: no test file got deterministically worse than on the parent commit.\n",
        );
    }
    for (trial, signals) in &found {
        let list: Vec<String> = signals.iter().take(8).map(|s| s.to_string()).collect();
        let _ = writeln!(report, "- `{trial}`: {}", list.join(", "));
    }
    print!("{report}");
    if let Some(path) = std::env::var_os("GITHUB_STEP_SUMMARY") {
        let _ = fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(path)
            .and_then(|mut f| f.write_all(report.as_bytes()));
    }
    Ok(found.is_empty())
}
