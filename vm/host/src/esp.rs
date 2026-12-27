//! Pure-Rust ephemeral GPT + FAT32 EFI System Partition (ESP) image builder.
//!
//! Creates a read-only disk image containing Fedora's unmodified Microsoft-signed `shimaa64.efi`,
//! Fedora-signed `grubaa64.efi`, `grub.cfg` with the resolved kernel command line, `vmlinuz`, and
//! `initramfs.img` so EDK2 UEFI Secure Boot chain-loads the guest kernel with measured boot into
//! PCRs 0..9.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

const SECTOR_SIZE: u64 = 512;
const SECTORS_PER_CLUSTER: u64 = 2;
const CLUSTER_SIZE: u64 = SECTOR_SIZE * SECTORS_PER_CLUSTER; // 1 KiB -> >= 65,525 clusters
const RESERVED_SECTORS: u64 = 32;
const NUM_FATS: u64 = 2;
const PART_LBA_START: u64 = 2048;
const GPT_ENTRIES: u64 = 128;
const GPT_ENTRY_SIZE: u64 = 128;
const GPT_ENTRY_SECTORS: u64 = (GPT_ENTRIES * GPT_ENTRY_SIZE) / SECTOR_SIZE; // 32
const MIN_CLUSTERS: u64 = 96 * 1024; // ~96 MiB, well above FAT32 65,525 minimum

/// EFI System Partition GUID: C12A7328-F81F-11D2-BA4B-00A0C93EC93B (mixed-endian).
const ESP_TYPE_GUID: [u8; 16] = [
    0x28, 0x73, 0x2A, 0xC1, 0x1F, 0xF8, 0xD2, 0x11, 0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B,
];

/// Input artifacts copied into the ephemeral ESP image.
pub struct EspInputs<'a> {
    pub shimaa64_path: &'a Path,
    pub grubaa64_path: &'a Path,
    pub vmlinuz_path: &'a Path,
    pub initramfs_path: &'a Path,
    pub cmdline: &'a str,
}

enum FilePayload<'a> {
    Path(&'a Path, u64),
    Bytes(&'a [u8]),
}

impl FilePayload<'_> {
    fn len(&self) -> u64 {
        match self {
            FilePayload::Path(_, size) => *size,
            FilePayload::Bytes(b) => b.len() as u64,
        }
    }

    fn copy_to(&self, dst: &mut File) -> io::Result<()> {
        match self {
            FilePayload::Path(path, _) => {
                let mut src = File::open(path)?;
                let mut buf = [0u8; 64 * 1024];
                loop {
                    let n = src.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    dst.write_all(&buf[..n])?;
                }
                Ok(())
            }
            FilePayload::Bytes(bytes) => dst.write_all(bytes),
        }
    }
}

struct PlannedFile<'a> {
    name: &'a str,
    short_name: [u8; 11],
    payload: FilePayload<'a>,
    start_cluster: u32,
    clusters: u32,
}

struct PlannedDir<'a> {
    name: &'a str,
    short_name: [u8; 11],
    cluster: u32,
    parent_cluster_dotdot: u32,
    subdirs: Vec<usize>,
    files: Vec<PlannedFile<'a>>,
}

/// Generates `grub.cfg` for Fedora `grubaa64.efi` chain-loaded by `shimaa64.efi`.
pub fn format_grub_cfg(cmdline: &str) -> String {
    let trimmed = cmdline.trim();
    format!(
        "set timeout=0\nset default=0\nmenuentry \"MacNeutron\" {{\n    linux /vmlinuz {trimmed}\n    initrd /initramfs.img\n}}\n"
    )
}

