#!/bin/sh
# Builds MacNeutron's standalone EDK2 ArmVirt UEFI firmware (`krun-efi.fd`) inside the Fedora 44 builder VM.
#
# Output:
#   $OUT/krun-efi.fd   (4 MiB image: code + pre-enrolled authenticated varstore for EmuVariableFvbRuntimeDxe)
#   $OUT/edk2-LICENSE  (EDK2 BSD-2-Clause-Patent license text)
set -eu

OUT="${OUT:-/mnt/out}"
WORK="${WORK:-/var/tmp/mn-efi}"
MN_OWNER_GUID="4d4e5545-4649-0001-8000-6d61636e6575"
MS_GUID="77fa9abd-0359-4d32-bd60-28f4e78f784b"
FEDORA_GUID="d719b2cb-3d3a-4596-a3bc-dad00e67656f"

mkdir -p "$OUT" "$WORK"

# Ensure build dependencies and certificate packages are present.
sudo dnf install -y \
  rpm-build \
  edk2-tools \
  edk2-aarch64 \
  python3-virt-firmware \
  virt-sb-certs \
  gcc \
  gcc-c++ \
  make \
  acpica-tools \
  nasm \
  libuuid-devel \
  openssl \
  git \
  'perl(FindBin)' \
  'perl(File::Compare)' \
  'perl(File::Copy)' \
  'perl(IPC::Cmd)' \
  'perl(JSON)' \
  'perl(Time::Piece)'

# Reuse an existing prepared edk2 source tree if available, otherwise unpack from Fedora's SRPM.
SRC=""
if [ -d /var/tmp/mn-edk2-rpm/BUILD ]; then
  SRC="$(find /var/tmp/mn-edk2-rpm/BUILD -maxdepth 2 -type d -name 'edk2-*' ! -name '*-build' | head -n 1 || true)"
fi
if [ -z "$SRC" ] || [ ! -d "$SRC/ArmVirtPkg" ]; then
  mkdir -p "$WORK/rpm/BUILD" "$WORK/rpm/RPMS" "$WORK/rpm/SOURCES" "$WORK/rpm/SPECS" "$WORK/rpm/SRPMS"
  if ! ls "$WORK"/edk2-*.src.rpm >/dev/null 2>&1; then
    dnf download --source --destdir="$WORK" edk2
  fi
  SRPM="$(ls "$WORK"/edk2-*.src.rpm | head -n 1)"
  rpm -ivh --define "_topdir $WORK/rpm" "$SRPM"
  rpmbuild --nodeps --define "_topdir $WORK/rpm" -bp "$WORK/rpm/SPECS/edk2.spec"
  SRC="$(find "$WORK/rpm/BUILD" -maxdepth 2 -type d -name 'edk2-*' ! -name '*-build' | head -n 1)"
fi

test -d "$SRC/ArmVirtPkg"
echo "Using EDK2 source tree: $SRC"

# Configure ArmVirtKrun platform files and map the embedded ROM varstore template in QemuVirtMemInfoLib.
python3 - "$SRC" <<'PY'
import pathlib, re, sys

src = pathlib.Path(sys.argv[1])

# 1. QemuVirtMemInfoPeiLib.inf: expose PcdOvmfFlashNvStorageVariableBase and PcdOvmfFirmwareFdSize.
inf_path = src / "ArmVirtPkg/Library/QemuVirtMemInfoLib/QemuVirtMemInfoPeiLib.inf"
inf_text = inf_path.read_text().replace("\r\n", "\n")
if "PcdOvmfFlashNvStorageVariableBase" not in inf_text:
    inf_text = inf_text.replace(
        "  gUefiOvmfPkgTokenSpaceGuid.PcdDeviceTreeInitialBaseAddress\n",
        "  gUefiOvmfPkgTokenSpaceGuid.PcdDeviceTreeInitialBaseAddress\n"
        "  gUefiOvmfPkgTokenSpaceGuid.PcdOvmfFlashNvStorageVariableBase\n"
        "  gUefiOvmfPkgTokenSpaceGuid.PcdOvmfFirmwareFdSize\n",
    )
    inf_path.write_text(inf_text)

