# Sourced by ci/run-shard.sh, the one script that runs Wine tests in CI:
# the suite's runs and the gate's replays (ci/replay-shard.sh) both go
# through it, so a test file sees the same environment in each.
#
# VERMOUTH_CHECK=1: every Rust module that has a check mode runs the C code
# as well and reports any difference as `err:vermouth:... <module>
# mismatch: <what>`. The runner records each distinct mismatch as a failing
# site, so a new one blocks a PR like any new failing check.
export WINETEST_ENV_VERMOUTH_CHECK=1
export WINETEST_WINEDEBUG="-all,err+vermouth"
export WINETEST_DISPLAY="${WINETEST_DISPLAY:-:0}"
[ -z "${XAUTHORITY:-}" ] || export WINETEST_ENV_XAUTHORITY="$XAUTHORITY"
export WINETEST_ENV_PULSE_SERVER="unix:${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/pulse/native"