/// Writes a complete GPT + FAT32 ESP image to `out_path`.
pub fn build_esp_image(out_path: &Path, inputs: &EspInputs<'_>) -> io::Result<()> {
    let shim_size = std::fs::metadata(inputs.shimaa64_path)?.len();
    let grub_size = std::fs::metadata(inputs.grubaa64_path)?.len();
    let vmlinuz_size = std::fs::metadata(inputs.vmlinuz_path)?.len();
    let initramfs_size = std::fs::metadata(inputs.initramfs_path)?.len();
    let grub_cfg = format_grub_cfg(inputs.cmdline);
    let grub_cfg_bytes = grub_cfg.as_bytes();

    // Cluster map:
    //   2: /
    //   3: /EFI
    //   4: /EFI/BOOT
    //   5: /EFI/fedora
    let mut dirs = vec![
        PlannedDir {
            name: "",
            short_name: *b"           ",
            cluster: 2,
            parent_cluster_dotdot: 0,
            subdirs: vec![1],
            files: vec![
                PlannedFile {
                    name: "vmlinuz",
                    short_name: short_name_83("vmlinuz", 1),
                    payload: FilePayload::Path(inputs.vmlinuz_path, vmlinuz_size),
                    start_cluster: 0,
                    clusters: 0,
                },
                PlannedFile {
                    name: "initramfs.img",
                    short_name: short_name_83("initramfs.img", 1),
                    payload: FilePayload::Path(inputs.initramfs_path, initramfs_size),
                    start_cluster: 0,
                    clusters: 0,
                },
            ],
        },
        PlannedDir {
            name: "EFI",
            short_name: *b"EFI        ",
            cluster: 3,
            parent_cluster_dotdot: 0,
            subdirs: vec![2, 3],
            files: Vec::new(),
        },
        PlannedDir {
            name: "BOOT",
            short_name: *b"BOOT       ",
            cluster: 4,
            parent_cluster_dotdot: 3,
            subdirs: Vec::new(),
            files: vec![
                PlannedFile {
                    name: "BOOTAA64.EFI",
                    short_name: *b"BOOTAA64EFI",
                    payload: FilePayload::Path(inputs.shimaa64_path, shim_size),
                    start_cluster: 0,
                    clusters: 0,
                },
                PlannedFile {
                    name: "grubaa64.efi",
                    short_name: *b"GRUBAA64EFI",
                    payload: FilePayload::Path(inputs.grubaa64_path, grub_size),
                    start_cluster: 0,
                    clusters: 0,
                },
                PlannedFile {
                    name: "grub.cfg",
                    short_name: *b"GRUB    CFG",
                    payload: FilePayload::Bytes(grub_cfg_bytes),
                    start_cluster: 0,
                    clusters: 0,
                },
            ],
        },
        PlannedDir {
            name: "fedora",
            short_name: *b"FEDORA     ",
            cluster: 5,
            parent_cluster_dotdot: 3,
            subdirs: Vec::new(),
            files: vec![
                PlannedFile {
                    name: "grubaa64.efi",
                    short_name: *b"GRUBAA64EFI",
                    payload: FilePayload::Path(inputs.grubaa64_path, grub_size),
                    start_cluster: 0,
                    clusters: 0,
                },
                PlannedFile {
                    name: "grub.cfg",
                    short_name: *b"GRUB    CFG",
                    payload: FilePayload::Bytes(grub_cfg_bytes),
                    start_cluster: 0,
                    clusters: 0,
                },
            ],
        },
    ];

    let mut next_cluster: u32 = 6;
    for dir in &mut dirs {
        for file in &mut dir.files {
            let len = file.payload.len();
            let clusters = len.div_ceil(CLUSTER_SIZE).max(1) as u32;
            file.start_cluster = if len == 0 { 0 } else { next_cluster };
            file.clusters = if len == 0 { 0 } else { clusters };
            next_cluster += file.clusters;
        }
    }
    let used_clusters = (next_cluster - 2) as u64;
    let target_clusters = (used_clusters + 4096).max(MIN_CLUSTERS);
    let mut fat_sectors = (target_clusters + 2).saturating_mul(4).div_ceil(SECTOR_SIZE);
    let min_part_sectors = RESERVED_SECTORS + NUM_FATS * fat_sectors + target_clusters * SECTORS_PER_CLUSTER;
    let total_sectors = (PART_LBA_START + min_part_sectors + GPT_ENTRY_SECTORS + 1)
        .next_multiple_of(2048);
    let part_last_lba = total_sectors - GPT_ENTRY_SECTORS - 2;
    let part_sectors = part_last_lba - PART_LBA_START + 1;
    // Recompute fat_sectors if rounding added clusters exceeding the initial FAT capacity.
    loop {
        let data_sectors = part_sectors - RESERVED_SECTORS - NUM_FATS * fat_sectors;
        let clusters = data_sectors / SECTORS_PER_CLUSTER;
        let needed_fat_sectors = (clusters + 2).saturating_mul(4).div_ceil(SECTOR_SIZE);
        if needed_fat_sectors <= fat_sectors {
            break;
        }
        fat_sectors = needed_fat_sectors;
    }
    let data_sectors = part_sectors - RESERVED_SECTORS - NUM_FATS * fat_sectors;
    let total_clusters = data_sectors / SECTORS_PER_CLUSTER;
    assert!(
        total_clusters >= 65_525,
        "FAT32 requires >= 65525 clusters, got {total_clusters}"
    );
    assert!(used_clusters <= total_clusters);

    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .read(true)
        .truncate(true)
        .open(out_path)?;
    file.set_len(total_sectors * SECTOR_SIZE)?;

    // 1. Protective MBR + Primary & Backup GPT
    write_gpt(&mut file, total_sectors, PART_LBA_START, part_last_lba)?;

    // 2. FAT32 BPB + FSInfo + Backup boot sector
    let part_offset = PART_LBA_START * SECTOR_SIZE;
    let free_clusters = (total_clusters - used_clusters) as u32;
    write_fat32_headers(
        &mut file,
        part_offset,
        part_sectors as u32,
        fat_sectors as u32,
        free_clusters,
        next_cluster,
    )?;

    // 3. FAT1 and FAT2
    let mut fat = vec![0u8; (fat_sectors * SECTOR_SIZE) as usize];
    let set_fat = |fat: &mut [u8], cluster: u32, val: u32| {
        let off = (cluster as usize) * 4;
        fat[off..off + 4].copy_from_slice(&val.to_le_bytes());
    };
    const EOC: u32 = 0x0FFF_FFFF;
    set_fat(&mut fat, 0, 0x0FFF_FFF8);
    set_fat(&mut fat, 1, EOC);
    for dir in &dirs {
        set_fat(&mut fat, dir.cluster, EOC);
        for f in &dir.files {
            if f.clusters == 0 {
                continue;
            }
            for i in 0..(f.clusters - 1) {
                set_fat(&mut fat, f.start_cluster + i, f.start_cluster + i + 1);
            }
            set_fat(&mut fat, f.start_cluster + f.clusters - 1, EOC);
        }
    }
    let fat1_offset = part_offset + RESERVED_SECTORS * SECTOR_SIZE;
    let fat2_offset = fat1_offset + fat_sectors * SECTOR_SIZE;
    file.seek(SeekFrom::Start(fat1_offset))?;
    file.write_all(&fat)?;
    file.seek(SeekFrom::Start(fat2_offset))?;
    file.write_all(&fat)?;

    // 4. Data region: directories & file payloads
    let data_offset = fat2_offset + fat_sectors * SECTOR_SIZE;
    let cluster_offset = |c: u32| data_offset + ((c - 2) as u64) * CLUSTER_SIZE;

    for (idx, dir) in dirs.iter().enumerate() {
        let mut entries = Vec::<[u8; 32]>::new();
        if idx == 0 {
            let mut vol = [0u8; 32];
            vol[0..11].copy_from_slice(b"MACNEUTRON ");
            vol[11] = 0x08; // ATTR_VOLUME_ID
            entries.push(vol);
        } else {
            entries.push(make_short_dir_entry(*b".          ", 0x10, dir.cluster, 0));
            entries.push(make_short_dir_entry(
                *b"..         ",
                0x10,
                dir.parent_cluster_dotdot,
                0,
            ));
        }
        for &sub_idx in &dir.subdirs {
            let sub = &dirs[sub_idx];
            push_lfn_and_short(&mut entries, sub.name, sub.short_name, 0x10, sub.cluster, 0);
        }
        for f in &dir.files {
            push_lfn_and_short(
                &mut entries,
                f.name,
                f.short_name,
                0x20, // ATTR_ARCHIVE
                f.start_cluster,
                f.payload.len() as u32,
            );
        }
        let raw_len = entries.len() * 32;
        assert!(
            raw_len <= CLUSTER_SIZE as usize,
            "directory '{}' exceeds 1 cluster",
            dir.name
        );
        let mut buf = vec![0u8; CLUSTER_SIZE as usize];
        for (i, e) in entries.iter().enumerate() {
            buf[i * 32..(i + 1) * 32].copy_from_slice(e);
        }
        file.seek(SeekFrom::Start(cluster_offset(dir.cluster)))?;
        file.write_all(&buf)?;
    }

    for dir in &dirs {
        for f in &dir.files {
            if f.clusters == 0 {
                continue;
            }
            file.seek(SeekFrom::Start(cluster_offset(f.start_cluster)))?;
            f.payload.copy_to(&mut file)?;
        }
    }

    file.flush()?;
    Ok(())
}

