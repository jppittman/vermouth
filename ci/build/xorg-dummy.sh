#!/bin/bash
# Start Xorg with the dummy driver, fvwm and a PulseAudio null sink, as
# Wine's own GitLab CI does (tools/gitlab/test.yml). Prints DISPLAY.
set -Eeuo pipefail
cat >"$HOME/xorg.conf" <<'CONF'
Section "Device"
  Identifier "dummy"
  Driver "dummy"
  VideoRam 32768
EndSection
CONF
echo 'exec /usr/bin/fvwm -f config -c "Style * MwmDecor" -c "Style * UsePPosition" 2>/dev/null' >"$HOME/.xinitrc"
(startx -- -config "$HOME/xorg.conf" :0 >/tmp/xorg.log 2>&1 &)
for _ in $(seq 60); do pgrep fvwm >/dev/null && break; sleep 1; done
pgrep fvwm >/dev/null || { cat /tmp/xorg.log; exit 1; }
pulseaudio --start --exit-idle-time=-1 || true
