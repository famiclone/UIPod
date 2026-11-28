#!/bin/sh
# UIPod — pure-Rust GPU UI media player for the TrimUI Brick (NextUI).
# Launches our independently-built UIPod SDL application.
PAK_DIR="$(CDPATH= cd -- "$(dirname "$0")" && pwd)"
RBDIR="$PAK_DIR/uipod"
RBDIR_BIND="/tmp/uipod"
cd "$PAK_DIR" || exit 1

# Rockbox stores its config/playlists under HOME; keep it on the SD card.
HOME="$USERDATA_PATH"
export HOME PAK_DIR
export LD_LIBRARY_PATH="$RBDIR${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"

# Per-device sysfs paths (battery/backlight) + integer-ish display zoom value.
if [ "$PLATFORM" = "tg5040" ] && [ "$DEVICE" = "brick" ]; then
  RBDEVICE="TUI-Brick"; . "$RBDIR/systems/tui-brick.sys"
else
  RBDEVICE="fallback"; . "$RBDIR/systems/fallback.sys"
fi

# Ensure EQ presets and AutoEQ directories exist on the SD card before binding.
mkdir -p "$RBDIR/eqs" "$RBDIR/autoeq"

# The app's data dir is built as /tmp/uipod, so bind our pak data there.
if [ ! -f "$RBDIR_BIND/uipod" ]; then
  mkdir -p "$RBDIR_BIND"
  mount --bind "$RBDIR" "$RBDIR_BIND"
fi

# Migrate any pre-rename /tmp/trimpod or legacy skin/font config.cfg references seamlessly.
for cfg in "$RBDIR/config.cfg" "$HOME/.config/rockbox.org/config.cfg"; do
  if [ -f "$cfg" ]; then
    sed -i 's#/tmp/trimpod#/tmp/uipod#g; s#^sbs: .*1ST_GEN_REMIX.*$#sbs: -#; s#^wps: .*1ST_GEN_REMIX.*$#wps: -#; s#^font: .*Geologica\.fnt$#font: -#; s#^font: .*24-ChicagoFLF\.fnt$#font: -#; s/^scroll step: 6$/scroll step: 19/; s/^screen scroll step: 16$/screen scroll step: 51/; s/^scrollbar width: 6$/scrollbar width: 19/' "$cfg"
  fi
done

# --- CPU frequency (runtime-only; restored on exit) --------------------------
# Trimpod owns the CPU Frequency policy IN THE APP (Settings -> Power -> CPU):
# power-target.c is the single source that defines/persists (trimpod/cpu_freq.txt)
# and applies the choice -- at startup and on a live menu change. Here we only
# snapshot the system's original cpufreq state so we can restore it on exit
# (below), so whatever the app sets is never left on the device permanently.
CPUP=/sys/devices/system/cpu/cpufreq/policy0
if [ -d "$CPUP" ]; then
  TRIMPOD_OLD_GOV=$(cat "$CPUP/scaling_governor" 2>/dev/null)
  TRIMPOD_OLD_MIN=$(cat "$CPUP/scaling_min_freq" 2>/dev/null)
  TRIMPOD_OLD_MAX=$(cat "$CPUP/scaling_max_freq" 2>/dev/null)
fi

unset SDL_HQ_SCALER SDL_ROTATION SDL_BLITTER_DISABLED

# Input: the app reads the gamepad (and volume rocker) directly through SDL's
# joystick layer and the power key as an SDL keyboard scancode -- the same way
# NextUI does -- so there is no gptokeyb2 shim to start here.

# Side switch = input lock only. Freeze NextUI's keymon (it buzzes/dims/mutes on
# that switch) while we run; thaw on exit. Fallback: blank MutedVolume @ byte 56.
KEYMON_PIDS="$(pidof keymon.elf 2>/dev/null)"
SHM=/dev/shm/SharedSettings
if [ -f "$SHM" ]; then
  dd if="$SHM" bs=1 skip=56 count=4 of=/tmp/uipod_muted_vol 2>/dev/null
  printf '\273\377\377\377' | dd of="$SHM" bs=1 seek=56 count=4 conv=notrunc 2>/dev/null
fi
[ -n "$KEYMON_PIDS" ] && kill -STOP $KEYMON_PIDS 2>/dev/null

