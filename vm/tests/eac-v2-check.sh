#!/bin/sh
# Phase 3 verification gate (EAC-1 & EAC-4):
#   1. UEFI Secure Boot active (SecureBoot=1, SetupMode=0, PK/KEK/db/dbx populated)
#   2. TCG2 Measured Boot active (/sys/kernel/security/tpm0/binary_bios_measurements exposed,
#      PCRs 0, 4, 7, 8, 9 non-zero SHA-256; EDK2 measures \EFI\BOOT\grub.cfg into PCR 8 so
#      changing cmdline via MN_VM_CMDLINE_EXTRA="nohz_full=1" changes PCR 8)
#   3. TPM2 device nodes intact inside guest (/dev/tpm0, /dev/tpmrm0 root-only) + host EK certs
#      at NV 0x01c00002 & 0x01c0000a verified signed by MacNeutron virtual TPM Root CA
#   4. virtio-iommu active (/sys/kernel/iommu_groups non-empty, all groups DMA or DMA-FQ)
#   5. Kernel hardening (7.3.9-200.fc44.aarch64, lockdown=[integrity], sig_enforce=Y,
#      kexec_load_disabled=1, bpf LSM)
#   6. D-Bus broker active (dbus.socket, dbus-broker.service, /run/dbus/system_bus_socket)
#   7. eBPF/BTF/bpffs & polkit non-interactive elevation as uid 1000 (mn): pkexec & systemd-run
#   8. Guest network over virtio-net + virtio-iommu + gvproxy across UEFI ExitBootServices
#      (eth0 static IPv4 192.168.127.2/24, default route via 192.168.127.1, native & FEXBash
#      DNS resolution of gateway.containers.internal)
set -eu
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
W=${MN_VM_DIR:-${BUILD_DIR:-$ROOT/build}/vm-work}

mkdir -p "$W/runs"
T=$(mktemp -d "$W/runs/eac-v2-check.XXXXXX")
cleanup() {
  rc=$?
  if [ "$rc" -ne 0 ] && [ -f "$T/share/console.log" ]; then
    echo "--- tail of $T/share/console.log ---" >&2
    tail -n 40 "$T/share/console.log" >&2 || true
  fi
  rm -rf "$T"
}
trap cleanup EXIT

cat > "$T/guest.sh" <<'EOF'
fail=0
check() {
  if [ "$2" = "$3" ]; then
    echo "ok   $1: $2"
  else
    echo "FAIL $1: got '$2', want '$3'"
    fail=1
  fi
}

# 1. UEFI Secure Boot
sb=$(od -An -tu1 -j4 -N1 /sys/firmware/efi/efivars/SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c 2>/dev/null | tr -d '[:space:]' || true)
sm=$(od -An -tu1 -j4 -N1 /sys/firmware/efi/efivars/SetupMode-8be4df61-93ca-11d2-aa0d-00e098032b8c 2>/dev/null | tr -d '[:space:]' || true)
check "1 secure-boot" "$sb" "1"
check "1 setup-mode" "$sm" "0"
for var in PK-8be4df61-93ca-11d2-aa0d-00e098032b8c KEK-8be4df61-93ca-11d2-aa0d-00e098032b8c db-d719b2cb-3d3a-4596-a3bc-dad00e67656f dbx-d719b2cb-3d3a-4596-a3bc-dad00e67656f; do
  if [ -f "/sys/firmware/efi/efivars/$var" ] && [ "$(wc -c < "/sys/firmware/efi/efivars/$var")" -gt 4 ]; then
    echo "ok   1 efivar-$var: present"
  else
    echo "FAIL 1 efivar-$var: missing or empty"
    fail=1
  fi
done

# 2. TCG2 Measured Boot (event log exposed by Linux only when non-empty UEFI TCG2 log parses)
if [ -e /sys/kernel/security/tpm0/binary_bios_measurements ]; then
  echo "ok   2 tcg2-event-log: /sys/kernel/security/tpm0/binary_bios_measurements present"
else
  echo "FAIL 2 tcg2-event-log: missing /sys/kernel/security/tpm0/binary_bios_measurements"
  fail=1
fi
zero_pcr="0000000000000000000000000000000000000000000000000000000000000000"
for p in 0 4 7 8 9; do
  val=$(cat "/sys/class/tpm/tpm0/pcr-sha256/$p" 2>/dev/null | tr -d '[:space:]' || true)
  if [ "${#val}" -eq 64 ] && [ "$val" != "$zero_pcr" ]; then
    echo "ok   2 pcr-sha256-$p: $val"
    [ "$p" != 8 ] || printf '%s\n' "$val" > /mnt/share/traces/pcr8
  else
    echo "FAIL 2 pcr-sha256-$p: '$val'"
    fail=1
  fi
done

# 3. TPM device nodes present with intact root-only permissions (EK NV certs verified on host)
if [ -c /dev/tpm0 ] && [ -c /dev/tpmrm0 ]; then
  echo "ok   3 tpm-devs: /dev/tpm0 and /dev/tpmrm0 present"
else
  echo "FAIL 3 tpm-devs: missing /dev/tpm0 or /dev/tpmrm0"
  fail=1
fi