fn write_gpt(
    file: &mut File,
    total_sectors: u64,
    part_start: u64,
    part_last: u64,
) -> io::Result<()> {
    // LBA 0: Protective MBR
    let mut mbr = [0u8; 512];
    mbr[446] = 0x00;
    mbr[447..450].copy_from_slice(&[0x00, 0x02, 0x00]);
    mbr[450] = 0xEE;
    mbr[451..454].copy_from_slice(&[0xFF, 0xFF, 0xFF]);
    mbr[454..458].copy_from_slice(&1u32.to_le_bytes());
    let mbr_size = (total_sectors - 1).min(u32::MAX as u64) as u32;
    mbr[458..462].copy_from_slice(&mbr_size.to_le_bytes());
    mbr[510] = 0x55;
    mbr[511] = 0xAA;
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&mbr)?;

    // Partition Entry Array (128 entries * 128 bytes = 16 KiB)
    let mut entries = vec![0u8; (GPT_ENTRIES * GPT_ENTRY_SIZE) as usize];
    let unique_guid: [u8; 16] = [
        0x4D, 0x4E, 0x45, 0x53, 0x50, 0x00, 0x40, 0x00, 0x80, 0x00, 0x4D, 0x4E, 0x56, 0x4D, 0x00,
        0x01,
    ];
    entries[0..16].copy_from_slice(&ESP_TYPE_GUID);
    entries[16..32].copy_from_slice(&unique_guid);
    entries[32..40].copy_from_slice(&part_start.to_le_bytes());
    entries[40..48].copy_from_slice(&part_last.to_le_bytes());
    entries[48..56].copy_from_slice(&0u64.to_le_bytes());
    for (i, ch) in "EFI System".encode_utf16().enumerate() {
        entries[56 + i * 2..58 + i * 2].copy_from_slice(&ch.to_le_bytes());
    }
    let entries_crc = crc32(&entries);

    let disk_guid: [u8; 16] = [
        0x4D, 0x4E, 0x44, 0x53, 0x4B, 0x00, 0x40, 0x00, 0x80, 0x00, 0x4D, 0x4E, 0x56, 0x4D, 0x00,
        0x00,
    ];
    let first_usable = 2 + GPT_ENTRY_SECTORS;
    let backup_entries_lba = total_sectors - 1 - GPT_ENTRY_SECTORS;
    let last_usable = backup_entries_lba - 1;
    let backup_header_lba = total_sectors - 1;

    let build_header = |my_lba: u64, alt_lba: u64, part_lba: u64| -> [u8; 512] {
        let mut h = [0u8; 512];
        h[0..8].copy_from_slice(b"EFI PART");
        h[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        h[12..16].copy_from_slice(&92u32.to_le_bytes());
        h[24..32].copy_from_slice(&my_lba.to_le_bytes());
        h[32..40].copy_from_slice(&alt_lba.to_le_bytes());
        h[40..48].copy_from_slice(&first_usable.to_le_bytes());
        h[48..56].copy_from_slice(&last_usable.to_le_bytes());
        h[56..72].copy_from_slice(&disk_guid);
        h[72..80].copy_from_slice(&part_lba.to_le_bytes());
        h[80..84].copy_from_slice(&(GPT_ENTRIES as u32).to_le_bytes());
        h[84..88].copy_from_slice(&(GPT_ENTRY_SIZE as u32).to_le_bytes());
        h[88..92].copy_from_slice(&entries_crc.to_le_bytes());
        let h_crc = crc32(&h[0..92]);
        h[16..20].copy_from_slice(&h_crc.to_le_bytes());
        h
    };

    let primary_hdr = build_header(1, backup_header_lba, 2);
    let backup_hdr = build_header(backup_header_lba, 1, backup_entries_lba);

    file.seek(SeekFrom::Start(SECTOR_SIZE))?;
    file.write_all(&primary_hdr)?;
    file.write_all(&entries)?;

    file.seek(SeekFrom::Start(backup_entries_lba * SECTOR_SIZE))?;
    file.write_all(&entries)?;
    file.write_all(&backup_hdr)?;
    Ok(())
}

