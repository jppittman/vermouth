//! Where the tree is, and the exact environment each test runs with.

use std::collections::BTreeSet;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Settings for one run. Built from `WINETEST_*` variables by
/// [`Config::from_env`]; nothing else from the caller's environment reaches
/// Wine.
#[derive(Debug, Clone)]
pub struct Config {
    /// A built Wine tree: `make` has run, `make test` has not been needed.
    pub tree: PathBuf,
    /// The Wine loader, `<tree>/wine` unless `WINETEST_WINE` says otherwise.
    pub wine: PathBuf,
    /// Holds the prefix, HOME, TMPDIR and one log per trial.
    pub scratch: PathBuf,
    pub prefix: PathBuf,
    pub timeout: Duration,
    pub winedebug: String,
    /// Passed to Wine only when `WINETEST_DISPLAY` is set.
    pub display: Option<OsString>,
    pub report_flaky: bool,
    /// Trials expected to fail; they are registered as ignored.
    pub known_failures: BTreeSet<String>,
    /// `WINETEST_ENV_<NAME>=v` in the caller's environment becomes `<NAME>=v`
    /// for Wine, e.g. `WINETEST_ENV_WINE_FONT_BACKEND=freetype`.
    pub extra_env: Vec<(String, OsString)>,
}

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);

impl Config {
    /// Reads the configuration. `Ok(None)` means no tree was asked for and
    /// the default (an in-tree build at the repository root) is not built.
    ///
    /// | variable                  | default                                |
    /// |---------------------------|----------------------------------------|
    /// | `WINETEST_TREE`           | `<repo>` (an in-tree build)            |
    /// | `WINETEST_WINE`           | `<tree>/wine`                          |
    /// | `WINETEST_SCRATCH`        | `<target>/tmp/winetest`                |
    /// | `WINETEST_PREFIX`         | `<scratch>/prefix`                     |
    /// | `WINETEST_TIMEOUT`        | `120` (seconds)                        |
    /// | `WINETEST_WINEDEBUG`      | `-all`                                 |
    /// | `WINETEST_DISPLAY`        | unset: no `DISPLAY`                    |
    /// | `WINETEST_REPORT_FLAKY`   | `0`                                    |
    /// | `WINETEST_KNOWN_FAILURES` | `<repo>/ci/known-failures.txt`         |
    pub fn from_env(manifest_dir: &Path, target_tmpdir: &Path) -> Result<Option<Self>, String> {
        let tree = match var("WINETEST_TREE") {
            Some(t) => PathBuf::from(t),
            None => {
                let default = manifest_dir.join("../..");
                if !default.join("wine").is_file() {
                    return Ok(None);
                }
                default
            }
        };
        let tree = fs::canonicalize(&tree)
            .map_err(|e| format!("WINETEST_TREE {}: {e}", tree.display()))?;
        let wine = var("WINETEST_WINE").map_or_else(|| tree.join("wine"), PathBuf::from);
        if !wine.is_file() {
            return Err(format!(
                "no Wine loader at {}; is the tree built?",
                wine.display()
            ));
        }
        let scratch =
            var("WINETEST_SCRATCH").map_or_else(|| target_tmpdir.join("winetest"), PathBuf::from);
        let prefix = var("WINETEST_PREFIX").map_or_else(|| scratch.join("prefix"), PathBuf::from);
        let timeout = match var("WINETEST_TIMEOUT") {
            Some(s) => s
                .to_str()
                .and_then(|s| s.parse::<u64>().ok())
                .filter(|&n| n > 0)
                .map(Duration::from_secs)
                .ok_or_else(|| format!("WINETEST_TIMEOUT must be whole seconds, got {s:?}"))?,
            None => DEFAULT_TIMEOUT,
        };
        let winedebug = var("WINETEST_WINEDEBUG")
            .map_or_else(|| "-all".to_owned(), |s| s.to_string_lossy().into_owned());
        let report_flaky = var("WINETEST_REPORT_FLAKY").is_some_and(|s| s != "0");
        let known_path = var("WINETEST_KNOWN_FAILURES")
            .map_or_else(|| manifest_dir.join("../known-failures.txt"), PathBuf::from);
        let known_failures = match fs::read_to_string(&known_path) {
            Ok(s) => parse_known_failures(&s),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeSet::new(),
            Err(e) => return Err(format!("{}: {e}", known_path.display())),
        };
        Ok(Some(Config {
            wine,
            scratch,
            prefix,
            timeout,
            winedebug,
            display: var("WINETEST_DISPLAY"),
            report_flaky,
            known_failures,
            extra_env: extra_env(),
            tree,
        }))
    }