# 2. QemuVirtMemInfoLib.c: map embedded VarStore template so EmuVariableFvbRuntimeDxe can read it.
c_path = src / "ArmVirtPkg/Library/QemuVirtMemInfoLib/QemuVirtMemInfoLib.c"
c_text = c_path.read_text().replace("\r\n", "\n")
if "PcdOvmfFlashNvStorageVariableBase" not in c_text:
    old = (
        "  // End of Table\n"
        "  ZeroMem (&VirtualMemoryTable[3], sizeof (ARM_MEMORY_REGION_DESCRIPTOR));\n"
    )
    new = (
        "  // Embedded ROM VarStore template (when EmuVariableFvbRuntimeDxe is active)\n"
        "  if (FixedPcdGet32 (PcdOvmfFlashNvStorageVariableBase) != 0) {\n"
        "    VirtualMemoryTable[3].PhysicalBase = FixedPcdGet32 (PcdOvmfFlashNvStorageVariableBase);\n"
        "    VirtualMemoryTable[3].VirtualBase  = VirtualMemoryTable[3].PhysicalBase;\n"
        "    VirtualMemoryTable[3].Length       = FixedPcdGet32 (PcdOvmfFirmwareFdSize) -\n"
        "                                         FixedPcdGet32 (PcdOvmfFlashNvStorageVariableBase);\n"
        "    VirtualMemoryTable[3].Attributes   = ARM_MEMORY_REGION_ATTRIBUTE_WRITE_BACK_RO;\n"
        "    ZeroMem (&VirtualMemoryTable[4], sizeof (ARM_MEMORY_REGION_DESCRIPTOR));\n"
        "  } else {\n"
        "    ZeroMem (&VirtualMemoryTable[3], sizeof (ARM_MEMORY_REGION_DESCRIPTOR));\n"
        "  }\n"
    )
    assert old in c_text, "expected marker in QemuVirtMemInfoLib.c"
    c_path.write_text(c_text.replace(old, new, 1))

# 2b. OvmfPkg/EmuVariableFvbRuntimeDxe/Fvb.inf: add IoLib for MmioRead* in ValidateFvHeader on AArch64.
fvb_inf = src / "OvmfPkg/EmuVariableFvbRuntimeDxe/Fvb.inf"
fvb_text = fvb_inf.read_text().replace("\r\n", "\n")
if "\n  IoLib\n" not in fvb_text:
    assert "  HobLib\n" in fvb_text
    fvb_inf.write_text(fvb_text.replace("  HobLib\n", "  HobLib\n  IoLib\n", 1))

# 2c. OvmfPkg/VirtioFsDxe/Helpers.c: VirtioMmioDeviceLib requires SetQueueNum before SetQueueAddress.
vfs_helpers = src / "OvmfPkg/VirtioFsDxe/Helpers.c"
vfs_text = vfs_helpers.read_text().replace("\r\n", "\n")
if "VirtioFs->Virtio->SetQueueNum" not in vfs_text:
    old_addr = (
        "  Status = VirtioFs->Virtio->SetQueueAddress (\n"
        "                               VirtioFs->Virtio,"
    )
    new_addr = (
        "  Status = VirtioFs->Virtio->SetQueueNum (\n"
        "                               VirtioFs->Virtio,\n"
        "                               VirtioFs->QueueSize\n"
        "                               );\n"
        "  if (EFI_ERROR (Status)) {\n"
        "    goto UnmapQueue;\n"
        "  }\n\n"
        "  Status = VirtioFs->Virtio->SetQueueAddress (\n"
        "                               VirtioFs->Virtio,"
    )
    assert old_addr in vfs_text, "expected SetQueueAddress in VirtioFsDxe/Helpers.c"
    vfs_helpers.write_text(vfs_text.replace(old_addr, new_addr, 1))

