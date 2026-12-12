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