# Audio: 'DAC volume' 160/255 is NextUI's own ceiling (libmsettings SetRawVolume
# never exceeds it), so matching it can't over-drive the little speaker.
# 'digital volume' (0 = loudest) is owned by the app while it runs --
# trimpod-alsa.c writes it on every volume change, so the 0 here is just the
# baseline.  'Soft Volume Master' is the OS softvol stage, which attenuates in
# SOFTWARE and would re-create the quiet-passage gating, so pin it wide open.
# All three are snapshotted and restored on exit.
is_daemon_alive() {
  DAEMON_PID="$(cat /tmp/uipod.pid 2>/dev/null)"
  [ -n "$DAEMON_PID" ] && kill -0 "$DAEMON_PID" 2>/dev/null && \
    tr -d '\0' < "/proc/$DAEMON_PID/cmdline" 2>/dev/null | grep -q uipod
}

DAEMON_WAS_RUNNING=0
if is_daemon_alive; then
  DAEMON_WAS_RUNNING=1
fi

TRIMPOD_DV="$(amixer sget 'digital volume' 2>/dev/null | sed -n 's/.*Mono: \([0-9][0-9]*\).*/\1/p')"
TRIMPOD_DAC="$(amixer sget 'DAC volume' 2>/dev/null | sed -n 's/.*Front Left: \([0-9][0-9]*\).*/\1/p')"
TRIMPOD_SV="$(amixer sget 'Soft Volume Master' 2>/dev/null | sed -n 's/.*Front Left: \([0-9][0-9]*\).*/\1/p')"
# Only reset 'digital volume' to 0 on cold launch; on re-attach, uipod restores
# its saved foreground volume directly without a transient 0 dB spike.
if [ "$DAEMON_WAS_RUNNING" = "0" ]; then
  [ -n "$TRIMPOD_DV" ] && amixer -q sset 'digital volume' 0 2>/dev/null
fi
[ -n "$TRIMPOD_DAC" ] && amixer -q sset 'DAC volume'     160 2>/dev/null
[ -n "$TRIMPOD_SV" ]  && amixer -q sset 'Soft Volume Master' 255 2>/dev/null
# Bluetooth needs nothing here: trimpod-alsa.c drives the device's own A2DP
# volume, so the level the user leaves is the level system keeps.
# NextUI at volume 0 (or side-switch mute) ALSO latches the speaker driver's
# hard mute (/sys/class/speaker/mute), which survives into our session and
# silences Trimpod regardless of its own volume.  Unmute for the session and
# restore the user's NextUI state on full exit.
SPK_MUTE=/sys/class/speaker/mute
if [ "$DAEMON_WAS_RUNNING" = "0" ]; then
  TRIMPOD_SPK_MUTE="$(cat "$SPK_MUTE" 2>/dev/null)"
  [ -n "$TRIMPOD_SPK_MUTE" ] && printf '%s' "$TRIMPOD_SPK_MUTE" > /tmp/uipod_orig_spk_mute 2>/dev/null
fi
[ -w "$SPK_MUTE" ] && echo 0 > "$SPK_MUTE" 2>/dev/null

# USB file transfer: the app runs mtp.sh start/stop as USB power comes and goes,
# so a connected computer sees the SD card over MTP; exit runs stop.
[ -n "$MTP_GADGET" ] && export MTP_SCRIPT="$(pwd)/mtp.sh"

SIGNAL_EXIT=0

