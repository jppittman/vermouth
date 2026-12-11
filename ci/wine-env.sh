# Sourced by everything that runs Wine tests in CI (ci/run-shard.sh, the
# gate's confirm step), so a test file sees the same environment in a full
# run and in a re-run.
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