# 2d. OvmfPkg/VirtioGpuDxe/Commands.c: VirtioMmioDeviceLib requires SetQueueNum before SetQueueAddress.
vgpu_cmds = src / "OvmfPkg/VirtioGpuDxe/Commands.c"
vgpu_text = vgpu_cmds.read_text().replace("\r\n", "\n")
if "VgpuDev->VirtIo->SetQueueNum" not in vgpu_text:
    old_gpu = (
        "  Status = VgpuDev->VirtIo->SetQueueAddress (\n"
        "                              VgpuDev->VirtIo,"
    )
    new_gpu = (
        "  Status = VgpuDev->VirtIo->SetQueueNum (VgpuDev->VirtIo, QueueSize);\n"
        "  if (EFI_ERROR (Status)) {\n"
        "    goto UnmapQueue;\n"
        "  }\n\n"
        "  Status = VgpuDev->VirtIo->SetQueueAddress (\n"
        "                              VgpuDev->VirtIo,"
    )
    assert old_gpu in vgpu_text, "expected SetQueueAddress in VirtioGpuDxe/Commands.c"
    vgpu_cmds.write_text(vgpu_text.replace(old_gpu, new_gpu, 1))

# 3. ArmVirtKrunFvMain.fdf.inc: replace VirtNorFlashDxe with EmuVariableFvbRuntimeDxe placed BEFORE
# FaultTolerantWriteDxe and VariableRuntimeDxe (so PcdFlashNvStorageVariableBase64 is set before
# VariableRuntimeDxe initializes), and omit VirtioGpuDxe (virtio-gpu runs headless without display).
fvmain_src = (src / "ArmVirtPkg/ArmVirtQemuFvMain.fdf.inc").read_text().replace("\r\n", "\n")
assert "  INF OvmfPkg/VirtNorFlashDxe/VirtNorFlashDxe.inf\n" in fvmain_src
assert "  INF MdeModulePkg/Universal/FaultTolerantWriteDxe/FaultTolerantWriteDxe.inf\n" in fvmain_src
fvmain_krun = fvmain_src.replace(
    "  INF OvmfPkg/VirtNorFlashDxe/VirtNorFlashDxe.inf\n",
    "",
).replace(
    "  INF MdeModulePkg/Universal/FaultTolerantWriteDxe/FaultTolerantWriteDxe.inf\n",
    "  INF OvmfPkg/EmuVariableFvbRuntimeDxe/Fvb.inf\n"
    "  INF MdeModulePkg/Universal/FaultTolerantWriteDxe/FaultTolerantWriteDxe.inf\n",
).replace(
    "  INF OvmfPkg/VirtioGpuDxe/VirtioGpu.inf\n",
    "",
)
(src / "ArmVirtPkg/ArmVirtKrunFvMain.fdf.inc").write_text(fvmain_krun)

