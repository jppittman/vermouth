//! The CI merge gate. See `winetest_runner::gate`.
//!
//! ```text
//! wtgate baseline OUT.json RUN_DIR...
//!     Merge full runs of main's build (directories of records) into a baseline.
//! wtgate escapes --parent P.json RUN_DIR...
//!     Signals every full run of a new main commit raised that its parent's
//!     baseline never showed: regressions that got past the gate. Exit 1 if any.
//! wtgate check --baseline B.json --records DIR --base-tree T --pr-tree T
//!              [--budget-secs N] [--scratch DIR]
//!     Compare a PR run with the baseline, re-run candidates on both builds,
//!     and exit 0 (no regression), 1 (regression or unresolved) or 2 (error).
//! ```
//!
//! Every Wine setting (`WINETEST_DISPLAY`, `WINETEST_ENV_*`, timeout...) is
//! read from the environment exactly as the test runner reads it.

use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use winetest_runner::Config;
use winetest_runner::discover;
use winetest_runner::gate::{self, Baseline, Builds, Decision, TreeSiteMap};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("baseline") if args.len() >= 3 => baseline(&args[1], &args[2..]),
        Some("check") => check(&args[1..]),
        Some("escapes") => escapes(&args[1..]),
        _ => Err("usage: wtgate baseline OUT.json RUN_DIR... | wtgate check --baseline B --records DIR --base-tree T --pr-tree T".into()),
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

fn check(args: &[String]) -> Result<bool, String> {
    let need = |name| flag(args, name).ok_or(format!("missing {name}"));
    let base: Baseline =
        serde_json::from_str(&fs::read_to_string(need("--baseline")?).map_err(|e| e.to_string())?)
            .map_err(|e| format!("baseline: {e}"))?;
    if base.runs == 0 || base.trials.is_empty() {
        return Err("empty baseline".into());
    }
    let records = gate::read_records(Path::new(need("--records")?))?;
    let base_tree = fs::canonicalize(need("--base-tree")?).map_err(|e| e.to_string())?;
    let pr_tree = fs::canonicalize(need("--pr-tree")?).map_err(|e| e.to_string())?;
    let budget = Duration::from_secs(
        flag(args, "--budget-secs")
            .map_or(Ok(1800), str::parse)
            .map_err(|e| format!("--budget-secs: {e}"))?,
    );
    let scratch = PathBuf::from(flag(args, "--scratch").unwrap_or("target/tmp/wtgate"));

    let pr_units = discover::discover(&pr_tree).map_err(|e| e.to_string())?;
    let map = TreeSiteMap::new(&base_tree, &pr_tree, &pr_units);
    let cmp = gate::compare(&base, &records, &map);

    let mut report = String::new();
    let _ = writeln!(report, "## Wine conformance gate\n");
    let _ = writeln!(
        report,
        "Compared {} test files with main's baseline ({} runs, {} files). {} candidate(s), {} missing.\n",
        cmp.compared,
        base.runs,
        base.trials.len(),
        cmp.candidates.len(),
        cmp.missing.len()
    );
    let mut ok = true;
    if !cmp.missing.is_empty() {
        ok = false;
        let _ = writeln!(report, "### Tests that stopped running\n");
        for t in &cmp.missing {
            let _ = writeln!(report, "- `{t}`");
        }
        report.push('\n');
    }
    if !cmp.candidates.is_empty() {
        let mut template = Config::from_env(Path::new("."), &scratch)?
            .ok_or("set WINETEST_TREE to the PR tree")?;
        template.known_failures.clear();
        let base_display = std::env::var_os("WTGATE_BASE_DISPLAY").filter(|d| !d.is_empty());
        let builds = Builds::new(&template, &base_tree, &pr_tree, &scratch, base_display)?;
        let mut log = |line: &str| {
            println!("{line}");
            let _ = std::io::stdout().flush();
        };
        let confirmed = gate::confirm(&base, &builds, &map, cmp.candidates, budget, &mut log)?;
        let _ = writeln!(
            report,
            "| test file | what changed | PR bad | main bad | verdict |\n|---|---|---|---|---|"
        );
        for c in &confirmed {
            let verdict = match c.decision {
                Some(Decision::Reject) => {
                    ok = false;
                    "**regression**"
                }
                Some(_) => "flaky on main too / not reproduced",
                None => {
                    ok = false;
                    "**unresolved: time budget ran out**"
                }
            };
            let _ = writeln!(
                report,
                "| `{}` | {} | {}/{} | {}/{} | {verdict} |",
                c.candidate.trial,
                c.candidate.describe(),
                c.pr_bad,
                c.runs,
                c.base_bad,
                c.runs
            );
        }
    }
    let _ = writeln!(
        report,
        "\n**Result: {}**",
        if ok { "no regressions" } else { "blocked" }
    );
    print!("{report}");
    if let Some(path) = std::env::var_os("GITHUB_STEP_SUMMARY") {
        let _ = fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(path)
            .and_then(|mut f| f.write_all(report.as_bytes()));
    }
    Ok(ok)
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
