# Milestone 4c gate in the guest (spec §8, 4c): SMITE 2 renders through the host. DXMT presents in the host's window;
# the Mac grades the host's present counts and frame probes (present-gate.sh). Run with --steam-appid 2437170
# --ram-mib 16384 (Steam forwarded to Mac Steam) and SMITE 2 in the Mac's Steam library (shared read-only at
# /mnt/games). Needs in the share, never committed (Valve's files), as eac.sh:
#   valve/steamclient64.dll  Valve's signed client DLL (Proton's legacycompat copy), as MacNeutron's launcher installs
#   bin/steam.exe            our x86-64 bridge steam.exe
# The game runs as Steam runs it: Steam's launch entry (public appinfo), -NOEAC included; the EAC bootstrapper's path
# is 3c's (eac.sh). Prints whether Steam initialised (the game's log, through the Steam forwarder), the game's first
# D3D12 log lines and the end of Wine's output; the whole game log and Wine output go to /mnt/share/traces/smite2.
# Exits 2 if a file is missing.
export WINEPREFIX=/home/mn/smite2 SteamAppId=2437170 SteamGameId=2437170 DISPLAY=:0 PATH=/opt/mn-wine/bin:$PATH
export WINEDEBUG=-all
# As MacNeutron's launcher (LaunchEnvironment.swift): Wine's builtin libxess answers XeSS with MetalFX's upscaler
# through DXMT (Intel's own XeSS takes its non-Intel DP4a path, a few frames a second; MACNEUTRON_XESS=1 keeps it), and
# MACNEUTRON_DLSS=1 turns DXMT's NVIDIA extension on: DXMT's signed nvapi64 and nvngx answer DLSS with MetalFX.
# play-smite2.sh puts the Mac's values of both before this.
mn_overrides=""
[ "${MACNEUTRON_XESS:-}" != 1 ] && mn_overrides="libxess,libxess_dx11=b"
[ "${MACNEUTRON_FSR:-}" != 1 ] && mn_overrides="${mn_overrides:+$mn_overrides;}amd_fidelityfx_dx12,amd_fidelityfx_upscaler_dx12=b"
[ -n "$mn_overrides" ] && export WINEDLLOVERRIDES="${WINEDLLOVERRIDES:+${WINEDLLOVERRIDES};}$mn_overrides"
[ "${MACNEUTRON_DLSS:-}" = 1 ] && [ -z "${DXMT_ENABLE_NVEXT:-}" ] && export DXMT_ENABLE_NVEXT=1
RUN=${SMITE2_RUN_SECONDS:-180}
G="/mnt/games/SMITE 2/Windows"
for f in "$G/Hemingway.exe" /mnt/share/valve/steamclient64.dll /mnt/share/bin/steam.exe; do
  [ -f "$f" ] || { echo "missing: $f"; exit 2; }
done
# The X screen is the Mac's display (MN_SCREEN, as run-game.sh): games are offered its resolution and those below.
Xvfb :0 -screen 0 "${MN_SCREEN:-1920x1080}x24" -nolisten tcp >/dev/null 2>&1 &
# MACNEUTRON_VM_PROFILE=1 (bench-smite2.sh's header): every thread's CPU every 5 s, as run-game.sh keeps it.
[ "${MACNEUTRON_VM_PROFILE:-}" = 1 ] && top -b -H -d 5 -w 512 > /mnt/share/traces/profile.txt 2>&1 &
# The window's keyboard and mouse (vm/guest/mn-input.c), into Xvfb.
[ -x /mnt/share/bin/mn-input ] && /mnt/share/bin/mn-input :0 > /home/mn/mn-input.log 2>&1 &
mkdir -p /home/mn
# A VM that died mid-wineboot leaves DLLs of 0 bytes on the state disk, which wineboot then keeps (they aren't its fake
# DLLs): remove them, and it writes them again.
find "$WINEPREFIX/drive_c/windows" -name '*.dll' -size 0 -delete 2>/dev/null
WINEDLLOVERRIDES="mscoree,mshtml=" wineboot -u >/dev/null 2>&1
# Xvfb has one mode and can't change it: Wine must emulate a modeset for a game's exclusive-fullscreen switch to a
# resolution below MN_SCREEN (win32u sysparams.c), and an invisible crash dialog or Dr. Watson must not hold the prefix
# (as run-game.sh does for the launcher's prefix; the smite2 dev prefix never had these). Once per prefix.
if ! grep -q '^"EmulateModeset"="Y"' "$WINEPREFIX/user.reg" 2>/dev/null ||
   ! grep -q '^"ShowCrashDialog"=dword:00000000' "$WINEPREFIX/user.reg" 2>/dev/null ||
   ! sed -n '/^\[Software\\\\Microsoft\\\\Windows NT\\\\CurrentVersion\\\\AeDebug\]/,/^\[/p' "$WINEPREFIX/system.reg" 2>/dev/null | grep -q '^"Auto"="0"' ||
   ! sed -n '/^\[Software\\\\Wow6432Node\\\\Microsoft\\\\Windows NT\\\\CurrentVersion\\\\AeDebug\]/,/^\[/p' "$WINEPREFIX/system.reg" 2>/dev/null | grep -q '^"Auto"="0"'; then
  {
    printf 'Windows Registry Editor Version 5.00\n\n'
    printf '[HKEY_CURRENT_USER\\Software\\Wine\\X11 Driver]\n"EmulateModeset"="Y"\n\n'
    printf '[HKEY_CURRENT_USER\\Software\\Wine\\WineDbg]\n"ShowCrashDialog"=dword:00000000\n\n'
    printf '[HKEY_LOCAL_MACHINE\\Software\\Microsoft\\Windows NT\\CurrentVersion\\AeDebug]\n"Auto"="0"\n\n'
    printf '[HKEY_LOCAL_MACHINE\\Software\\Wow6432Node\\Microsoft\\Windows NT\\CurrentVersion\\AeDebug]\n"Auto"="0"\n'
  } > /tmp/mn-smite2-init.reg
  wine reg import 'Z:\tmp\mn-smite2-init.reg' >/dev/null 2>&1
  rm -f /tmp/mn-smite2-init.reg
  wineserver -k; wineserver -w