# 4. ArmVirtKrun.fdf: 4 MiB FD with FVMAIN_COMPACT (0x001000..0x37c000) and embedded VarStore (0x37c000..0x400000).
# Layout matches EmuVariableFvbRuntimeDxe expectations:
#   +0x00000..+0x40000: NV_VARIABLE_STORE (256 KiB, FvLength=0x84000, authenticated var header)
#   +0x40000..+0x41000: NV_FTW_WORKING    (4 KiB, directly at Ptr + PcdFlashNvStorageVariableSize)
#   +0x41000..+0x42000: 4 KiB spare pad
#   +0x42000..+0x84000: NV_FTW_SPARE      (264 KiB, at Ptr + PcdFlashNvStorageFtwSpareSize)
fdf_src = (src / "ArmVirtPkg/ArmVirtQemu.fdf").read_text().replace("\r\n", "\n")
fdf_krun = fdf_src.replace(
    "!include ArmVirtQemuFvMain.fdf.inc",
    "!include ArmVirtKrunFvMain.fdf.inc",
)
fdf_krun = fdf_krun.replace(
    "!if $(FD_SIZE_IN_MB) == 3\n  DEFINE FVMAIN_COMPACT_SIZE  = 0x2ff000\n!endif",
    "!if $(FD_SIZE_IN_MB) == 3\n  DEFINE FVMAIN_COMPACT_SIZE  = 0x2ff000\n!endif\n"
    "!if $(FD_SIZE_IN_MB) == 4\n  DEFINE FVMAIN_COMPACT_SIZE  = 0x37b000\n!endif",
)
varstore_block = """
0x0037c000|0x00040000
#NV_VARIABLE_STORE
DATA = {
  0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
  0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
  0x8D, 0x2B, 0xF1, 0xFF, 0x96, 0x76, 0x8B, 0x4C,
  0xA9, 0x85, 0x27, 0x47, 0x07, 0x5B, 0x4F, 0x50,
  0x00, 0x40, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00,
  0x5f, 0x46, 0x56, 0x48, 0xff, 0xfe, 0x04, 0x00,
  0x48, 0x00, 0xAF, 0xB8, 0x00, 0x00, 0x00, 0x02,
  0x84, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00,
  0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
  0x78, 0x2c, 0xf3, 0xaa, 0x7b, 0x94, 0x9a, 0x43,
  0xa1, 0x80, 0x2e, 0x14, 0x4e, 0xc3, 0x77, 0x92,
  0xB8, 0xFF, 0x03, 0x00,
  0x5A, 0xFE, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00
}

0x003bc000|0x00001000
#NV_FTW_WORKING
DATA = {
  0x2b, 0x29, 0x58, 0x9e, 0x68, 0x7c, 0x7d, 0x49,
  0xa0, 0xce, 0x65,  0x0, 0xfd, 0x9f, 0x1b, 0x95,
  0x2c, 0xaf, 0x2c, 0x64, 0xFE, 0xFF, 0xFF, 0xFF,
  0xE0, 0x0F, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00
}

0x003bd000|0x00001000
#NV_FTW_PAD

0x003be000|0x00042000
#NV_FTW_SPARE
"""
assert "!include VarStore.fdf.inc" in fdf_krun
fdf_krun = fdf_krun.replace("!include VarStore.fdf.inc", varstore_block.strip())
(src / "ArmVirtPkg/ArmVirtKrun.fdf").write_text(fdf_krun)