fn write_fat32_headers(
    file: &mut File,
    part_offset: u64,
    part_sectors: u32,
    fat_sectors: u32,
    free_clusters: u32,
    next_free_cluster: u32,
) -> io::Result<()> {
    let mut bpb = [0u8; 512];
    bpb[0..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
    bpb[3..11].copy_from_slice(b"MSDOS5.0");
    bpb[11..13].copy_from_slice(&(SECTOR_SIZE as u16).to_le_bytes());
    bpb[13] = SECTORS_PER_CLUSTER as u8;
    bpb[14..16].copy_from_slice(&(RESERVED_SECTORS as u16).to_le_bytes());
    bpb[16] = NUM_FATS as u8;
    bpb[21] = 0xF8;
    bpb[24..26].copy_from_slice(&63u16.to_le_bytes());
    bpb[26..28].copy_from_slice(&255u16.to_le_bytes());
    bpb[28..32].copy_from_slice(&(PART_LBA_START as u32).to_le_bytes());
    bpb[32..36].copy_from_slice(&part_sectors.to_le_bytes());
    bpb[36..40].copy_from_slice(&fat_sectors.to_le_bytes());
    bpb[44..48].copy_from_slice(&2u32.to_le_bytes()); // RootClus = 2
    bpb[48..50].copy_from_slice(&1u16.to_le_bytes()); // FSInfo = 1
    bpb[50..52].copy_from_slice(&6u16.to_le_bytes()); // BkBootSec = 6
    bpb[64] = 0x80;
    bpb[66] = 0x29;
    bpb[67..71].copy_from_slice(&0x4D4E_4553u32.to_le_bytes());
    bpb[71..82].copy_from_slice(b"MACNEUTRON ");
    bpb[82..90].copy_from_slice(b"FAT32   ");
    bpb[510] = 0x55;
    bpb[511] = 0xAA;

    let mut fsi = [0u8; 512];
    fsi[0..4].copy_from_slice(&0x4161_5252u32.to_le_bytes());
    fsi[484..488].copy_from_slice(&0x6141_7272u32.to_le_bytes());
    fsi[488..492].copy_from_slice(&free_clusters.to_le_bytes());
    fsi[492..496].copy_from_slice(&next_free_cluster.to_le_bytes());
    fsi[508..512].copy_from_slice(&0xAA55_0000u32.to_le_bytes());

    file.seek(SeekFrom::Start(part_offset))?;
    file.write_all(&bpb)?;
    file.write_all(&fsi)?;

    // Backup boot sector at LBA 6 and backup FSInfo at LBA 7 of partition
    file.seek(SeekFrom::Start(part_offset + 6 * SECTOR_SIZE))?;
    file.write_all(&bpb)?;
    file.write_all(&fsi)?;
    Ok(())
}

fn short_name_83(name: &str, seq: u8) -> [u8; 11] {
    let mut out = [b' '; 11];
    let (stem, ext) = match name.rfind('.') {
        Some(dot) if dot > 0 => (&name[..dot], &name[dot + 1..]),
        _ => (name, ""),
    };
    let clean = |s: &str| -> Vec<u8> {
        s.bytes()
            .filter(|b| b.is_ascii_alphanumeric() || b"_-$~!".contains(b))
            .map(|b| b.to_ascii_uppercase())
            .collect()
    };
    let stem_bytes = clean(stem);
    let ext_bytes = clean(ext);
    if stem_bytes.len() <= 8 && ext_bytes.len() <= 3 && !name.contains(' ') {
        for (i, &b) in stem_bytes.iter().take(8).enumerate() {
            out[i] = b;
        }
        for (i, &b) in ext_bytes.iter().take(3).enumerate() {
            out[8 + i] = b;
        }
    } else {
        let suffix = format!("~{seq}");
        let prefix_len = 8 - suffix.len();
        let take = stem_bytes.len().min(prefix_len);
        out[..take].copy_from_slice(&stem_bytes[..take]);
        out[take..take + suffix.len()].copy_from_slice(suffix.as_bytes());
        for (i, &b) in ext_bytes.iter().take(3).enumerate() {
            out[8 + i] = b;
        }
    }
    out
}

fn make_short_dir_entry(short: [u8; 11], attr: u8, cluster: u32, size: u32) -> [u8; 32] {
    let mut e = [0u8; 32];
    e[0..11].copy_from_slice(&short);
    e[11] = attr;
    e[20..22].copy_from_slice(&((cluster >> 16) as u16).to_le_bytes());
    e[26..28].copy_from_slice(&(cluster as u16).to_le_bytes());
    e[28..32].copy_from_slice(&size.to_le_bytes());
    e
}

fn lfn_checksum(short: &[u8; 11]) -> u8 {
    let mut sum: u8 = 0;
    for &b in short {
        sum = sum.rotate_right(1).wrapping_add(b);
    }
    sum
}

fn push_lfn_and_short(
    entries: &mut Vec<[u8; 32]>,
    long_name: &str,
    short: [u8; 11],
    attr: u8,
    cluster: u32,
    size: u32,
) {
    let utf16: Vec<u16> = long_name.encode_utf16().collect();
    let count = utf16.len().div_ceil(13);
    let csum = lfn_checksum(&short);
    for rev in (0..count).rev() {
        let mut lfn = [0u8; 32];
        let ord = (rev as u8 + 1) | if rev + 1 == count { 0x40 } else { 0x00 };
        lfn[0] = ord;
        lfn[11] = 0x0F; // ATTR_LONG_NAME
        lfn[13] = csum;
        let base = rev * 13;
        let mut chars = [0xFFFFu16; 13];
        for (i, slot) in chars.iter_mut().enumerate() {
            let idx = base + i;
            if idx < utf16.len() {
                *slot = utf16[idx];
            } else if idx == utf16.len() {
                *slot = 0x0000;
            }
        }
        let offsets = [
            1usize, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30,
        ];
        for (i, &off) in offsets.iter().enumerate() {
            lfn[off..off + 2].copy_from_slice(&chars[i].to_le_bytes());
        }
        entries.push(lfn);
    }
    entries.push(make_short_dir_entry(short, attr, cluster, size));
}

fn crc32_soft(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "crc")]
unsafe fn crc32_hw(mut data: &[u8]) -> u32 {
    use core::arch::aarch64::{__crc32b, __crc32d, __crc32h, __crc32w};
    let mut crc = 0xFFFF_FFFFu32;
    while data.len() >= 8 {
        let word = u64::from_le_bytes([
            data[0], data[1], data[2], data[3], data[4], data[5], data[6], data[7],
        ]);
        crc = __crc32d(crc, word);
        data = &data[8..];
    }
    if data.len() >= 4 {
        let word = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
        crc = __crc32w(crc, word);
        data = &data[4..];
    }
    if data.len() >= 2 {
        let half = u16::from_le_bytes([data[0], data[1]]);
        crc = __crc32h(crc, half);
        data = &data[2..];
    }
    if let Some(&b) = data.first() {
        crc = __crc32b(crc, b);
    }
    !crc
}