cleanup() {
  if [ "$SIGNAL_EXIT" = "1" ] && is_daemon_alive; then
    kill -TERM "$DAEMON_PID" 2>/dev/null
    sleep 0.2 2>/dev/null || sleep 1
  fi

  [ -n "$KEYMON_PIDS" ] && kill -CONT $KEYMON_PIDS 2>/dev/null
  [ -f /tmp/uipod_muted_vol ] && dd if=/tmp/uipod_muted_vol of=/dev/shm/SharedSettings bs=1 seek=56 count=4 conv=notrunc 2>/dev/null
  [ -n "$TRIMPOD_DV" ] && amixer -q sset "digital volume" "$TRIMPOD_DV" 2>/dev/null
  [ -n "$TRIMPOD_DAC" ] && amixer -q sset "DAC volume" "$TRIMPOD_DAC" 2>/dev/null
  [ -n "$TRIMPOD_SV" ] && amixer -q sset "Soft Volume Master" "$TRIMPOD_SV" 2>/dev/null
  if [ -d "$CPUP" ] && [ -n "$TRIMPOD_OLD_GOV" ]; then
    echo 408000 > "$CPUP/scaling_min_freq"
    echo "$TRIMPOD_OLD_MAX" > "$CPUP/scaling_max_freq"
    echo "$TRIMPOD_OLD_MIN" > "$CPUP/scaling_min_freq"
    echo "$TRIMPOD_OLD_GOV" > "$CPUP/scaling_governor"
  fi
  if [ -n "$LCD_ON_COMMAND" ]; then
    echo "$LCD_ON_COMMAND" > "$SYSFS_BL_COMMAND" 2>/dev/null
    echo "$BL_NAME" > "$SYSFS_BL_NAME" 2>/dev/null
    echo 1 > "$SYSFS_BL_START" 2>/dev/null
  fi

  # If uipod minimized to background, keep the daemon and /tmp/uipod bind mount alive!
  if is_daemon_alive; then
    return
  fi

  kill -9 "$(pidof uipod)"   2>/dev/null
  killall -9 tplayerslave ffprobe ffmpeg umtprd 2>/dev/null
  rm -f /tmp/uipod.sock /tmp/uipod.pid /tmp/uipod_muted_vol 2>/dev/null
  if [ -f /tmp/uipod_orig_spk_mute ]; then
    ORIG_SPK_MUTE="$(cat /tmp/uipod_orig_spk_mute 2>/dev/null)"
    [ -n "$ORIG_SPK_MUTE" ] && echo "$ORIG_SPK_MUTE" > "$SPK_MUTE" 2>/dev/null
    rm -f /tmp/uipod_orig_spk_mute 2>/dev/null
  fi
  [ -n "$MTP_SCRIPT" ] && sh "$MTP_SCRIPT" stop
  # Re-enable the battery charger (AXP2202 reg 0x19 bit 1) on exit, in case the
  # in-app Charge Limit had disabled it -- guaranteed even on SIGKILL of the
  # binary, which the in-app code can't catch.  Skipped when the standalone
  # Battery Care daemon is running, since it owns the bit (the two never fight).
  BC_REGS=/sys/kernel/debug/regmap/6-0034/registers
  BC_PID=$(cat /tmp/battery-care-daemon.pid 2>/dev/null)
  if [ -f "$BC_REGS" ] && ! { [ -n "$BC_PID" ] && tr -d '\0' < "/proc/$BC_PID/cmdline" 2>/dev/null | grep -q battery-care-daemon; }; then
    bcval=$(grep '^19:' "$BC_REGS" 2>/dev/null | awk '{print $2}')
    [ -n "$bcval" ] && printf '19 %02x\n' "$(( 0x$bcval | 2 ))" > "$BC_REGS" 2>/dev/null
  fi
  while mount 2>/dev/null | grep -q "$RBDIR_BIND"; do umount -l "$RBDIR_BIND" 2>/dev/null; done
  rmdir "$RBDIR_BIND" 2>/dev/null   # drop the empty mountpoint dir, not just the mount
  # tg5040: power off here (shutdown.sh); NextUI's poweroff_next reboots instead.
  if [ -f /tmp/poweroff ] && [ "$PLATFORM" = "tg5040" ] && [ -w /sys/class/axp/axp_reg ]; then
    rm -f /tmp/poweroff
    exec sh "$PAK_DIR/shutdown.sh"
  fi
}
trap cleanup EXIT
trap 'SIGNAL_EXIT=1; exit' INT TERM HUP

if [ "${UIPOD_NO_DAEMON:-0}" = "1" ] || [ "${1:-}" = "--no-daemon" ]; then
  "$RBDIR/uipod" --no-daemon --zoom "$ZOOMVAL"
  CLIENT_RC=$?
else
  "$RBDIR/uipod" --client --zoom "$ZOOMVAL"
  CLIENT_RC=$?
  if [ "$CLIENT_RC" != "0" ]; then
    rm -f /tmp/uipod.sock /tmp/uipod.pid 2>/dev/null
    kill -9 "$(pidof uipod)" 2>/dev/null
  fi
fi
exit "$CLIENT_RC"
