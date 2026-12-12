# When broken code reaches main

The rule: if broken code merges, CI let it, and closing that gap is the top
priority. The danger is closing it narrowly: a special case for the one test
that slipped, then another, until the gate is a pile of patches nobody can
reason about. This is the procedure for avoiding that.

An escape is found by `main.yml` (a regression in all three runs that the
parent did not have; it files a `ci-escape` issue), by a person, or by a
game that stops working.

1. **Stop the bleeding.** Revert or fix the commit through a normal PR.
2. **Reproduce the escape as a canary first.** Add a case to
   `ci/winetest-runner/tests/gate_canaries.rs` (or a fixture test) that
   models what happened, and show that it passes the *current* gate. If you
   can't make it pass the current gate, you haven't found the gap yet.
3. **Name the class, not the instance.** Say which layer missed it and why,
   in terms that don't mention the test or module: "a regression that only
   lowers the executed count", not "gdi32:font lost 300 checks".
4. **Fix at the most general level that catches it**, in this order:
   - a new invariant every test file is held to (a new `Signal` in
     `gate.rs`);
   - more coverage (a configuration, platform or test set that wasn't run);
   - and only last, policy data.

   Never add a rule in gate or runner code that names a test, module or
   file.
5. **Generalise the canary.** Before writing the fix, have a second agent
   that has seen only steps 2-3 write two more variants of the canary that
   differ in mechanism. The fix must block all three, and must not block the
   clean canaries.
6. **Log it.** One entry below: date, issue link, class, the layer that
   changed.

If a second escape lands in a class already logged here, the layer that
was meant to own it gets redesigned, not patched again.

## When the gate blocks clean code

A false block is the same bug with the sign flipped, and gets the same
procedure: a canary first (a clean pair of builds the current gate
blocks), the class named without naming a test, the most general fix. It
is never fixed by making one test quieter: no retries, no skip or
quarantine list, no threshold tuned until the incident passes. A gate that
blocks clean PRs gets re-run until green, and then it stops catching real
ones.

## How the suite is run

One test file at a time: in name order, in one prefix per shard, on a
machine doing nothing else. This is what Wine's tests are written for and
how `winetest.exe` and Wine's own CI run them. The test files of a module
create and delete the same registry key; files of different modules share
the clipboard, the focus, the foreground window, local ports, the audio
device and the CPU that every timing check measures. Side by side they
fail in ways neither does alone, and which ones depends on what was
scheduled together, which any change to how long a test takes changes.

- **Nothing runs beside a test file.** The runner holds a lock for the
  whole of each one (`run::run_alone`), whatever it is started with.
  Speed comes from more shards on more machines (`ci/SHARDS`), never from
  two test files on one machine.
- **There is no list of test files that may or may not overlap.** A list
  is a model of what tests share, it is wrong the day a test is added,
  and it names tests. `fake_wine.rs` holds the runner and `nextest.toml`
  to both points.
- **Test files in a shard do share a prefix, one after another.** What an
  earlier file leaves behind is part of what the suite tests, upstream
  too, and it is the same on every run because the order is. A PR that
  changes what a file leaves behind changes its successors, and is blamed
  for it. A prefix per test file was considered and not done: it is not
  how upstream runs, it starts every file with cold services, and it
  would hide exactly that kind of regression.

Do not "fix" a slow suite by running test files side by side again, in
whole or for a list of "safe" modules. That is this section's incident.

## What a run that stopped early can say

A run that crashed or timed out stopped somewhere, and says nothing about
the checks after that point. The gate treats the two kinds of signal
differently there, and the difference is deliberate:

- **A failing check counts wherever it is.** A PR run that fails a check
  no main run showed is blamed for it, even when no main run got far
  enough to pass or fail it. Nothing shows that main fails it too, and if
  it merged it would be main's baseline from then on, where no later
  comparison could find it.
- **A todo check or a skip counts only against main runs that finished.**
  It is not a failure: it says the run got to that line. Where no main run
  finished, the gate reports the file as finished for the first time, with
  its counts, and they become main's baseline at the merge.

Do not "fix" either half into the other. Comparing todo and skips with
runs that stopped blocks every PR that fixes a crash or a timeout.
Excusing failures the same way lets a PR hide them behind such a fix for
good.

## Changing the gate

A PR changes the gate (`ci/`, `.github/`, `rust-toolchain.toml`) or the
product, never both (`pr.yml`).

- A **product PR** is built, run and judged by the base commit's `ci/`.
  Nothing it contains can change how it is judged.
- A **gate-only PR** has main's product, so comparing it with main says
  nothing about the product. What needs judging is the new gate, and two
  things judge it:
  1. *It still blocks what the old gate was specified to block.* The `rust`
     job runs the **base commit's** `tests/gate_canaries.rs` against the
     PR's gate. A PR can add canaries; it cannot drop or loosen one and
     pass.
  2. *It does not block clean code.* The PR is built, run and judged by its
     own `ci/`, against main's baseline, with real noise. The product is
     main's, so every candidate is noise by construction and the verdict
     must be "no regressions".

  So a gate fix lands by itself, without an override, and the route cannot
  wave a product change through: a PR that touches product files is not on
  it.

The canaries reach the gate only through `gate::local` (two trees in, a
verdict out) and the `wtgate` binary, so the gate's insides can change
without touching them. If that entry point itself has to change, do it in
two PRs: add the new one beside the old, then remove the old once main's
canaries no longer call it.

Changing what a canary expects is changing the gate's specification. It
cannot pass rule 1, and that is deliberate: it needs the owner.

## Log

- **2026-12-12, PR #13 (false block; no issue).** First real run of the
  gate, on a PR whose product was main's: 21 of 873 test files were
  candidates, every one noise, and the PR was blocked when re-running them
  outran the time budget. Three classes, none specific to a test:
  1. *A candidate was judged under conditions it was not seen in.* The
     suite runs a shard's files side by side in one prefix; candidates were
     re-run alone, in a prefix reused between re-runs. 17 never reproduced
     and 3 failed 75-100% of the time on both builds in ways the suite
     never shows. The same gap is an escape: a regression that needs a
     neighbouring test, or a fresh prefix, never reproduces alone and was
     cleared (canaries `regression_that_needs_another_test_to_have_run_blocks`,
     `regression_only_in_a_fresh_prefix_blocks`,
     `test_broken_by_what_the_pr_makes_another_test_leave_behind_blocks`;
     the old gate passed all three).
     Layer changed: the confirm step. A candidate is now settled by
     replaying its whole shard on both builds with the suite's own script.
  2. *The cost of settling grew with the noise, on one machine, under a
     fixed budget.* Layer changed: the verdict is a pure function of
     records (`gate::assess`), replays fan out over machines
     (`replay.yml`), and their cost is per shard, not per candidate.
  3. *A shortcut blocked what identical builds do.* "Twice in 20 on the
     PR, never on main" rejected; a test that fails one run in fifteen
     does that on identical builds one time in ten. Layer changed: one rule at
     every sample size (one-sided Fisher exact, p < 0.01), held to a
     false-block rate under 1% at every flake rate by
     `no_flake_rate_blocks_identical_builds`. What this gives up: a new
     flake the PR build shows in fewer than about one run in three
     usually passes the PR gate.

  Not done: step 5's blind variants. The three canaries of class 1 were
  written by the author of the fix.

- **2026-12-12, PR #14 (false block; no issue).** A PR that stopped a
  test file from timing out was blocked for "more todo", 8 replays of 8
  against 0 of 8. Every run of main's build that the file was compared
  with (the three in the baseline, the eight replays) had timed out, with
  no summary line; the PR's runs finished, and reported the todo checks
  they got to.
  Class: *a count was compared with runs that stopped before they could
  have produced it.* Three places had it, none specific to a test:
  1. Todo checks and skips in a PR run that finished, against a baseline
     in which no run did (canaries
     `file_that_now_finishes_is_not_blamed_for_the_todo_checks_it_reaches`,
     `file_that_no_longer_crashes_is_not_blamed_for_the_skips_it_reaches`).
  2. The failure count, which comes from the summary line: main's runs
     printed a failing check and then crashed, the PR's run printed the
     same one and finished, and one failure was "more failures" than none
     (`failure_main_showed_before_it_crashed_is_not_new_when_the_file_finishes`).
  3. Replays: a main replay that stopped early was counted as one that
     did not have the todo or the skip.

  The old gate blocked all three canaries. Layer changed: what a signal
  is compared with (`Signal::is_reach`, `signals`, `judge`); the rule is
  the section "What a run that stopped early can say". A trial that
  raises both kinds of signal is two candidates, since they are settled
  against different main replays. For todo and skips main's rate is taken
  over its replays that finished (`decide_observed`, held under 1% false
  blocks by `no_flake_rate_blocks_a_build_that_finishes_more_often`).

  The hole this could have opened, and why failures were left out of it:
  if a file that newly finishes were excused everything it finds, a PR
  could fix a timeout and break what is behind it, and the next baseline
  would hold the breakage. `main.yml` would not find it either: it
  compares with the parent's baseline, which has the same blind spot. So
  failing checks, check-mode mismatches, and failure counts no printed
  line accounts for still block
  (`failing_check_in_a_file_that_now_finishes_blocks`,
  `check_mode_mismatch_in_a_file_that_no_longer_crashes_blocks`,
  `second_failing_check_behind_the_one_main_crashed_after_blocks`), and
  todo and skips still block against main runs that finished
  (`more_todo_checks_than_main_runs_that_finished_blocks`,
  `more_todo_checks_in_a_file_main_finishes_only_sometimes_blocks`).

  What this gives up, both ways:
  - *Passes:* a PR that turns a crash or timeout into a `skip()` of the
    same region, or adds `todo_wine` in a file no main run finishes. The
    gate has nothing to compare with; it lists the file and its counts
    under "Finished here, never on main" in the PR's summary.
  - *Blocks:* a PR that makes a file finish, where the checks it newly
    reaches fail for reasons main's build shares. There is no evidence
    that main shares them, and the gate will not assume it. That PR needs
    the owner. The same holds in replays: a failure the PR shows is
    weighed against all of main's replays, finished or not.

  Not done: step 5's blind variants (the canaries were written by the
  author of the fix).