# 5. ArmVirtKrun.dsc: SecureBoot + TPM2 + EmuVariableFvbRuntimeDxe + 4 MiB FD + shim NX compat.
dsc_src = (src / "ArmVirtPkg/ArmVirtQemu.dsc").read_text().replace("\r\n", "\n")
replacements = [
    ("PLATFORM_NAME                  = ArmVirtQemu", "PLATFORM_NAME                  = ArmVirtKrun"),
    ("OUTPUT_DIRECTORY               = Build/ArmVirtQemu-AArch64", "OUTPUT_DIRECTORY               = Build/ArmVirtKrun-AArch64"),
    ("FLASH_DEFINITION               = ArmVirtPkg/ArmVirtQemu.fdf", "FLASH_DEFINITION               = ArmVirtPkg/ArmVirtKrun.fdf"),
    ("QemuFwCfgLib|OvmfPkg/Library/QemuFwCfgLib/QemuFwCfgMmioDxeLib.inf", "QemuFwCfgLib|OvmfPkg/Library/QemuFwCfgLib/QemuFwCfgLibNull.inf"),
    ("QemuFwCfgLib|OvmfPkg/Library/QemuFwCfgLib/QemuFwCfgMmioPeiLib.inf", "QemuFwCfgLib|OvmfPkg/Library/QemuFwCfgLib/QemuFwCfgLibNull.inf"),
    ("DEFINE SECURE_BOOT_ENABLE      = FALSE", "DEFINE SECURE_BOOT_ENABLE      = TRUE"),
    ("DEFINE TPM2_ENABLE             = FALSE", "DEFINE TPM2_ENABLE             = TRUE"),
    ("DEFINE TPM2_CONFIG_ENABLE      = FALSE", "DEFINE TPM2_CONFIG_ENABLE      = TRUE"),
    ("DEFINE CAVIUM_ERRATUM_27456    = FALSE", "DEFINE CAVIUM_ERRATUM_27456    = TRUE"),
    ("DEFINE NETWORK_PXE_BOOT_ENABLE         = TRUE", "DEFINE NETWORK_PXE_BOOT_ENABLE         = FALSE"),
    ("gEfiMdeModulePkgTokenSpaceGuid.PcdFlashNvStorageVariableSize   | 0x40000", "gEfiMdeModulePkgTokenSpaceGuid.PcdFlashNvStorageVariableSize   | 0x40000\n  gUefiOvmfPkgTokenSpaceGuid.PcdOvmfFlashNvStorageVariableBase   | 0x0037C000\n  gEfiMdeModulePkgTokenSpaceGuid.PcdEmuVariableNvStoreReserved   | 0\n  gEfiMdeModulePkgTokenSpaceGuid.PcdEmuVariableNvModeEnable      | FALSE\n  gUefiOvmfPkgTokenSpaceGuid.PcdUninstallMemAttrProtocol         | TRUE"),
    ("gEfiMdeModulePkgTokenSpaceGuid.PcdFlashNvStorageFtwSpareSize   | 0x40000", "gEfiMdeModulePkgTokenSpaceGuid.PcdFlashNvStorageFtwSpareSize   | 0x42000"),
    ("gEfiMdeModulePkgTokenSpaceGuid.PcdFlashNvStorageFtwWorkingSize | 0x40000", "gEfiMdeModulePkgTokenSpaceGuid.PcdFlashNvStorageFtwWorkingSize | 0x1000"),
    ("gEfiMdePkgTokenSpaceGuid.PcdPlatformBootTimeOut|3", "gEfiMdePkgTokenSpaceGuid.PcdPlatformBootTimeOut|0\n  gUefiOvmfPkgTokenSpaceGuid.PcdEmuVariableEvent|0"),
    ("gEfiMdePkgTokenSpaceGuid.PcdPlatformBootTimeOut|L\"Timeout\"|gEfiGlobalVariableGuid|0x0|5", "gEfiMdePkgTokenSpaceGuid.PcdPlatformBootTimeOut|L\"Timeout\"|gEfiGlobalVariableGuid|0x0|0"),
    ("NULL|EmbeddedPkg/Library/NvVarStoreFormattedLib/NvVarStoreFormattedLib.inf\n", ""),
    ("OvmfPkg/VirtNorFlashDxe/VirtNorFlashDxe.inf {", "OvmfPkg/EmuVariableFvbRuntimeDxe/Fvb.inf {\n    <LibraryClasses>\n      PlatformFvbLib|OvmfPkg/Library/EmuVariableFvbLib/EmuVariableFvbLib.inf\n  }\n  # Replaced VirtNorFlashDxe {"),
]

# Handle the trailing brace of VirtNorFlashDxe block cleanly instead of a broken comment.
dsc_krun = dsc_src
for old, new in replacements[:-1]:
    assert old in dsc_krun, f"missing in ArmVirtQemu.dsc: {old!r}"
    dsc_krun = dsc_krun.replace(old, new)

nor_block = (
    "  OvmfPkg/VirtNorFlashDxe/VirtNorFlashDxe.inf {\n"
    "    <LibraryClasses>\n"
    "      # don't use unaligned CopyMem () on the UEFI varstore NOR flash region\n"
    "      BaseMemoryLib|MdePkg/Library/BaseMemoryLib/BaseMemoryLib.inf\n"
    "  }"
)
emu_block = (
    "  OvmfPkg/EmuVariableFvbRuntimeDxe/Fvb.inf {\n"
    "    <LibraryClasses>\n"
    "      PlatformFvbLib|OvmfPkg/Library/EmuVariableFvbLib/EmuVariableFvbLib.inf\n"
    "  }"
)
assert nor_block.replace("\n", "\r\n") in dsc_krun or nor_block in dsc_krun, "missing VirtNorFlashDxe block"
dsc_krun = dsc_krun.replace("\r\n", "\n").replace(nor_block, emu_block, 1)

# Cleanly define 4 MiB FD macros via build CLI flags (-D) rather than after !include ArmVirt.dsc.inc.

# Ensure PcdDxeNxMemoryProtectionPolicy allows EfiLoaderData execution for Fedora shim/grub.
dsc_krun += (
    "\n[PcdsFixedAtBuild.common]\n"
    "  gEfiMdeModulePkgTokenSpaceGuid.PcdDxeNxMemoryProtectionPolicy|0xC000000000007FD1\n"
)