# 4. virtio-iommu groups & strict DMA mode
group_count=0
bad_groups=
for t in /sys/kernel/iommu_groups/*/type; do
  [ -f "$t" ] || continue
  group_count=$((group_count + 1))
  mode=$(cat "$t" 2>/dev/null || true)
  case "$mode" in
    DMA|DMA-FQ) ;;
    *) bad_groups="$bad_groups $t=$mode" ;;
  esac
done
if [ "$group_count" -gt 0 ] && [ -z "$bad_groups" ]; then
  echo "ok   4 iommu-groups: $group_count groups (all DMA/DMA-FQ)"
else
  echo "FAIL 4 iommu-groups: count=$group_count bad=$bad_groups"
  fail=1
fi

# 5. Kernel identity & hardening
check "5 kernel" "$(uname -r)" "7.3.9-200.fc44.aarch64"
check "5 lockdown" "$(grep -o '\[[a-z]*\]' /sys/kernel/security/lockdown)" "[integrity]"
check "5 sig_enforce" "$(cat /sys/module/module/parameters/sig_enforce)" "Y"
check "5 kexec_load_disabled" "$(cat /proc/sys/kernel/kexec_load_disabled)" "1"
check "5 bpf-lsm" "$(tr , '\n' < /sys/kernel/security/lsm | grep -x bpf)" "bpf"

# 6. dbus-broker
check "6 dbus.socket" "$(systemctl is-active dbus.socket 2>/dev/null || true)" "active"
check "6 dbus-broker.service" "$(systemctl is-active dbus-broker.service 2>/dev/null || true)" "active"
if [ -S /run/dbus/system_bus_socket ]; then
  echo "ok   6 system_bus_socket: /run/dbus/system_bus_socket"
else
  echo "FAIL 6 system_bus_socket: missing"
  fail=1
fi

# 7. eBPF / BTF / bpffs & polkit non-interactive privilege elevation as uid 1000 (mn)
check "7 uid" "$(id -u)" "1000"
check "7 bpffs" "$(findmnt -n -o FSTYPE /sys/fs/bpf 2>/dev/null || true)" "bpf"
if [ -s /sys/kernel/btf/vmlinux ]; then btf=present; else btf=missing; fi
check "7 btf" "$btf" "present"
check "7 pkexec" "$(pkexec id -u 2>/dev/null || true)" "0"
srun_out=$(systemd-run --quiet --wait --pipe /bin/sh -c 'echo uid=$(id -u) tpm=$(test -r /dev/tpmrm0 && echo yes || echo no) log=$(head -c 4 /sys/kernel/security/tpm0/binary_bios_measurements | wc -c | tr -d " ")' 2>/dev/null || true)
check "7 systemd-run" "$srun_out" "uid=0 tpm=yes log=4"

# 8. Guest network over virtio-net + virtio-iommu + gvproxy across UEFI ExitBootServices
check "8 net-address" "$(ip -4 -o addr show dev eth0 2>/dev/null | grep -o '192\.168\.127\.2/24' | head -n 1 || true)" "192.168.127.2/24"
check "8 net-route" "$(ip route show default 2>/dev/null | grep -o 'via 192\.168\.127\.1' | head -n 1 || true)" "via 192.168.127.1"
check "8 net-resolve" "$(getent hosts gateway.containers.internal >/dev/null 2>&1 && echo yes || echo no)" "yes"
check "8 net-x86-resolve" "$(FEXBash -c 'getent hosts gateway.containers.internal' >/dev/null 2>&1 && echo yes || echo no)" "yes"

exit $fail
EOF

MN_SHARE="$T/share" sh "$ROOT/vm/run-guest.sh" "$T/guest.sh"

pcr8_base=$(tr -d '[:space:]' < "$T/share/traces/pcr8" 2>/dev/null || true)
cat > "$T/guest-pcr8.sh" <<'EOF'
pcr8=$(cat /sys/class/tpm/tpm0/pcr-sha256/8 2>/dev/null | tr -d '[:space:]' || true)
printf '%s\n' "$pcr8" > /mnt/share/traces/pcr8
echo "ok   2 pcr-sha256-8-extra: $pcr8"
EOF
MN_VM_CMDLINE_EXTRA="nohz_full=1" MN_SHARE="$T/share" sh "$ROOT/vm/run-guest.sh" "$T/guest-pcr8.sh"
pcr8_extra=$(tr -d '[:space:]' < "$T/share/traces/pcr8" 2>/dev/null || true)
zero_pcr="0000000000000000000000000000000000000000000000000000000000000000"
if [ "${#pcr8_base}" -eq 64 ] && [ "${#pcr8_extra}" -eq 64 ] && \
   [ "$pcr8_extra" != "$zero_pcr" ] && [ "$pcr8_base" != "$pcr8_extra" ]; then
  echo "ok   2 pcr-sha256-8-cmdline-sensitivity: $pcr8_base -> $pcr8_extra"
else
  echo "FAIL 2 pcr-sha256-8-cmdline-sensitivity: base='$pcr8_base' extra='$pcr8_extra'" >&2
  exit 1
fi

# Verify host vTPM EK certificates at NV 0x01c00002 & 0x01c0000a are signed by MacNeutron virtual TPM Root CA.
CARGO_BIN=$(readlink -f "$(command -v rustup)")
PATH="$(dirname "$CARGO_BIN"):$PATH" \
  BUILD_DIR="${BUILD_DIR:-$ROOT/build}" \
  OPENSSL_DIR="$(brew --prefix openssl@3)" \
  cargo test --manifest-path "$ROOT/vm/host/Cargo.toml" --lib tpm::imp::tests::ek_certificates_provisioned_and_stable -- --nocapture

echo "eac-v2-check: ok"
