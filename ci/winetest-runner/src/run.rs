//! Running one test file and deciding whether it passed.

use std::fs::{self, File};
use std::io;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::config::Config;
use crate::discover::TestUnit;
use crate::record::Record;
use crate::summary::{self, Summary};

/// How a Wine process ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Code(i32),
    Signal(i32),
    TimedOut(Duration),
}

impl From<ExitStatus> for Exit {
    fn from(status: ExitStatus) -> Self {
        match (status.code(), status.signal()) {
            (Some(code), _) => Exit::Code(code),
            (None, Some(signal)) => Exit::Signal(signal),
            (None, None) => Exit::Code(-1),
        }
    }
}

/// Runs `unit`, writing its combined stdout and stderr to a log under
/// [`Config::logs`]. Returns the summary on a pass, or why it failed.
pub fn run_unit(config: &Config, unit: &TestUnit) -> Result<Summary, String> {
    let (record, verdict) = run_unit_record(config, unit)?;
    let dir = config.scratch.join("records");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!("{}.json", unit.trial_name().replace("::", "-")));
    let json = serde_json::to_string(&record).map_err(|e| e.to_string())?;
    fs::write(&path, json).map_err(|e| format!("{}: {e}", path.display()))?;
    verdict
}

/// Runs `unit` once and returns both its [`Record`] and the pass/fail
/// verdict [`judge`] gives it. Writes the log, but not the record.
pub fn run_unit_record(
    config: &Config,
    unit: &TestUnit,
) -> Result<(Record, Result<Summary, String>), String> {
    fs::create_dir_all(config.logs()).map_err(|e| e.to_string())?;
    let log = config
        .logs()
        .join(format!("{}.log", unit.trial_name().replace("::", "-")));
    // The test's directory, as under `make test`.
    let cwd = unit
        .exe
        .parent()
        .and_then(Path::parent)
        .unwrap_or(&config.tree);
    let mut cmd = wine_command(config, &config.wine);
    cmd.arg(&unit.exe).arg(&unit.unit).current_dir(cwd);
    let start = Instant::now();
    let exit = spawn_logged(cmd, &log, config.timeout)
        .map_err(|e| format!("could not run {}: {e}", config.wine.display()))?;
    let elapsed = start.elapsed();
    let output = fs::read(&log).map_err(|e| format!("{}: {e}", log.display()))?;
    let output = String::from_utf8_lossy(&output);
    let record = Record::new(unit.trial_name(), &unit.unit, exit, &output, elapsed);
    let verdict = judge(&unit.unit, exit, &output, config.report_flaky)
        .map_err(|why| format!("{why}\nfull log: {}", log.display()));
    Ok((record, verdict))
}