(src / "ArmVirtPkg/ArmVirtKrun.dsc").write_text(dsc_krun)

# 6. PlatformBootManagerLibLight/PlatformBootManagerLib.inf: wire TpmMeasurementLib + SimpleFileSystem + FileInfo.
pbm_inf = src / "OvmfPkg/Library/PlatformBootManagerLibLight/PlatformBootManagerLib.inf"
pbm_inf_text = pbm_inf.read_text().replace("\r\n", "\n")
pbm_inf_orig = pbm_inf_text
if "\n  TpmMeasurementLib\n" not in pbm_inf_text:
    assert "  TpmPlatformHierarchyLib\n" in pbm_inf_text
    pbm_inf_text = pbm_inf_text.replace(
        "  TpmPlatformHierarchyLib\n",
        "  TpmMeasurementLib\n  TpmPlatformHierarchyLib\n",
        1,
    )
if "\n  gEfiFileInfoGuid\n" not in pbm_inf_text:
    assert "  gEfiEndOfDxeEventGroupGuid\n" in pbm_inf_text
    pbm_inf_text = pbm_inf_text.replace(
        "  gEfiEndOfDxeEventGroupGuid\n",
        "  gEfiEndOfDxeEventGroupGuid\n  gEfiFileInfoGuid\n",
        1,
    )
if "\n  gEfiSimpleFileSystemProtocolGuid\n" not in pbm_inf_text:
    assert "  gEfiPciRootBridgeIoProtocolGuid\n" in pbm_inf_text
    pbm_inf_text = pbm_inf_text.replace(
        "  gEfiPciRootBridgeIoProtocolGuid\n",
        "  gEfiPciRootBridgeIoProtocolGuid\n  gEfiSimpleFileSystemProtocolGuid\n",
        1,
    )
if pbm_inf_text != pbm_inf_orig:
    pbm_inf.write_text(pbm_inf_text)

# 7. PlatformBootManagerLibLight/PlatformBm.c: measure \EFI\BOOT\grub.cfg into TPM PCR[8] (EV_IPL) after ConnectAll.
pbm_c = src / "OvmfPkg/Library/PlatformBootManagerLibLight/PlatformBm.c"
pbm_c_text = pbm_c.read_text().replace("\r\n", "\n")
pbm_c_orig = pbm_c_text
if "#include <Library/TpmMeasurementLib.h>" not in pbm_c_text:
    assert "#include <Library/TpmPlatformHierarchyLib.h>\n" in pbm_c_text
    pbm_c_text = pbm_c_text.replace(
        "#include <Library/TpmPlatformHierarchyLib.h>\n",
        "#include <Guid/FileInfo.h>\n"
        "#include <Library/TpmMeasurementLib.h>\n"
        "#include <Library/TpmPlatformHierarchyLib.h>\n"
        "#include <Protocol/SimpleFileSystem.h>\n",
        1,
    )