- **2026-12-12, PR #14 again (false block; no issue).** With the fix
  above in, the same PR (it makes one test file finish in seconds instead
  of timing out, and touches nothing else) was blocked for three other
  files: two of one module failing 13 and 14 replays of 20 against 1 of
  20 on main's build, and a third executing fewer checks 19 of 20 against
  11 of 20. The two create and delete one registry key of a fixed name,
  as every file of that module does. The suite ran a shard's files four
  at a time in one prefix, and on the PR's build, where the file that no
  longer timed out had moved everything scheduled after it, the two ran
  at the same moment and each deleted the key under the other. (The
  third is likely the same: what else was running when it measured.)
  Class: *test files were run side by side, and they are not written
  for it; which ones collide is decided by the schedule, and a PR changes
  the schedule.* Replaying the shard on both builds made the two builds
  comparable only while both had the same schedule. Much of what the gate
  had been settling as noise looks like the same thing (files that use the
  clipboard, drag and drop, input devices, device installation, a local
  HTTP server: none of them on the list of modules that were kept from
  overlapping, which only knew about windows and audio).
  Layer changed: how the suite is run, not how it is judged. One test
  file at a time (`run::run_alone`, `nextest.toml`), the list of modules
  that must not overlap deleted, and the wall time bought back with more
  shards (`ci/SHARDS`: 4 to 8) and by sharing the replay machines out by
  how long each shard takes (`gate::replay_jobs`). The rule is the
  section "How the suite is run". The gate's code and its canaries are untouched: the canaries
  model state left in a prefix by the file before, which is still how
  the suite runs. `replay_jobs` decides which machine makes which
  replay, and nothing about what a replay is or how it is judged.

  Canary first: `test_files_sharing_state_break_each_other_when_they_overlap`
  (`fake_wine.rs`) is the incident in the old runner's terms, six files
  that create, use and delete one key, run at once; it shows they fail.
  `trials_sharing_state_do_not_interfere_at_any_thread_count` runs the
  same six through the suite's trials at four threads and all pass;
  `a_trial_waits_for_a_test_file_another_process_is_running` holds it
  between processes, which is how nextest starts trials. It is not in
  `gate_canaries.rs` because `gate::local` has always run test files one
  after another: the gate's model of a run was right, and the real runs
  did not match it.

  Considered and not done:
  - *A prefix (and wineserver) per test file, still side by side.* Stops
    the registry collisions. Leaves the display, clipboard, focus, ports,
    audio and CPU shared, so the class stays, and changes what the suite
    tests (see the section).
  - *A prefix and an X display per test file.* The same with two fewer
    things shared; ports, audio and timing remain, and every new kind of
    shared state would be another patch.
  - *Serializing within a module, or a longer list.* A model of what
    tests share, by name. The old list was that, and was wrong.

  What this gives up:
  - *Machine time.* A shard's run costs the sum of its test files instead
    of the longest chain of them; measured cost is in the design
    addendum of this date.
  - *The baseline changes at this merge.* Main's runs from before it were
    made side by side, so this PR's first run differs from them in many
    files, on identical code; the replays (both builds, the new way)
    settle each one as not the PR's. The first main run after the merge
    is the new baseline.
  - *Not covered:* state that survives from one test file to the next in
    a shard is still shared, by design. Machines differ from run to run;
    replays put both builds on one.

  Not done: step 5's blind variants (the tests were written by the
  author of the fix).
