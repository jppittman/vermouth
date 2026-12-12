//! End-to-end checks of the runner against a fake Wine tree whose `wine`
//! is a small script, so every verdict can be produced on demand.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use libtest_mimic::Arguments;
use winetest_runner::run::{ensure_prefix, run_alone, run_unit};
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
  key*)
    # What the test files of one Wine module do: create a key of a fixed
    # name, use it for a while, delete it, and expect nobody else to.
    KEY="$WINEPREFIX/key"
    if ! mkdir "$KEY" 2>/dev/null; then
      echo "$UNIT.c:10: Test failed: the key is already there"; summary 1 failure; exit 1
    fi
    echo "$UNIT" > "$KEY/owner"; sleep 0.3
    if [ "$(cat "$KEY/owner" 2>/dev/null)" != "$UNIT" ]; then
      echo "$UNIT.c:20: Test failed: the key was deleted or replaced"; summary 1 failure; exit 1
    fi
    rm -rf "$KEY"; summary 0 failures; exit 0;;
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
    fake_tree_of(root, UNITS)
}

fn fake_tree_of(root: &Path, units: &[&str]) -> Config {
    let tree = root.join("tree");
    let tests = tree.join("dlls/fake/tests");
    fs::create_dir_all(tests.join("x86_64-windows")).unwrap();
    fs::create_dir_all(tree.join("server")).unwrap();
    fs::write(tests.join("x86_64-windows/fake_test.exe"), "").unwrap();
    let list: String = units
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

// Wine's test files share state on purpose (the registry key every file of
// a module creates and deletes, the clipboard, the focus) and are written
// to run one after another. Run side by side they fail in ways neither
// does alone, and which ones depends on what was scheduled together.

const KEYS: &[&str] = &["key1", "key2", "key3", "key4", "key5", "key6"];

/// The control: the fake files do break each other when they overlap, so
/// the next test is not passing by luck.
#[test]
fn test_files_sharing_state_break_each_other_when_they_overlap() {
    let root = tempfile::tempdir().unwrap();
    let config = fake_tree_of(root.path(), KEYS);
    ensure_prefix(&config).unwrap();
    let results: Vec<_> = std::thread::scope(|s| {
        let handles: Vec<_> = KEYS
            .iter()
            .map(|unit| s.spawn(|| run(&config, unit)))
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    assert!(results.iter().any(Result::is_err), "{results:?}");
}

/// The suite's own trials never overlap, however many the harness is told
/// to run at once: the same files, four threads, every one passes.
#[test]
fn trials_sharing_state_do_not_interfere_at_any_thread_count() {
    let root = tempfile::tempdir().unwrap();
    let config = fake_tree_of(root.path(), KEYS);
    let args = Arguments {
        test_threads: Some(4),
        quiet: true,
        ..Arguments::default()
    };
    let c = libtest_mimic::run(&args, trials(&config).unwrap());
    assert_eq!(
        (c.num_passed, c.num_failed),
        (KEYS.len() as u64, 0),
        "{c:?}"
    );
    for unit in KEYS {
        let record = config
            .scratch
            .join(format!("records/x86_64-fake-{unit}.json"));
        let record = fs::read_to_string(record).unwrap();
        assert!(record.contains(r#""state":"pass""#), "{record}");
    }
}

/// nextest starts every trial in a process of its own, and a second runner
/// may be started on the same scratch directory: the lock holds between
/// processes, not only between threads.
#[test]
fn a_trial_waits_for_a_test_file_another_process_is_running() {
    let root = tempfile::tempdir().unwrap();
    let config = fake_tree_of(root.path(), KEYS);
    fs::create_dir_all(&config.scratch).unwrap();
    // Another process holding the lock, as a trial of another runner would.
    let mut other = std::process::Command::new("flock")
        .arg(config.scratch.join("run.lock"))
        .args(["sh", "-c", "echo held; sleep 1"])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut held = [0u8; 4];
    std::io::Read::read_exact(other.stdout.as_mut().unwrap(), &mut held).unwrap();
    let start = Instant::now();
    let lock = run_alone(&config).unwrap();
    assert!(
        start.elapsed() > Duration::from_millis(500),
        "took the lock while another process held it"
    );
    drop(lock);
    assert!(other.wait().unwrap().success());
}

/// Waiting for another test file is not part of how long this one took.
#[test]
fn waiting_for_another_test_file_is_not_counted_as_running_time() {
    let root = tempfile::tempdir().unwrap();
    let config = fake_tree_of(root.path(), KEYS);
    let args = Arguments {
        test_threads: Some(KEYS.len()),
        quiet: true,
        ..Arguments::default()
    };
    let c = libtest_mimic::run(&args, trials(&config).unwrap());
    assert_eq!(c.num_failed, 0, "{c:?}");
    for unit in KEYS {
        let record = config
            .scratch
            .join(format!("records/x86_64-fake-{unit}.json"));
        let record: winetest_runner::record::Record =
            serde_json::from_str(&fs::read_to_string(record).unwrap()).unwrap();
        // Each sleeps 0.3s; the last of six waited 1.5s for the others.
        assert!(record.duration_ms < 1200, "{unit}: {}", record.duration_ms);
    }
}

/// nextest is told the same thing, in every profile, and has no list of
/// test files that may or may not overlap: no rule there names a test.
#[test]
fn nextest_runs_one_test_file_at_a_time_and_names_none() {
    let config = include_str!("../.config/nextest.toml");
    let settings: Vec<&str> = config
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#'))
        .collect();
    let threads: Vec<&&str> = settings
        .iter()
        .filter(|l| l.starts_with("test-threads"))
        .collect();
    assert_eq!(threads, [&"test-threads = 1"], "one setting, inherited");
    let default = settings
        .iter()
        .position(|l| *l == "[profile.default]")
        .unwrap();
    let next = settings[default + 1..]
        .iter()
        .position(|l| l.starts_with('['))
        .map_or(settings.len(), |n| default + 1 + n);
    assert!(settings[default..next].contains(&"test-threads = 1"));
    for banned in ["overrides", "test-group", "filter", "threads-required"] {
        assert!(
            !settings.iter().any(|l| l.contains(banned)),
            "{banned}: nextest.toml must not treat some test files differently"
        );
    }
}