if "MeasureGrubCfg" not in pbm_c_text:
    helper = """#ifndef EV_IPL
#define EV_IPL  ((UINT32)0x0000000D)
#endif

/**
  Measure \\EFI\\BOOT\\grub.cfg into TPM PCR[8] before booting shim/grub.
  Fedora's signed grubaa64.efi omits tpm.mod, so EDK2 measures the exact
  grub.cfg bytes (including the resolved kernel command line) on its behalf.
**/
STATIC
VOID
MeasureGrubCfg (
  VOID
  )
{
  EFI_STATUS                       Status;
  UINTN                            HandleCount;
  EFI_HANDLE                       *Handles;
  UINTN                            Index;
  EFI_SIMPLE_FILE_SYSTEM_PROTOCOL  *Fs;
  EFI_FILE_PROTOCOL                *Root;
  EFI_FILE_PROTOCOL                *File;
  EFI_FILE_INFO                    *FileInfo;
  UINTN                            InfoSize;
  UINTN                            FileSize;
  UINT8                            *Buffer;
  UINTN                            Offset;
  UINTN                            Chunk;
  STATIC CHAR8                     EventDesc[] = "grub.cfg";

  HandleCount = 0;
  Handles     = NULL;
  Status      = gBS->LocateHandleBuffer (
                       ByProtocol,
                       &gEfiSimpleFileSystemProtocolGuid,
                       NULL,
                       &HandleCount,
                       &Handles
                       );
  if (EFI_ERROR (Status) || (HandleCount == 0)) {
    return;
  }

  for (Index = 0; Index < HandleCount; Index++) {
    Status = gBS->HandleProtocol (
                    Handles[Index],
                    &gEfiSimpleFileSystemProtocolGuid,
                    (VOID **)&Fs
                    );
    if (EFI_ERROR (Status)) {
      continue;
    }

    Root   = NULL;
    Status = Fs->OpenVolume (Fs, &Root);
    if (EFI_ERROR (Status) || (Root == NULL)) {
      continue;
    }

    File   = NULL;
    Status = Root->Open (
                     Root,
                     &File,
                     L"\\\\EFI\\\\BOOT\\\\grub.cfg",
                     EFI_FILE_MODE_READ,
                     0
                     );
    if (EFI_ERROR (Status) || (File == NULL)) {
      Root->Close (Root);
      continue;
    }

    InfoSize = 0;
    FileInfo = NULL;
    Status   = File->GetInfo (File, &gEfiFileInfoGuid, &InfoSize, NULL);
    if (Status == EFI_BUFFER_TOO_SMALL) {
      FileInfo = AllocatePool (InfoSize);
      if (FileInfo != NULL) {
        Status = File->GetInfo (File, &gEfiFileInfoGuid, &InfoSize, FileInfo);
      } else {
        Status = EFI_OUT_OF_RESOURCES;
      }
    }

    if (EFI_ERROR (Status) || (FileInfo == NULL) ||
        (FileInfo->FileSize == 0) || (FileInfo->FileSize > 1024 * 1024))
    {
      if (FileInfo != NULL) {
        FreePool (FileInfo);
      }
      File->Close (File);
      Root->Close (Root);
      continue;
    }

    FileSize = (UINTN)FileInfo->FileSize;
    FreePool (FileInfo);

    Buffer = AllocatePool (FileSize);
    if (Buffer == NULL) {
      File->Close (File);
      Root->Close (Root);
      break;
    }

    Offset = 0;
    while (Offset < FileSize) {
      Chunk  = FileSize - Offset;
      Status = File->Read (File, &Chunk, Buffer + Offset);
      if (EFI_ERROR (Status) || (Chunk == 0)) {
        break;
      }
      Offset += Chunk;
    }

    if (!EFI_ERROR (Status) && (Offset == FileSize)) {
      Status = TpmMeasureAndLogData (
                 8,
                 EV_IPL,
                 EventDesc,
                 (UINT32)sizeof (EventDesc),
                 Buffer,
                 (UINT64)FileSize
                 );
      DEBUG ((
        EFI_ERROR (Status) ? DEBUG_ERROR : DEBUG_INFO,
        "%a: measured \\\\EFI\\\\BOOT\\\\grub.cfg (%Lu bytes) into PCR[8]: %r\\n",
        __func__,
        (UINT64)FileSize,
        Status
        ));
    }

    FreePool (Buffer);
    File->Close (File);
    Root->Close (Root);
    break;
  }

  if (Handles != NULL) {
    FreePool (Handles);
  }
}

"""
    anchor = "/**\n  Do the platform specific action after the console is ready"
    assert anchor in pbm_c_text, "expected PlatformBootManagerAfterConsole comment"
    pbm_c_text = pbm_c_text.replace(anchor, helper + anchor, 1)

    connect_block = (
        "  Status = ConnectDevicesFromQemu ();\n"
        "  if (RETURN_ERROR (Status)) {\n"
        "    //\n"
        "    // Connect the rest of the devices.\n"
        "    //\n"
        "    EfiBootManagerConnectAll ();\n"
        "  }\n"
    )
    assert connect_block in pbm_c_text, "expected ConnectDevicesFromQemu block"
    pbm_c_text = pbm_c_text.replace(
        connect_block,
        connect_block + "\n  MeasureGrubCfg ();\n",
        1,
    )
