#!/bin/sh
# xcrun for DXMT's meson build (wine-arm64/build.sh step 7; arm64 release Ruling 20). DXMT compiles each .metal file as
# `xcrun -sdk macosx metal -o <out> -c <in> <args>...`; metal writes <in>'s absolute path into the AIR module
# (air.source_file_name, which DXMT's airconv erases before it links the module) and ignores -ffile-prefix-map. So the
# file goes in on stdin, with its folder on the include path (its quoted includes) and its own name as the main file's
# (the module name and static initialisers' names stay as they were): the same module without that path. Anything
# else is xcrun's.
if [ -z "${DEVELOPER_DIR:-}" ] && ! /usr/bin/xcrun --find clang >/dev/null 2>&1; then
  for d in /Applications/Xcode.app/Contents/Developer /Library/Developer/CommandLineTools; do
    if [ -d "$d" ]; then
      DEVELOPER_DIR=$d
      export DEVELOPER_DIR
      break
    fi
  done
fi
if [ $# -ge 7 ] && [ "$1 $2 $3 $4 $6" = "-sdk macosx metal -o -c" ]; then
  out=$5 in=$7
  shift 7
  set -- -sdk macosx metal -x metal -I "$(dirname "$in")" -Xclang -main-file-name \
    -Xclang "$(basename "$in")" -o "$out" -c - "$@"
  exec < "$in"
fi
if [ $# -ge 3 ] && { [ "$1 $2 $3" = "-sdk macosx metal" ] || [ "$1 $2 $3" = "-sdk macosx metallib" ]; }; then
  tc=
  for p in /private/var/run/com.apple.security.cryptexd/mnt/com.apple.MobileAsset.MetalToolchain-*/Metal.xctoolchain/ToolchainInfo.plist; do
    [ -r "$p" ] || continue
    tc=$(/usr/bin/plutil -extract Identifier raw "$p" 2>/dev/null) || tc=
    [ -n "$tc" ] && break
  done
  if [ -n "$tc" ]; then
    set -- --toolchain "$tc" "$@"
  elif ! /usr/bin/xcrun -sdk macosx metal --version >/dev/null 2>&1; then
    tc=$(/usr/bin/xcodebuild -showComponent MetalToolchain 2>/dev/null | /usr/bin/awk -F': ' '/^Toolchain Identifier:/ {print $2; exit}')
    [ -n "$tc" ] && set -- --toolchain "$tc" "$@"
  fi
fi
exec /usr/bin/xcrun "$@"
