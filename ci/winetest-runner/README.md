# winetest-runner

Runs Wine's conformance tests from a built Wine tree as Rust test trials,
one per test file, so `cargo nextest` can select and shard them, time them
out and report regressions. Test files run one at a time.

```
x86_64::ntdll::atom
x86_64::kernel32::process
i386::user32::msg
```

A trial is `<arch>::<module>::<file>`: `dlls/ntdll/tests/atom.c`, built for
x86_64, is `x86_64::ntdll::atom`.

## Running

```sh
cd rust/winetest-runner
WINETEST_TREE=/path/to/wine/build cargo nextest run --test wine
cargo nextest run --test wine -E 'test(/::ntdll::/)'   # one module
cargo nextest run --profile ci --test wine              # retry once, write JUnit
```

Without `WINETEST_TREE` the runner looks for `build-engine/` at the
repository root. With neither, the `wine` target registers no trials, so
`cargo nextest run` still runs the runner's own tests.

The tree must be built (`make`), not installed: the runner reads each test
directory's generated `testlist.c` and runs
`<tree>/wine <tree>/dlls/<module>/tests/<arch>-windows/<module>_test.exe <file>`
directly, with no shell, `make` or `arch` in between, from the test's
directory, with stdin closed.

## Verdicts

A trial passes only when all of these hold:

- Wine exits on its own within the timeout (`WINETEST_TIMEOUT`, 120s).
  On a timeout the test's whole process group is killed.
- It was not killed by a signal, and printed no `unhandled exception`.
  (A crash's exit code is the low byte of the exception code, so it is not
  read as a failure count.)
- Wine did not print "cannot find the FreeType font library".
- The output ends with a summary line for this file, in exactly the form
  `wine/test.h` prints:
  `0abc:atom: 1234 tests executed (5 marked as todo, 0 as flaky, 0 failures), 3 skipped.`
- The exit code equals the summary's failure count (capped at 255; flaky
  failures count only with `WINETEST_REPORT_FLAKY=1`), and that count is 0.

The todo, flaky and skip counts of a passing trial are printed on its
stdout. Each trial's full output is in `target/tmp/winetest/logs/`.

## Environment

Wine gets a fixed environment and nothing else from the caller: `PATH`,
`HOME` and `TMPDIR` under the scratch directory, `LANG=en_US.UTF-8`,
`WINEPREFIX`, `WINESERVER=<tree>/server/wineserver`, `WINEDEBUG`,
`WINEDLLOVERRIDES=mscoree,mshtml=`, and the `WINETEST_*` settings
(`PLATFORM=wine`, `DEBUG=1`, no color, not interactive). The prefix is
created once, under a file lock, by `wineboot --init`.

| Variable | Default | Meaning |
|---|---|---|
| `WINETEST_TREE` | `<repo>/build-engine` | the built Wine tree |
| `WINETEST_WINE` | `<tree>/wine` | the Wine loader |
| `WINETEST_SCRATCH` | `target/tmp/winetest` | prefix, HOME, TMPDIR, logs |
| `WINETEST_PREFIX` | `<scratch>/prefix` | the Wine prefix |
| `WINETEST_TIMEOUT` | `120` | seconds per test file |
| `WINETEST_WINEDEBUG` | `-all` | `WINEDEBUG` for the tests |
| `WINETEST_DISPLAY` | unset | `DISPLAY` for X11 builds |
| `WINETEST_REPORT_FLAKY` | `0` | count flaky failures |
| `WINETEST_KNOWN_FAILURES` | `known-failures.txt` | trials to ignore |

## Known failures

`known-failures.txt` (one trial name per line, `#` comments) lists files
that fail on a clean tree. They are registered as ignored, so a red run
means a regression. Run them anyway with `--run-ignored all`. To rebuild the
list from a baseline run:

```sh
cargo nextest run --test wine --no-fail-fast 2>&1 \
  | sed -n 's/^ *FAIL .*winetest-runner::wine \(.*\)$/\1/p' | sort -u > known-failures.txt
```

## nextest

`.config/nextest.toml` runs one test file at a time and sets a 180s
backstop timeout above the runner's own. nextest is here to select, shard,
time out and report, not to run test files side by side: Wine's tests are
written to run one after another in one prefix on an otherwise idle
machine, as `winetest.exe` runs them. Every trial also takes a lock in the
scratch directory (`run::run_alone`), so two test files never overlap even
when the runner is started with more threads, or twice on the same
scratch directory. To go faster, use more machines: `--partition hash:K/N`.
