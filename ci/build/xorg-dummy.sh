#!/bin/bash
# Start Xorg with the dummy driver, fvwm and a PulseAudio null sink, as
# Wine's own GitLab CI does (tools/gitlab/test.yml), on display $1 (:0).
set -Eeuo pipefail
display=${1:-:0}
n=${display#:}
cat >"$HOME/xorg$n.conf" <<'CONF'
Section "Device"
  Identifier "dummy"
  Driver "dummy"
  VideoRam 32768
EndSection
CONF
# Xorg runs as root (its wrapper refuses non-console users); clients
# connect as the runner user, which the local socket allows.
(sudo Xorg "$display" -config "$HOME/xorg$n.conf" -noreset -nolisten tcp >"/tmp/xorg$n.log" 2>&1 &)
for _ in $(seq 60); do DISPLAY=$display xdpyinfo >/dev/null 2>&1 && break; sleep 1; done
DISPLAY=$display xdpyinfo >/dev/null 2>&1 || { cat "/tmp/xorg$n.log"; exit 1; }
(DISPLAY=$display fvwm -f config -c "Style * MwmDecor" -c "Style * UsePPosition" >/dev/null 2>&1 &)
pulseaudio --check 2>/dev/null || pulseaudio --start --exit-idle-time=-1 || true