/// One test file at a time: held by a trial from before the prefix is
/// looked at until its last process is gone.
///
/// Wine's tests are written to run one after another on a machine that is
/// otherwise idle, which is how `winetest.exe` and Wine's own CI run them.
/// Files of one module use the same registry keys, window classes and
/// file names; files of different modules share the clipboard, the focus,
/// the foreground window, local ports, the audio device and the CPU. Two
/// at once fail in ways neither does alone, and which ones depends on what
/// happened to be scheduled together. So everything that shares this
/// scratch directory (the prefix, and so the wineserver) takes this lock,
/// in every process: a runner started with any number of threads, or
/// twice, still runs one test file at a time.
///
/// The lock is released when the returned file is dropped, or when the
/// process holding it dies.
pub fn run_alone(config: &Config) -> Result<File, String> {
    fs::create_dir_all(&config.scratch)
        .map_err(|e| format!("{}: {e}", config.scratch.display()))?;
    let path = config.scratch.join("run.lock");
    let lock = File::create(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    lock.lock()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(lock)
}

/// Creates the prefix once, for every trial and every process sharing this
/// scratch directory. Holding a file lock makes concurrent nextest
/// processes wait for the first one instead of racing it.
pub fn ensure_prefix(config: &Config) -> Result<(), String> {
    let io = |what: &str, e: io::Error| format!("{what}: {e}");
    for dir in [
        config.scratch.clone(),
        config.home(),
        config.tmp(),
        config.logs(),
    ] {
        fs::create_dir_all(&dir).map_err(|e| io(&dir.display().to_string(), e))?;
    }
    let ready = config.prefix.join(".winetest-ready");
    if ready.exists() {
        return Ok(());
    }
    let lock_path = config.scratch.join("prefix.lock");
    let lock = File::create(&lock_path).map_err(|e| io("prefix lock", e))?;
    lock.lock().map_err(|e| io("prefix lock", e))?;
    if ready.exists() {
        return Ok(());
    }
    let log = config.logs().join("wineboot.log");
    let mut boot = wine_command(config, &config.wine);
    boot.args(["wineboot.exe", "--init"]);
    let exit = spawn_logged(boot, &log, Duration::from_secs(600)).map_err(|e| io("wineboot", e))?;
    // wineboot returns before the registry is on disk; wait for the server.
    let mut wait = wine_command(config, &config.wineserver());
    wait.arg("-w");
    let server = spawn_logged(
        wait,
        &config.logs().join("wineserver-wait.log"),
        Duration::from_secs(120),
    )
    .map_err(|e| io("wineserver -w", e))?;
    if exit != Exit::Code(0) || server != Exit::Code(0) {
        return Err(format!(
            "creating the prefix failed (wineboot {exit:?}, wineserver {server:?}); see {}",
            log.display()
        ));
    }
    fs::write(&ready, "").map_err(|e| io("prefix stamp", e))
}

/// Decides a trial from how Wine exited and what it printed.
///
/// A pass needs a clean exit, a strict summary line for this test, and an
/// exit code that agrees with the summary. `wine/test.h` exits with the
/// failure count (capped at 255), so a nonzero exit is a failure.
pub fn judge(unit: &str, exit: Exit, output: &str, report_flaky: bool) -> Result<Summary, String> {
    let details = || failure_details(output);
    let code = match exit {
        Exit::TimedOut(after) => {
            return Err(format!(
                "timed out after {}s\n{}",
                after.as_secs(),
                details()
            ));
        }
        Exit::Signal(sig) => return Err(format!("crashed: killed by signal {sig}\n{}", details())),
        Exit::Code(code) => code,
    };
    if output.contains("cannot find the FreeType font library") {
        return Err("Wine cannot find FreeType; fonts are broken, so results mean nothing".into());
    }
    if let Some(line) = output.lines().find(|l| summary::is_crash_line(l, unit)) {
        return Err(format!("crashed: {}\n{}", line.trim(), details()));
    }
    let Some(summary) = summary::find(output, unit) else {
        return Err(format!(
            "no summary line for '{unit}' (exit code {code}); the test did not finish\n{}",
            details()
        ));
    };
    let counted = summary.failures + if report_flaky { summary.flaky } else { 0 };
    let expected = counted.min(255) as i32;
    if code != expected {
        return Err(format!(
            "exit code {code} disagrees with the summary's {counted} failures\n{}",
            details()
        ));
    }
    if code != 0 {
        return Err(format!(
            "{counted} failures ({} executed, {} todo, {} skipped)\n{}",
            summary.executed,
            summary.todo,
            summary.skipped,
            details()
        ));
    }
    Ok(summary)
}

/// The failing checks, or the end of the output when there are none.
fn failure_details(output: &str) -> String {
    const MAX: usize = 40;
    let failing: Vec<&str> = output
        .lines()
        .filter(|l| {
            l.contains(": Test failed: ")
                || l.contains(": Test succeeded inside todo block: ")
                || l.contains(" failures in child process")
                || l.contains("unhandled exception")
                || l.starts_with("wine: ")
        })
        .collect();
    let lines: Vec<&str> = if failing.is_empty() {
        let all: Vec<&str> = output.lines().collect();
        all[all.len().saturating_sub(20)..].to_vec()
    } else {
        failing
    };
    let mut text = lines
        .iter()
        .take(MAX)
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    if lines.len() > MAX {
        text.push_str(&format!("\n... and {} more", lines.len() - MAX));
    }
    text
}

fn wine_command(config: &Config, program: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.env_clear()
        .envs(config.environment())
        .current_dir(&config.tree);
    cmd
}

/// Runs `cmd` in its own process group with stdin closed and output in
/// `log`. On return the whole group has been killed, so a test's stray
/// child processes do not outlive it. (wineserver starts its own session,
/// so it is not in the group.)
///
/// Output goes to a file rather than a pipe: a process that inherits the
/// pipe would otherwise keep a reader blocked after the test exits.
pub fn spawn_logged(mut cmd: Command, log: &Path, timeout: Duration) -> io::Result<Exit> {
    let out = File::create(log)?;
    cmd.stdin(Stdio::null())
        .stdout(out.try_clone()?)
        .stderr(out)
        .process_group(0);
    let mut child = cmd.spawn()?;
    let pgid = child.id() as libc::pid_t;
    let start = Instant::now();
    let exit = loop {
        if let Some(status) = child.try_wait()? {
            break Exit::from(status);
        }
        if start.elapsed() >= timeout {
            kill_group(pgid);
            child.wait()?;
            break Exit::TimedOut(timeout);
        }
        thread::sleep(Duration::from_millis(20));
    };
    kill_group(pgid);
    Ok(exit)
}

fn kill_group(pgid: libc::pid_t) {
    // SAFETY: kill(2) has no memory-safety preconditions. ESRCH, an empty
    // group, is the normal case after a clean exit.
    unsafe { libc::kill(-pgid, libc::SIGKILL) };
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASS: &str =
        "0100:atom: 10 tests executed (2 marked as todo, 0 as flaky, 0 failures), 1 skipped.\n";

    #[test]
    fn clean_pass() {
        let s = judge("atom", Exit::Code(0), PASS, false).unwrap();
        assert_eq!((s.executed, s.todo, s.skipped), (10, 2, 1));
    }

    #[test]
    fn exit_code_is_the_failure_count() {
        let out = "atom.c:5: Test failed: got 1\natom.c:6: Test failed: got 2\n\
                   0100:atom: 10 tests executed (0 marked as todo, 0 as flaky, 2 failures), 0 skipped.\n";
        let err = judge("atom", Exit::Code(2), out, false).unwrap_err();
        assert!(err.starts_with("2 failures"), "{err}");
        assert!(err.contains("atom.c:6: Test failed: got 2"), "{err}");
    }

    #[test]
    fn exit_code_must_agree_with_summary() {
        let err = judge("atom", Exit::Code(1), PASS, false).unwrap_err();
        assert!(err.contains("disagrees"), "{err}");
        let out =
            "0100:atom: 1 tests executed (0 marked as todo, 0 as flaky, 0 failures), 0 skipped.\n";
        assert!(judge("atom", Exit::Code(3), out, false).is_err());
    }

    #[test]
    fn failures_cap_at_255() {
        let out = "0100:atom: 999 tests executed (0 marked as todo, 0 as flaky, 300 failures), 0 skipped.\n";
        let err = judge("atom", Exit::Code(255), out, false).unwrap_err();
        assert!(err.starts_with("300 failures"), "{err}");
    }

    #[test]
    fn flaky_counts_only_when_reported() {
        let out =
            "0100:atom: 3 tests executed (0 marked as todo, 1 as flaky, 0 failures), 0 skipped.\n";
        assert!(judge("atom", Exit::Code(0), out, false).is_ok());
        assert!(judge("atom", Exit::Code(1), out, true).is_err());
        assert!(
            judge("atom", Exit::Code(0), out, true)
                .unwrap_err()
                .contains("disagrees")
        );
    }

    #[test]
    fn missing_summary_fails_even_on_exit_zero() {
        let err = judge("atom", Exit::Code(0), "atom.c:1: some trace\n", false).unwrap_err();
        assert!(err.contains("no summary line"), "{err}");
        // Another test's summary does not count.
        let other = PASS.replace(":atom:", ":change:");
        assert!(judge("atom", Exit::Code(0), &other, false).is_err());
    }

    #[test]
    fn unhandled_exception_is_a_crash() {
        // Exit code 5 is the low byte of STATUS_ACCESS_VIOLATION, not a count.
        let out = "atom.c:42: this is the last test seen before the exception\n\
                   0100:atom: unhandled exception c0000005 at 00006FFFFFC81234\n";
        let err = judge("atom", Exit::Code(5), out, false).unwrap_err();
        assert!(
            err.starts_with("crashed: 0100:atom: unhandled exception c0000005"),
            "{err}"
        );
    }

    #[test]
    fn traced_exception_text_is_not_a_crash() {
        // ntdll's exception tests print lines like this on purpose.
        let out = format!("0020 unhandled exception c0000005 at 000000014014CE1F rip 0\n{PASS}");
        assert!(judge("atom", Exit::Code(0), &out, false).is_ok());
    }

    #[test]
    fn signal_and_timeout() {
        let err = judge("atom", Exit::Signal(11), PASS, false).unwrap_err();
        assert!(err.starts_with("crashed: killed by signal 11"), "{err}");
        let err = judge("atom", Exit::TimedOut(Duration::from_secs(7)), PASS, false).unwrap_err();
        assert!(err.starts_with("timed out after 7s"), "{err}");
    }

    #[test]
    fn freetype_missing_fails_a_passing_run() {
        let out = format!("Wine cannot find the FreeType font library.  To enable Wine to\n{PASS}");
        let err = judge("atom", Exit::Code(0), &out, false).unwrap_err();
        assert!(err.contains("FreeType"), "{err}");
    }
}