if pbm_c_text != pbm_c_orig:
    pbm_c.write_text(pbm_c_text)
PY

cd "$SRC"
if [ ! -f "$SRC/.mn-openssl-configured" ]; then
  python3 CryptoPkg/Library/OpensslLib/configure.py
  touch "$SRC/.mn-openssl-configured"
fi

export EDK_TOOLS_PATH="$SRC/BaseTools"
export PYTHON_COMMAND=/usr/bin/python3
export PYTHONHASHSEED=1
make -j"$(nproc)" -C BaseTools/Source/C

set +u
. ./edksetup.sh BaseTools
set -u

build -a AARCH64 -t GCC -b RELEASE -n "$(nproc)" \
  -D FD_SIZE_IN_MB=4 \
  -D FD_SIZE=0x00400000 \
  -D FD_NUM_BLOCKS=0x400 \
  -D BUILD_SHELL=FALSE \
  -D DEBUG_PRINT_ERROR_LEVEL=0x80000000 \
  -p ArmVirtPkg/ArmVirtKrun.dsc

RAW_FD="$SRC/Build/ArmVirtKrun-AArch64/RELEASE_GCC/FV/QEMU_EFI.fd"
test -f "$RAW_FD"
test "$(stat -c%s "$RAW_FD")" -eq 4194304

# Generate honest MacNeutron Virtual Platform PK and KEK certificates.
KEYS="$WORK/keys"
mkdir -p "$KEYS"
if [ ! -f "$KEYS/pk.crt" ]; then
  openssl req -x509 -newkey rsa:2048 -nodes -sha256 -days 3650 \
    -subj "/CN=MacNeutron Virtual Platform PK/O=MacNeutron" \
    -keyout "$KEYS/pk.key" -out "$KEYS/pk.crt"
fi
if [ ! -f "$KEYS/kek.crt" ]; then
  openssl req -x509 -newkey rsa:2048 -nodes -sha256 -days 3650 \
    -subj "/CN=MacNeutron Virtual Platform KEK/O=MacNeutron" \
    -keyout "$KEYS/kek.key" -out "$KEYS/kek.crt"
fi

virt-fw-vars \
  --input "$RAW_FD" \
  --set-pk "$MN_OWNER_GUID" "$KEYS/pk.crt" \
  --add-kek "$MN_OWNER_GUID" "$KEYS/kek.crt" \
  --add-kek "$MS_GUID" /usr/share/virt-sb-certs/microsoft.com/ms-kek-2011.pem \
  --add-kek "$MS_GUID" /usr/share/virt-sb-certs/microsoft.com/ms-kek-2023.pem \
  --add-db "$MS_GUID" /usr/share/virt-sb-certs/microsoft.com/ms-uefi-2011.pem \
  --add-db "$MS_GUID" /usr/share/virt-sb-certs/microsoft.com/ms-uefi-2023.pem \
  --add-db "$MS_GUID" /usr/share/virt-sb-certs/microsoft.com/windows-2011.pem \
  --add-db "$MS_GUID" /usr/share/virt-sb-certs/microsoft.com/windows-2023.pem \
  --add-db "$FEDORA_GUID" /usr/share/virt-sb-certs/fedoraproject.org/fedora-2020.pem \
  --set-dbx /usr/share/edk2/aarch64/DBXUpdate-20260630.2011.aa64.bin \
  --add-dbx /usr/share/edk2/aarch64/DBXUpdate-20260901.2023.aa64.bin \
  --secure-boot \
  --output "$WORK/krun-efi.fd"

virt-fw-vars --input "$WORK/krun-efi.fd" --print | grep -E 'SecureBootEnable|PK|KEK|db|dbx'
install -m 644 "$WORK/krun-efi.fd" "$OUT/krun-efi.fd"
install -m 644 "$SRC/License.txt" "$OUT/edk2-LICENSE"
ls -lh "$OUT/krun-efi.fd" "$OUT/edk2-LICENSE"
