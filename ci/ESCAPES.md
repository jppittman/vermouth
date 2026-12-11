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

## Log

_None yet._
