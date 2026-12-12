//! Runs Wine's conformance tests from a built tree as libtest trials, one
//! per test file, so `cargo nextest` can select, shard, time out and
//! report them. The test files themselves run one at a time
//! ([`run::run_alone`]), as Wine's tests are written to. See README.md.

pub mod config;
pub mod discover;
pub mod gate;
pub mod record;
pub mod run;
pub mod summary;

use libtest_mimic::{Arguments, Conclusion, Failed, Trial};

pub use config::Config;
pub use discover::TestUnit;

/// The trial list for `config`'s tree, with known failures ignored.
pub fn trials(config: &Config) -> Result<Vec<Trial>, String> {
    let units = discover::discover(&config.tree)
        .map_err(|e| format!("scanning {}: {e}", config.tree.display()))?;
    if units.is_empty() {
        return Err(format!(
            "no built conformance tests under {}; run make there first",
            config.tree.display()
        ));
    }
    Ok(units
        .into_iter()
        .map(|unit| {
            let name = unit.trial_name();
            let ignored = config.known_failures.contains(&name);
            let config = config.clone();
            Trial::test(name, move || {
                let _alone = run::run_alone(&config).map_err(Failed::from)?;
                run::ensure_prefix(&config).map_err(Failed::from)?;
                let s = run::run_unit(&config, &unit).map_err(Failed::from)?;
                println!(
                    "{} executed, {} todo, {} flaky, {} skipped",
                    s.executed, s.todo, s.flaky, s.skipped
                );
                Ok(())
            })
            .with_ignored_flag(ignored)
        })
        .collect())
}

/// Entry point for the `wine` test target.
pub fn main(manifest_dir: &str, target_tmpdir: &str) -> Conclusion {
    let args = Arguments::from_args();
    let trials = match Config::from_env(manifest_dir.as_ref(), target_tmpdir.as_ref()) {
        Ok(Some(config)) => trials(&config).unwrap_or_else(|e| {
            eprintln!("winetest-runner: {e}");
            std::process::exit(2)
        }),
        Ok(None) => {
            eprintln!(
                "winetest-runner: no Wine tree (set WINETEST_TREE or build the repository in-tree); \
                 no conformance tests registered"
            );
            Vec::new()
        }
        Err(e) => {
            eprintln!("winetest-runner: {e}");
            std::process::exit(2)
        }
    };
    libtest_mimic::run(&args, trials)
}