    /// Settings for running `tree` that take nothing from the environment.
    pub fn for_tree(tree: &Path, scratch: &Path, timeout: Duration) -> Self {
        Config {
            tree: tree.to_path_buf(),
            wine: tree.join("wine"),
            scratch: scratch.to_path_buf(),
            prefix: scratch.join("prefix"),
            timeout,
            winedebug: "-all".into(),
            display: None,
            report_flaky: false,
            known_failures: BTreeSet::new(),
            extra_env: Vec::new(),
        }
    }

    pub fn wineserver(&self) -> PathBuf {
        self.tree.join("server/wineserver")
    }

    pub fn home(&self) -> PathBuf {
        self.scratch.join("home")
    }

    pub fn tmp(&self) -> PathBuf {
        self.scratch.join("tmp")
    }

    pub fn logs(&self) -> PathBuf {
        self.scratch.join("logs")
    }

    /// The complete environment of every Wine process the runner starts.
    pub fn environment(&self) -> Vec<(String, OsString)> {
        let mut env: Vec<(&'static str, OsString)> = vec![
            ("PATH", "/usr/bin:/bin:/usr/sbin:/sbin".into()),
            ("HOME", self.home().into()),
            ("TMPDIR", self.tmp().into()),
            ("LANG", "en_US.UTF-8".into()),
            ("WINEPREFIX", self.prefix.clone().into()),
            ("WINESERVER", self.wineserver().into()),
            ("WINEDEBUG", self.winedebug.clone().into()),
            // No Mono or Gecko install prompts during prefix creation.
            ("WINEDLLOVERRIDES", "mscoree,mshtml=".into()),
            ("WINETEST_PLATFORM", "wine".into()),
            ("WINETEST_DEBUG", "1".into()),
            ("WINETEST_COLOR", "0".into()),
            ("WINETEST_INTERACTIVE", "0".into()),
            ("WINETEST_REPORT_SUCCESS", "0".into()),
            ("WINETEST_TIME", "0".into()),
            (
                "WINETEST_REPORT_FLAKY",
                if self.report_flaky { "1" } else { "0" }.into(),
            ),
        ];
        if let Some(display) = &self.display {
            env.push(("DISPLAY", display.clone()));
        }
        let mut env: Vec<(String, OsString)> =
            env.into_iter().map(|(k, v)| (k.to_owned(), v)).collect();
        for (k, v) in &self.extra_env {
            env.retain(|(name, _)| name != k);
            env.push((k.clone(), v.clone()));
        }
        env
    }
}

/// One trial name per line; `#` starts a comment.
pub fn parse_known_failures(text: &str) -> BTreeSet<String> {
    text.lines()
        .map(|l| l.split('#').next().unwrap_or("").trim())
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}

fn extra_env() -> Vec<(String, OsString)> {
    let mut extra: Vec<(String, OsString)> = env::vars_os()
        .filter_map(|(k, v)| {
            let name = k.to_str()?.strip_prefix("WINETEST_ENV_")?;
            (!name.is_empty()).then(|| (name.to_owned(), v))
        })
        .collect();
    extra.sort();
    extra
}

fn var(name: &str) -> Option<OsString> {
    env::var_os(name).filter(|v| !v.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_failures_ignore_comments_and_blanks() {
        let set = parse_known_failures(
            "# broken on macOS\nx86_64::user32::msg   # focus\n\n  x86_64::d3d11::d3d11\n",
        );
        assert_eq!(
            set.into_iter().collect::<Vec<_>>(),
            ["x86_64::d3d11::d3d11", "x86_64::user32::msg"]
        );
    }
}
