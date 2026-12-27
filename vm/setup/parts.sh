#!/bin/sh
# Stages the VM parts (docs/superpowers/specs/2026-10-17-macneutron-vm-setup-design.md §4.2) in <out>: the image build's
# recipes, overlay and wine.tar (build/vm-work/images/setup, from vm/image/build.sh), its cmdline.txt,
# packages.lock and empty state template, and the guest tools run-game.sh and asound.conf use (share/bin). Release
# archives the folder as MacNeutron-<version>-vm-parts.tar.xz; macneutron vm-setup unpacks it into setup/parts.
set -eu
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
W=${BUILD_DIR:-$ROOT/build}/vm-work
I=$W/images
D=${1:?usage: parts.sh <out dir> [wine.app]}
APP=${2:-${BUILD_DIR:-$ROOT/build}/wine-arm64/wine.app}  # whose licence texts the parts carry (the release passes its own)
rm -rf "$D"
mkdir -p "$D/share/bin/lib64" "$D/share/bin/lib"
cp -c -R "$I/setup/recipe" "$I/setup/overlay" "$D/"
cp -c "$I/setup/wine.tar" "$I/cmdline.txt" "$I/packages.lock" "$I/state-template.img" "$I/krun-efi.fd" "$D/"
cp "$W/share/bin/libasound_module_pcm_mn.so" "$W/share/bin/mn-input" "$W/share/bin/steam.exe" "$D/share/bin/"
for l in lib64 lib; do cp "$W/share/bin/$l/libasound_module_pcm_mn.so" "$D/share/bin/$l/"; done
# The licences of what the parts hold, from wine.app (the same Wine, DXMT, FEX and lsteamclient trees' texts).
L=$D/licenses
mkdir -p "$L/dxmt" "$L/edk2"
for d in wine fex lsteamclient macneutron; do cp -R "$APP/Contents/Resources/licenses/$d" "$L/"; done
cp "$I/edk2-LICENSE" "$L/edk2/LICENSE"
cp "$APP/Contents/Resources/DXMT/LICENSE" "$APP/Contents/Resources/DXMT/COPYING.LIB" "$APP/Contents/Resources/DXMT/LICENSE.OLD" \
  "$L/dxmt/"
# DXMT's nvngx.dll is Rust (DXMTRS): Rust's standard library's texts, wine.app's copy of them. Its Direct3D 9 (d3d9.dll):
# its zlib LICENSE and the crates DXMT's Rust links (snmalloc's among them), wine.app's copy;
# it also links DXMTRS's dxmt-util, LGPL-2.1-or-later, whose texts are dxmt/'s (COPYING.LIB, above).
cp -R "$APP/Contents/Resources/licenses/mtld3d/rust" "$L/dxmt/rust"
[ -s "$L/dxmt/rust/COPYRIGHT-library.html" ] || { echo "parts: no Rust standard library notice in $APP" >&2; exit 1; }
mkdir -p "$L/d3d9"
cp -R "$APP/Contents/Resources/licenses/mtld3d/LICENSE" "$APP/Contents/Resources/licenses/mtld3d/crates" "$L/d3d9/"
[ -s "$L/d3d9/crates/INDEX" ] || { echo "parts: no Direct3D 9 crate notices in $APP" >&2; exit 1; }
. "$ROOT/vm/image/alsa-lib.pin"
cat > "$L/README" << EOF
MacNeutron's VM parts: the game VM's own files. macneutron vm-setup builds the VM's images from them and from
Fedora's packages, which it downloads from Fedora to the Mac (MacNeutron ships none of those but one library, below).
- wine.tar: MacNeutron's Wine for x86-64 Linux (LGPL-2.1-or-later, wine/), with DXMT's Direct3D DLLs and its guest
  winemetal.so (LGPL-2.1-or-later, dxmt/; its nvngx.dll, nvapi64.dll, dxgi.dll, d3d10core.dll and winemetal.dll link
  Rust's standard library, dxmt/rust),
  DXMT's Direct3D 9 (d3d9.dll of both widths: zlib, d3d9/LICENSE, altered from mtld3d 0.14.1, with DXMTRS's dxmt-util,
  LGPL-2.1-or-later, dxmt/, linked into it: an LGPL combined work; the crates it links, snmalloc's C++ among them, in
  d3d9/crates, listed in d3d9/crates/INDEX; d3d9.dll also links Rust's standard library, dxmt/rust), and Proton's
  lsteamclient (BSD-3-Clause, lsteamclient/) with MacNeutron's
  Steam forwarder (MIT, macneutron/). Its lib/mn-i386 holds Fedora's alsa-lib for i686 ($ALSA_LIB_NVR:
  libasound.so.2, LGPL-2.1-or-later, COPYING.alsa-lib beside it), for 32-bit games' sound. Its share/fonts holds
  Proton's Windows-named fonts, built from Liberation, Noto, Source Han Sans (SIL OFL 1.1), and UmeFont (free
  license) using Valve's BSD-3-Clause scripts (notices in share/fonts/licenses/; not Microsoft's fonts) as Proton
  names them.
- overlay/: FEX for Linux (MIT, fex/); MacNeutron's tso-litmus and image configuration (MIT, macneutron/); and data
  the image build generated from Fedora's packages with their own tools: the user database (systemd-sysusers), the
  library cache (glibc's ldconfig), the kernel module lists (kmod's depmod, from the kernel's modules), systemd's
  hardware database (from systemd's hwdb files, LGPL-2.1-or-later), and the CA trust bundles (update-ca-trust, from
  ca-certificates: Mozilla's root store, MPL-2.0). Those packages' sources are Fedora's, at the versions in
  packages.lock.
- share/bin: MacNeutron's guest tools (MIT, macneutron/).
- krun-efi.fd: EDK2 ArmVirt UEFI firmware with pre-enrolled Secure Boot keys and TPM 2.0 TCG2 support
  (BSD-2-Clause-Patent, edk2/LICENSE).
The source is in the release's source archive (MacNeutron-<version>-source.tar.gz): wine.tar is this Wine (the
Mac build's tree, our Wine fork), fex.tar is FEX, dxmt.tar is DXMT, lsteamclient.tar is lsteamclient, and MacNeutron.tar holds the
rest; ${ALSA_LIB_SRPM_URL##*/} is Fedora's source of the i686 libasound.
EOF
echo "$D"