fi
# MACNEUTRON_VM_D3D=forward (present-gate.sh forward): the game's Direct3D through mnd3d.dll to the host's native DXMT.
. /opt/mn-wine/lib/wine/mn-d3d/prefix.sh
STEAM="$WINEPREFIX/drive_c/Program Files (x86)/Steam"
mkdir -p "$STEAM"
cp /mnt/share/bin/steam.exe "$STEAM/steam.exe"
cp /mnt/share/bin/steam.exe "$WINEPREFIX/drive_c/windows/system32/steam.exe"  # the one Proton runs (run-game.sh)
cp /mnt/share/valve/steamclient64.dll "$STEAM/steamclient64.dll"
LOGS="$WINEPREFIX/drive_c/users/$(id -un)/AppData/Local/SMITE2Alpha/Saved/Logs"
rm -rf "$LOGS"  # a log left by an earlier run must not pass for this one
cd "$G"
start=$(date +%s)
# A game's crash reporter (Unreal's CrashReportClient) opens on Xvfb where nobody sees it and waits, so steam.exe waits
# for it and the VM never powers off (SMITE 2's crash held its VM). One that's been up a moment has written its report:
# keep it in the share, then end the prefix. (As run-game.sh's mn_crash_watch, trimmed for this dev script.)
mn_crash_pid() {
  # The guest has no awk: comm lower-cased, matched as the engines' reporter names (comm is Linux's 15 characters).
  ps -eo pid=,comm= 2>/dev/null | while read -r pid name; do
    n=$(printf '%s' "$name" | tr '[:upper:]' '[:lower:]')
    case $n in
      crashreport*|crashpad*|bugsplat*|werfault*|unitycrash*|breakpad*|sentry*|bugtrap*|exceptionhandler*)
        printf '%s' "$pid"; break ;;
    esac
  done
}
mn_crash_watch() {
  while :; do
    sleep "${MN_CRASH_POLL:-1}"
    [ ! -e /mnt/share/traces/crash ] || return 0
    hit=$(mn_crash_pid)
    [ -n "$hit" ] || continue
    d=/mnt/share/traces/crash-report
    rm -rf "$d"; mkdir -p "$d"
    ps -eo pid=,ppid=,comm=,args= > "$d/ps.txt" 2>/dev/null || :
    { echo "when=$(date -u +%FT%TZ 2>/dev/null || date)"; echo "reporter_pid=$hit"; } \
      > /mnt/share/traces/.crash.tmp 2>/dev/null || :
    mv /mnt/share/traces/.crash.tmp /mnt/share/traces/crash 2>/dev/null || :
    sleep "${MN_CRASH_GRACE:-10}"
    wineserver -k 2>/dev/null || :
    return 0
  done
}
rm -f /mnt/share/traces/crash; rm -rf /mnt/share/traces/crash-report
mkdir -p /mnt/share/traces
mn_crash_watch &
mn_crash_watch_pid=$!
# As Proton runs it (run-game.sh): Wine's x86-64 loader through its preloader, never re-executed
# (WINELOADERNOEXEC). The `wine` command restarts steam.exe through start.exe, which waits for it, while steam.exe waits
# for every program in the prefix to end: start.exe never did, so the VM never powered off after the game quit
# (vm/tests/game-exit.sh). steam.exe runs from system32 (the copy Proton runs), not the Steam folder.
L=/opt/mn-wine/lib/wine/x86_64-unix
WINELOADERNOEXEC=1 timeout -s KILL "$RUN" "$L/wine-preloader" "$L/wine" 'C:\windows\system32\steam.exe' \
  'Z:\mnt\games\SMITE 2\Windows\Hemingway.exe' \
  -homedir=SMITE2Alpha -d3d12 -game -oss=SteamV2 -RallyHereURL=https://api-smite2.titanforgegames.com -NOEAC \
  > /home/mn/smite2-run.log 2>&1
status=$?
kill "$mn_crash_watch_pid" 2>/dev/null || :
echo "ran $(( $(date +%s) - start )) s, status $status"
timeout 20 wineserver -k
# A killed game takes a while to go: wait for its processes, and a second for the host to see its GPU context end
# (it logs the drawables presented then), or the poweroff can come first.
i=0
while grep -lq 'Hemingway[-.]' /proc/[0-9]*/cmdline 2>/dev/null && [ $i -lt 30 ]; do sleep 1; i=$((i + 1)); done
sleep 1
find "$LOGS" -name '*.log' -exec cat {} + 2>/dev/null | tr -d '\r' > /home/mn/smite2-game.log
mkdir -p /mnt/share/traces/smite2
cp /home/mn/smite2-game.log /mnt/share/traces/smite2/game.log
tr -d '\r' < /home/mn/smite2-run.log > /mnt/share/traces/smite2/wine.log
if grep -q 'STEAM: \[AppId: 2437170\] Client API initialized 1' /home/mn/smite2-game.log; then echo "steam: initialised"
else echo "steam: not initialised"; fi
echo "--- the game's D3D12 lines"
grep -E 'LogD3D12RHI|LogRHI' /home/mn/smite2-game.log | head -n 30
echo "--- Wine's output"
tr -d '\r' < /home/mn/smite2-run.log | tail -n 40