fn crc32(data: &[u8]) -> u32 {
    #[cfg(target_arch = "aarch64")]
    {
        if std::arch::is_aarch64_feature_detected!("crc") {
            // SAFETY: runtime feature check confirmed `FEAT_CRC32` is available.
            return unsafe { crc32_hw(data) };
        }
    }
    crc32_soft(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn crc32_hw_matches_reference() {
        let buf: Vec<u8> = (0..140u32)
            .map(|i| ((i.wrapping_mul(73)).wrapping_add(19)) as u8)
            .collect();
        for len in 0..=135 {
            assert_eq!(crc32(&buf[..len]), crc32_soft(&buf[..len]), "len={len}");
        }
        for off in 1..8 {
            assert_eq!(crc32(&buf[off..]), crc32_soft(&buf[off..]), "off={off}");
        }
    }

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("mn-esp-test-{name}-{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn read_le16(b: &[u8], off: usize) -> u16 {
        u16::from_le_bytes(b[off..off + 2].try_into().unwrap())
    }

    fn read_le32(b: &[u8], off: usize) -> u32 {
        u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
    }

    fn read_le64(b: &[u8], off: usize) -> u64 {
        u64::from_le_bytes(b[off..off + 8].try_into().unwrap())
    }

    fn read_dir_entries(data: &[u8], fat_offset: usize, data_offset: usize, start_cluster: u32) -> Vec<(String, u8, u32, u32)> {
        let mut out = Vec::new();
        let mut cluster = start_cluster;
        let mut lfn_parts: Vec<(u8, String)> = Vec::new();
        loop {
            let off = data_offset + ((cluster - 2) as usize) * (CLUSTER_SIZE as usize);
            let buf = &data[off..off + (CLUSTER_SIZE as usize)];
            for chunk in buf.as_chunks::<32>().0 {
                if chunk[0] == 0x00 {
                    return out;
                }
                if chunk[0] == 0xE5 {
                    continue;
                }
                if chunk[11] == 0x0F {
                    let ord = chunk[0] & 0x1F;
                    let offsets = [1usize, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];
                    let mut u16s = Vec::new();
                    for o in offsets {
                        let ch = read_le16(chunk, o);
                        if ch == 0x0000 || ch == 0xFFFF {
                            break;
                        }
                        u16s.push(ch);
                    }
                    lfn_parts.push((ord, String::from_utf16(&u16s).unwrap()));
                    continue;
                }
                let attr = chunk[11];
                if attr & 0x08 != 0 {
                    lfn_parts.clear();
                    continue;
                }
                let name = if !lfn_parts.is_empty() {
                    lfn_parts.sort_by_key(|(ord, _)| *ord);
                    let joined: String = lfn_parts.drain(..).map(|(_, s)| s).collect();
                    joined
                } else {
                    let base = String::from_utf8_lossy(&chunk[0..8]).trim_end().to_string();
                    let ext = String::from_utf8_lossy(&chunk[8..11]).trim_end().to_string();
                    if ext.is_empty() { base } else { format!("{base}.{ext}") }
                };
                let clus = ((read_le16(chunk, 20) as u32) << 16) | (read_le16(chunk, 26) as u32);
                let size = read_le32(chunk, 28);
                out.push((name, attr, clus, size));
            }
            let next = read_le32(data, fat_offset + (cluster as usize) * 4) & 0x0FFF_FFFF;
            if next >= 0x0FFF_FFF8 {
                break;
            }
            cluster = next;
        }
        out
    }

    fn read_file_bytes(data: &[u8], fat_offset: usize, data_offset: usize, start_cluster: u32, size: u32) -> Vec<u8> {
        let mut out = Vec::with_capacity(size as usize);
        let mut cluster = start_cluster;
        while out.len() < size as usize {
            let off = data_offset + ((cluster - 2) as usize) * (CLUSTER_SIZE as usize);
            let take = (size as usize - out.len()).min(CLUSTER_SIZE as usize);
            out.extend_from_slice(&data[off..off + take]);
            let next = read_le32(data, fat_offset + (cluster as usize) * 4) & 0x0FFF_FFFF;
            if next >= 0x0FFF_FFF8 {
                break;
            }
            cluster = next;
        }
        out
    }

    #[test]
    fn builds_valid_gpt_and_fat32_esp_with_expected_layout() {
        let dir = temp_dir("layout");
        let shim = dir.join("shimaa64.efi");
        let grub = dir.join("grubaa64.efi");
        let vmlinuz = dir.join("vmlinuz");
        let initramfs = dir.join("initramfs.img");
        let img = dir.join("esp.img");

        std::fs::write(&shim, b"MZ-SHIM-PAYLOAD").unwrap();
        std::fs::write(&grub, vec![0xABu8; 4096]).unwrap();
        std::fs::write(&vmlinuz, b"LINUX-ZBOOT-IMAGE").unwrap();
        std::fs::write(&initramfs, vec![0xCDu8; 3500]).unwrap();

        let cmdline = "root=LABEL=mn-base lockdown=integrity iommu.passthrough=0";
        build_esp_image(
            &img,
            &EspInputs {
                shimaa64_path: &shim,
                grubaa64_path: &grub,
                vmlinuz_path: &vmlinuz,
                initramfs_path: &initramfs,
                cmdline,
            },
        )
        .unwrap();

        let data = std::fs::read(&img).unwrap();
        assert_eq!(data.len() % 512, 0);
        let total_sectors = (data.len() / 512) as u64;

        // Protective MBR
        assert_eq!(data[450], 0xEE);
        assert_eq!(read_le32(&data, 454), 1);
        assert_eq!(data[510], 0x55);
        assert_eq!(data[511], 0xAA);

        // Primary & Backup GPT Headers + CRC32
        let hdr = &data[512..1024];
        assert_eq!(&hdr[0..8], b"EFI PART");
        let stored_hdr_crc = read_le32(hdr, 16);
        let mut hdr_zeroed = hdr[0..92].to_vec();
        hdr_zeroed[16..20].fill(0);
        assert_eq!(crc32(&hdr_zeroed), stored_hdr_crc);

        let entries = &data[1024..1024 + (GPT_ENTRIES * GPT_ENTRY_SIZE) as usize];
        assert_eq!(crc32(entries), read_le32(hdr, 88));
        assert_eq!(&entries[0..16], &ESP_TYPE_GUID);
        assert_eq!(read_le64(entries, 32), PART_LBA_START);

        let backup_hdr_off = ((total_sectors - 1) * 512) as usize;
        let bhdr = &data[backup_hdr_off..backup_hdr_off + 512];
        assert_eq!(&bhdr[0..8], b"EFI PART");
        assert_eq!(read_le64(bhdr, 24), total_sectors - 1);
        assert_eq!(read_le64(bhdr, 32), 1);
        let mut bhdr_zeroed = bhdr[0..92].to_vec();
        bhdr_zeroed[16..20].fill(0);
        assert_eq!(crc32(&bhdr_zeroed), read_le32(bhdr, 16));

        // FAT32 BPB & FSInfo & backup boot sector
        let part_off = (PART_LBA_START * 512) as usize;
        let bpb = &data[part_off..part_off + 512];
        assert_eq!(&bpb[82..90], b"FAT32   ");
        assert_eq!(read_le16(bpb, 11), 512);
        assert_eq!(bpb[13], 2);
        let rsvd = read_le16(bpb, 14) as usize;
        let num_fats = bpb[16] as usize;
        let fat_sz = read_le32(bpb, 36) as usize;
        let part_secs = read_le32(bpb, 32) as usize;
        let clusters = (part_secs - rsvd - num_fats * fat_sz) / 2;
        assert!(clusters >= 65_525, "must be FAT32 cluster count: {clusters}");

        // Backup boot sector at LBA 6 of partition matches primary boot sector
        assert_eq!(bpb, &data[part_off + 6 * 512..part_off + 7 * 512]);

        let fat1_off = part_off + rsvd * 512;
        let fat2_off = fat1_off + fat_sz * 512;
        assert_eq!(
            &data[fat1_off..fat1_off + fat_sz * 512],
            &data[fat2_off..fat2_off + fat_sz * 512]
        );
        let data_off = fat2_off + fat_sz * 512;

        // Verify directory tree & exact file contents
        let root = read_dir_entries(&data, fat1_off, data_off, 2);
        let find = |list: &[(String, u8, u32, u32)], n: &str| {
            list.iter().find(|e| e.0 == n).cloned().unwrap_or_else(|| panic!("missing {n} in {list:?}"))
        };
        let (_, _, vm_clus, vm_sz) = find(&root, "vmlinuz");
        assert_eq!(read_file_bytes(&data, fat1_off, data_off, vm_clus, vm_sz), b"LINUX-ZBOOT-IMAGE");
        let (_, _, ini_clus, ini_sz) = find(&root, "initramfs.img");
        assert_eq!(read_file_bytes(&data, fat1_off, data_off, ini_clus, ini_sz), vec![0xCDu8; 3500]);

        let (_, _, efi_clus, _) = find(&root, "EFI");
        let efi = read_dir_entries(&data, fat1_off, data_off, efi_clus);
        assert_eq!(find(&efi, "..").2, 0); // Root parent cluster is 0 in FAT32
        let (_, _, boot_clus, _) = find(&efi, "BOOT");
        let (_, _, fedora_clus, _) = find(&efi, "fedora");

        let boot = read_dir_entries(&data, fat1_off, data_off, boot_clus);
        assert_eq!(find(&boot, "..").2, efi_clus);
        let (_, _, b_shim_c, b_shim_s) = find(&boot, "BOOTAA64.EFI");
        assert_eq!(read_file_bytes(&data, fat1_off, data_off, b_shim_c, b_shim_s), b"MZ-SHIM-PAYLOAD");
        let (_, _, b_grub_c, b_grub_s) = find(&boot, "grubaa64.efi");
        assert_eq!(read_file_bytes(&data, fat1_off, data_off, b_grub_c, b_grub_s), vec![0xABu8; 4096]);
        let (_, _, b_cfg_c, b_cfg_s) = find(&boot, "grub.cfg");
        let cfg = String::from_utf8(read_file_bytes(&data, fat1_off, data_off, b_cfg_c, b_cfg_s)).unwrap();
        assert_eq!(cfg, format_grub_cfg(cmdline));

        let fedora = read_dir_entries(&data, fat1_off, data_off, fedora_clus);
        let (_, _, f_grub_c, f_grub_s) = find(&fedora, "grubaa64.efi");
        assert_eq!(read_file_bytes(&data, fat1_off, data_off, f_grub_c, f_grub_s), vec![0xABu8; 4096]);
        let (_, _, f_cfg_c, f_cfg_s) = find(&fedora, "grub.cfg");
        assert_eq!(
            String::from_utf8(read_file_bytes(&data, fat1_off, data_off, f_cfg_c, f_cfg_s)).unwrap(),
            cfg
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
