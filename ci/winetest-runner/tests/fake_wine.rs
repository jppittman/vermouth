//! End-to-end checks of the runner against a fake Wine tree whose `wine`
//! is a small script, so every verdict can be produced on demand.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use libtest_mimic::Arguments;
use winetest_runner::run::{ensure_prefix, run_unit};
use winetest_runner::{Config, TestUnit, discover, trials};

/// `wine <exe> <unit>` behaves according to the unit's name.
const FAKE_WINE: &str = r#"#!/bin/sh
case "$1" in wineboot.exe) mkdir -p "$WINEPREFIX"; echo booted; exit 0;; esac
summary() { echo "0abc:$UNIT: 5 tests executed (1 marked as todo, 0 as flaky, $1 $2), 2 skipped."; }
UNIT="$2"
case "$UNIT" in
  pass)      summary 0 failures; exit 0;;
  fail)      echo "fail.c:3: Test failed: wanted 1"; summary 1 failure; exit 1;;
  liar)      summary 0 failures; exit 4;;
  crash)     echo "0abc:crash: unhandled exception c0000005 at 0000000000001234"; exit 5;;
  segv)      kill -SEGV $$;;
  nosummary) echo "started"; exit 0;;
  freetype)  echo "Wine cannot find the FreeType font library." >&2; summary 0 failures; exit 0;;
  hang)      sleep 300 & echo $! > "$TMPDIR/orphan.pid"; sleep 300;;
  env)       env | sort > "$TMPDIR/env.txt"; pwd > "$TMPDIR/cwd.txt"; summary 0 failures; exit 0;;
esac
exit 99
"#;

const UNITS: &[&str] = &[
    "crash",
    "env",
    "fail",
    "freetype",
    "hang",
    "liar",
    "nosummary",
    "pass",
    "segv",
];

fn fake_tree(root: &Path) -> Config {
    let tree = root.join("tree");
    let tests = tree.join("dlls/fake/tests");
    fs::create_dir_all(tests.join("x86_64-windows")).unwrap();
    fs::create_dir_all(tree.join("server")).unwrap();
    fs::write(tests.join("x86_64-windows/fake_test.exe"), "").unwrap();
    let list: String = UNITS
        .iter()
        .map(|u| format!("    {{ \"{u}\", func_{u} }},\n"))
        .collect();
    fs::write(tests.join("testlist.c"), list).unwrap();
    for (path, body) in [
        ("wine", FAKE_WINE),
        ("server/wineserver", "#!/bin/sh\nexit 0\n"),
    ] {
        let path = tree.join(path);
        fs::write(&path, body).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let scratch = root.join("scratch");
    Config {
        wine: tree.join("wine"),
        prefix: scratch.join("prefix"),
        scratch,
        tree,
        timeout: Duration::from_secs(2),
        winedebug: "-all".into(),
        display: None,
        report_flaky: false,
        known_failures: BTreeSet::new(),
        extra_env: vec![("WINE_FONT_BACKEND".into(), "freetype".into())],
    }
}

fn run(config: &Config, unit: &str) -> Result<(), String> {
    ensure_prefix(config)?;
    let unit = discover::discover(&config.tree)
        .unwrap()
        .into_iter()
        .find(|u: &TestUnit| u.unit == unit)
        .unwrap();
    run_unit(config, &unit).map(|_| ())
}

#[test]
fn verdicts() {
    let root = tempfile::tempdir().unwrap();
    let config = fake_tree(root.path());
    assert_eq!(run(&config, "pass"), Ok(()));
    for (unit, expect) in [
        ("fail", "1 failures"),
        ("liar", "exit code 4 disagrees"),
        ("crash", "crashed: 0abc:crash: unhandled exception"),
        ("segv", "crashed: killed by signal 11"),
        ("nosummary", "no summary line for 'nosummary'"),
        ("freetype", "cannot find FreeType"),
    ] {
        let err = run(&config, unit).unwrap_err();
        assert!(err.contains(expect), "{unit}: {err}");
        assert!(err.contains("full log: "), "{unit}: {err}");
    }
    assert!(config.prefix.join(".winetest-ready").exists());
}

#[test]
fn timeout_kills_the_whole_group() {
    let root = tempfile::tempdir().unwrap();
    let config = fake_tree(root.path());
    let start = Instant::now();
    let err = run(&config, "hang").unwrap_err();
    assert!(err.starts_with("timed out after 2s"), "{err}");
    assert!(start.elapsed() < Duration::from_secs(10));
    let pid = fs::read_to_string(config.tmp().join("orphan.pid")).unwrap();
    // The background `sleep` the test started must be gone too.
    let pid = pid.trim();
    let alive = || {
        let out = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", pid])
            .output()
            .unwrap();
        let stat = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        // A killed orphan may linger as a zombie until something reaps it.
        !stat.is_empty() && !stat.starts_with('Z')
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    while alive() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!alive(), "orphan {pid} survived");
}

#[test]
fn environment_is_exactly_what_the_config_says() {
    let root = tempfile::tempdir().unwrap();
    let config = fake_tree(root.path());
    // SAFETY: no other thread in this test binary reads this variable.
    unsafe { std::env::set_var("WINETEST_LEAK_CHECK", "leaked") };
    run(&config, "env").unwrap();
    let env = fs::read_to_string(config.tmp().join("env.txt")).unwrap();
    let names: BTreeSet<&str> = env
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, _)| k)
        .collect();
    let cfg_env = config.environment();
    let expected: BTreeSet<&str> = cfg_env.iter().map(|(k, _)| k.as_str()).collect();
    // sh adds PWD (and some add SHLVL / _ ); nothing else may appear.
    let extra: Vec<_> = names
        .difference(&expected)
        .filter(|k| !["PWD", "SHLVL", "_"].contains(k))
        .collect();
    assert!(extra.is_empty(), "unexpected variables: {extra:?}");
    assert!(expected.is_subset(&names));
    assert!(env.contains(&format!("WINEPREFIX={}", config.prefix.display())));
    assert!(env.contains("WINE_FONT_BACKEND=freetype"));
    let cwd = fs::read_to_string(config.tmp().join("cwd.txt")).unwrap();
    assert_eq!(
        Path::new(cwd.trim()),
        fs::canonicalize(config.tree.join("dlls/fake/tests")).unwrap()
    );
}

#[test]
fn harness_names_and_ignores() {
    let root = tempfile::tempdir().unwrap();
    let mut config = fake_tree(root.path());
    config.known_failures.insert("x86_64::fake::fail".into());
    let trials = trials(&config).unwrap();
    let names: Vec<_> = trials.iter().map(|t| t.name().to_owned()).collect();
    assert_eq!(
        names,
        UNITS
            .iter()
            .map(|u| format!("x86_64::fake::{u}"))
            .collect::<Vec<_>>()
    );

    let args = Arguments {
        filter: Some("x86_64::fake::".into()),
        skip: vec!["hang".into(), "env".into()],
        test_threads: Some(4),
        quiet: true,
        ..Arguments::default()
    };
    let c = libtest_mimic::run(&args, trials);
    // pass passes; fail is a known failure; the five others fail.
    assert_eq!(
        (c.num_passed, c.num_ignored, c.num_failed),
        (1, 1, 5),
        "{c:?}"
    );
}
