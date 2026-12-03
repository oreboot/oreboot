// SPDX-License-Identifier: GPL-2.0-only

#![no_std]
#![no_main]

use core::arch::{asm, global_asm};
use core::panic::PanicInfo;
use core::ptr::{addr_of, addr_of_mut, read_volatile};

global_asm!(include_str!("bootblock.S"));

#[macro_use]
extern crate log;

mod uart;

use fdt::Fdt;
use layoutflash::areas::get_stage;
use tpm::eventlog::{sha256_digest, Sha256Hasher, Tcg2EventLog, EV_POST_CODE, EV_S_CRTM_CONTENTS};
use tpm::tis::{MmioTis, StartupOutcome, Tpm2Tis};
use tpm::transfer_list::{TransferListBuilder, DEN0135_AARCH64_X1};

const QEMU_FDT_ADDR: usize = 0x4000_0000;
const QEMU_FDT_MAX_SIZE: usize = 0x0010_0000;

const FLASH_DTFS_OFFSET: usize = 0x0003_8000;
const FLASH_DTFS_SIZE: usize = 0x0000_8000;
const DEFAULT_PAYLOAD_FLASH_OFFSET: usize = 0x0004_0000;
const DEFAULT_PAYLOAD_MAX_SIZE: usize = 0x003C_0000;

const PAYLOAD_LOAD_BASE: usize = 0x4020_0000;
const ARM64_IMAGE_MAGIC: u32 = 0x644D_5241; // "ARM\x64"
const MAX_TEXT_OFFSET: usize = 0x0020_0000;

extern "C" {
    static _bt0_flash_end: u8;
    fn jump_to_payload(x0: usize, x1: usize, x2: usize, x3: usize, entry: usize) -> !;
}

#[repr(C, align(4096))]
struct PageTable([u64; 512]);

#[repr(C, align(4096))]
struct TransferListStorage([u8; 4096]);

static mut L1_TABLE: PageTable = PageTable([0; 512]);
static mut L2_LOW: PageTable = PageTable([0; 512]);
static mut L2_DRAM: PageTable = PageTable([0; 512]);
static mut TRANSFER_LIST_BUF: TransferListStorage = TransferListStorage([0; 4096]);

static mut SERIAL: Option<uart::Pl011Uart> = None;

/// Enables a 39-bit VA / 40-bit PA identity-mapped MMU so `core` slice copies,
/// SHA-256, and FDT parsing run with normal cacheable memory semantics and
/// unaligned access support. Torn down cleanly in `jump_to_payload` before handoff.
unsafe fn setup_identity_mmu() {
    // Attr0 = 0x00 (Device-nGnRnE), Attr1 = 0xFF (Normal Inner/Outer WB Cacheable)
    const ATTR_DEVICE: u64 = 0 << 2;
    const ATTR_NORMAL_WB: u64 = 1 << 2;
    const AF: u64 = 1 << 10;
    const SH_INNER: u64 = 0b11 << 8;
    const DESC_BLOCK: u64 = 0b01;
    const DESC_TABLE: u64 = 0b11;

    let l1 = (*addr_of_mut!(L1_TABLE)).0.as_mut_ptr();
    let l2_low = (*addr_of_mut!(L2_LOW)).0.as_mut_ptr();
    let l2_dram = (*addr_of_mut!(L2_DRAM)).0.as_mut_ptr();

    // L2_LOW covers 0x0000_0000 .. 0x3FFF_FFFF in 2 MiB blocks.
    for i in 0..512usize {
        let pa = (i as u64) << 21;
        let desc = if i < 64 {
            // 0x0000_0000 .. 0x07FF_FFFF (128 MiB NOR Flash): Normal WB
            pa | AF | SH_INNER | ATTR_NORMAL_WB | DESC_BLOCK
        } else {
            // 0x0800_0000 .. 0x3FFF_FFFF (GIC, UART, TPM TIS, PCIe MMIO/IO): Device
            pa | AF | ATTR_DEVICE | DESC_BLOCK
        };
        l2_low.add(i).write_volatile(desc);
    }

    // L2_DRAM covers 0x4000_0000 .. 0x7FFF_FFFF (first 1 GiB DRAM): Normal WB.
    for i in 0..512usize {
        let pa = 0x4000_0000u64 + ((i as u64) << 21);
        l2_dram
            .add(i)
            .write_volatile(pa | AF | SH_INNER | ATTR_NORMAL_WB | DESC_BLOCK);
    }

    // L1_TABLE maps 0x0000_0000 .. 0x7FFF_FFFF (flash, MMIO, first 1 GiB DRAM);
    // entries 2..512 remain invalid (0) to fault stray accesses above 2 GiB.
    l1.add(0).write_volatile((l2_low as u64) | DESC_TABLE);
    l1.add(1).write_volatile((l2_dram as u64) | DESC_TABLE);
    for i in 2..512usize {
        l1.add(i).write_volatile(0);
    }

    let mair: u64 = 0x00_00_FF_00;
    // T0SZ = 25 (39-bit VA), IRGN0/ORGN0 = WBWA, SH0 = Inner Shareable,
    // TG0 = 4 KiB, EPD1 = 1 (disable TTBR1 walks), IPS = 40-bit PA.
    let tcr: u64 = 25 | (0b01 << 8) | (0b01 << 10) | (0b11 << 12) | (1 << 23) | (0b010 << 32);
    let ttbr0: u64 = l1 as u64;

    asm!(
        "dsb sy",
        "tlbi vmalle1",
        "ic iallu",
        "dsb sy",
        "isb",
        "msr mair_el1, {mair}",
        "msr tcr_el1, {tcr}",
        "msr ttbr0_el1, {ttbr0}",
        "isb",
        "mrs {tmp}, sctlr_el1",
        "orr {tmp}, {tmp}, #(1 << 0)",
        "orr {tmp}, {tmp}, #(1 << 2)",
        "orr {tmp}, {tmp}, #(1 << 12)",
        "bic {tmp}, {tmp}, #(1 << 1)",
        "msr sctlr_el1, {tmp}",
        "dsb sy",
        "isb",
        mair = in(reg) mair,
        tcr = in(reg) tcr,
        ttbr0 = in(reg) ttbr0,
        tmp = out(reg) _,
    );
}

unsafe fn dcache_clean_invalidate_range(start: usize, len: usize) {
    if len == 0 {
        return;
    }
    let ctr: u64;
    asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack));
    let dminline = ((ctr >> 16) & 0xF) as u32;
    let line_size = 4usize << dminline;
    let mut addr = start & !(line_size - 1);
    let end = start.saturating_add(len);
    while addr < end {
        asm!("dc civac, {}", in(reg) addr, options(nostack));
        addr = addr.saturating_add(line_size);
    }
    asm!("dsb sy", options(nostack));
}

fn read_be_cells(bytes: &[u8], cells: usize) -> Option<u64> {
    if cells == 0 || cells > 2 || bytes.len() < cells * 4 {
        return None;
    }
    let mut val = 0u64;
    for i in 0..cells {
        let word = u32::from_be_bytes([
            bytes[i * 4],
            bytes[i * 4 + 1],
            bytes[i * 4 + 2],
            bytes[i * 4 + 3],
        ]) as u64;
        val = (val << 32) | word;
    }
    Some(val)
}

/// Resolves a `tcg,tpm-tis-mmio` device's CPU physical address from the QEMU FDT,
/// honoring Devicetree `#address-cells`, `#size-cells`, and parent `ranges` translation.
fn probe_tpm_tis_base(fdt: &Fdt) -> Option<usize> {
    let root_addr_cells = fdt
        .find_node("/")
        .and_then(|n| n.property("#address-cells"))
        .and_then(|p| p.as_usize())
        .unwrap_or(2);

    // Check under qemu,platform (standard QEMU virt sysbus placement).
    if let Some(pbus) = fdt.find_compatible(&["qemu,platform"]) {
        let child_addr_cells = pbus
            .property("#address-cells")
            .and_then(|p| p.as_usize())
            .unwrap_or(1);
        let child_size_cells = pbus
            .property("#size-cells")
            .and_then(|p| p.as_usize())
            .unwrap_or(1);

        if let Some(tpm) = pbus.children().find(|c| {
            c.compatible()
                .is_some_and(|compat| compat.all().any(|s| s == "tcg,tpm-tis-mmio"))
        }) {
            let reg_bytes = tpm.property("reg")?.value;
            let child_addr = read_be_cells(reg_bytes, child_addr_cells)?;
            let ranges = pbus.property("ranges")?.value;
            if ranges.is_empty() {
                return usize::try_from(child_addr).ok();
            }
            let stride = (child_addr_cells + root_addr_cells + child_size_cells) * 4;
            if stride == 0 {
                return None;
            }
            let mut off = 0usize;
            while off + stride <= ranges.len() {
                let r_child = read_be_cells(&ranges[off..], child_addr_cells)?;
                let r_parent =
                    read_be_cells(&ranges[off + child_addr_cells * 4..], root_addr_cells)?;
                let r_size = read_be_cells(
                    &ranges[off + (child_addr_cells + root_addr_cells) * 4..],
                    child_size_cells,
                )?;
                if child_addr >= r_child && child_addr < r_child.saturating_add(r_size) {
                    return usize::try_from(r_parent.checked_add(child_addr - r_child)?).ok();
                }
                off += stride;
            }
            return None;
        }
    }

    // Fallback: direct child of root using root #address-cells.
    let tpm = fdt.find_compatible(&["tcg,tpm-tis-mmio"])?;
    let reg_bytes = tpm.property("reg")?.value;
    usize::try_from(read_be_cells(reg_bytes, root_addr_cells)?).ok()
}

fn format_hex_32(digest: &[u8; 32], out: &mut [u8; 64]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for (i, &b) in digest.iter().enumerate() {
        out[i * 2] = HEX[(b >> 4) as usize];
        out[i * 2 + 1] = HEX[(b & 0x0F) as usize];
    }
}

/// Hashes `len` bytes starting at physical address `0` (NOR flash) without
/// constructing a Rust pointer or slice at address `0`.
unsafe fn hash_flash_from_zero(len: usize) -> [u8; 32] {
    let mut hasher = Sha256Hasher::new();
    let mut chunk = [0u8; 64];
    let mut off = 0usize;
    while off < len {
        let n = (len - off).min(chunk.len());
        for (i, slot) in chunk.iter_mut().take(n).enumerate() {
            let byte: u32;
            asm!(
                "ldrb {val:w}, [{addr}]",
                addr = in(reg) (off + i),
                val = lateout(reg) byte,
                options(readonly, nostack)
            );
            *slot = byte as u8;
        }
        hasher.update(&chunk[..n]);
        off += n;
    }
    hasher.finalize()
}

/// Initializes TPM 2.0 TIS Locality 0, measures `bt0` and the loaded payload
/// into PCR 0, emits a DEN0135 v1.0 Transfer List (`TL_TAG_TPM_EVENT_LOG = 5`)
/// in `TRANSFER_LIST_BUF`, and returns `Some((tl_addr, tl_used_size))`.
unsafe fn measure_and_emit_transfer_list(
    tpm_base: usize,
    payload_slice: Option<&[u8]>,
) -> Option<(usize, usize)> {
    let tpm = Tpm2Tis::new(MmioTis::new(tpm_base));
    let (vid, did) = match tpm.probe() {
        Ok(ids) => ids,
        Err(e) => {
            println!("[oreboot:tpm] Probe failed @ 0x{:x}: {:?}", tpm_base, e);
            return None;
        }
    };

    let outcome = match tpm.startup_clear() {
        Ok(o) => o,
        Err(e) => {
            println!("[oreboot:tpm] TPM2_Startup failed: {:?}", e);
            tpm.relinquish_locality0();
            return None;
        }
    };

    println!(
        "[oreboot:tpm] TPM 2.0 TIS @ 0x{:x} (VID=0x{:04x} DID=0x{:04x}, {:?})",
        tpm_base, vid, did, outcome
    );

    if outcome == StartupOutcome::AlreadyInitialized {
        println!("[oreboot:tpm] TPM already initialized; skipping PCR 0 re-extension");
        tpm.relinquish_locality0();
        return None;
    }

    let bt0_len = addr_of!(_bt0_flash_end) as usize;
    let bt0_digest = hash_flash_from_zero(bt0_len);
    if let Err(e) = tpm.pcr_extend_sha256(0, &bt0_digest) {
        println!("[oreboot:tpm] PCR[0] extend (bt0) failed: {:?}", e);
        tpm.relinquish_locality0();
        return None;
    }

    let mut log_buf = [0u8; 512];
    let mut evlog = match Tcg2EventLog::new(&mut log_buf) {
        Ok(l) => l,
        Err(e) => {
            println!("[oreboot:tpm] Event log init failed: {:?}", e);
            tpm.relinquish_locality0();
            return None;
        }
    };
    if let Err(e) = evlog.append_sha256(0, EV_S_CRTM_CONTENTS, &bt0_digest, b"oreboot bt0") {
        println!("[oreboot:tpm] Event log append (bt0) failed: {:?}", e);
        tpm.relinquish_locality0();
        return None;
    }

    if let Some(s2) = payload_slice {
        let s2_digest = sha256_digest(s2);
        if let Err(e) = tpm.pcr_extend_sha256(0, &s2_digest) {
            println!("[oreboot:tpm] PCR[0] extend (payload) failed: {:?}", e);
            tpm.relinquish_locality0();
            return None;
        }
        if let Err(e) = evlog.append_sha256(0, EV_POST_CODE, &s2_digest, b"oreboot payload") {
            println!("[oreboot:tpm] Event log append (payload) failed: {:?}", e);
            tpm.relinquish_locality0();
            return None;
        }
    }

    if let Ok(pcr0) = tpm.pcr_read_sha256(0) {
        let mut hex = [0u8; 64];
        format_hex_32(&pcr0, &mut hex);
        let hex_str = core::str::from_utf8(&hex).unwrap_or("");
        println!(
            "[oreboot:tpm] Measured bt0 ({}B){} -> PCR[0]={}",
            bt0_len,
            if payload_slice.is_some() {
                " + payload"
            } else {
                ""
            },
            hex_str
        );
    }

    tpm.relinquish_locality0();

    let tl_storage = &mut (*addr_of_mut!(TRANSFER_LIST_BUF)).0;
    let mut tl = match TransferListBuilder::new(tl_storage) {
        Ok(b) => b,
        Err(e) => {
            println!("[oreboot:tpm] Transfer List init failed: {:?}", e);
            return None;
        }
    };
    if let Err(e) = tl.add_tpm_event_log(0, evlog.as_bytes()) {
        println!("[oreboot:tpm] Transfer List append failed: {:?}", e);
        return None;
    }
    let tl_used = tl.finalize();
    let tl_addr = tl_storage.as_ptr() as usize;
    println!(
        "[oreboot:tpm] Emitted DEN0135 Transfer List @ 0x{:x} ({}B, event_log={}B)",
        tl_addr,
        tl_used,
        evlog.len()
    );
    Some((tl_addr, tl_used))
}

fn payload_area_from_dtfs() -> (usize, usize) {
    let dtfs_slice =
        unsafe { core::slice::from_raw_parts(FLASH_DTFS_OFFSET as *const u8, FLASH_DTFS_SIZE) };
    if let Ok(flash_fdt) = Fdt::new(dtfs_slice) {
        if let Ok(area) = get_stage(&flash_fdt, "payload") {
            let off = area.offset.unwrap_or(DEFAULT_PAYLOAD_FLASH_OFFSET);
            println!(
                "[oreboot:layoutflash] Found stage 'payload' ({}) @ flash 0x{:x} (size 0x{:x})",
                area.name, off, area.size
            );
            return (off, area.size);
        }
    }
    (DEFAULT_PAYLOAD_FLASH_OFFSET, DEFAULT_PAYLOAD_MAX_SIZE)
}

/// Inspects a flash payload region for a standard Linux ARM64 `Image` header
/// (`ARM\x64` at `+0x38`); falls back to copying the raw area into `PAYLOAD_LOAD_BASE`.
unsafe fn load_payload(flash_off: usize, area_size: usize) -> Option<(usize, usize)> {
    let first_word = read_volatile(flash_off as *const u64);
    if first_word != u64::MAX && first_word != 0 {
        let (load_addr, copy_len) = if area_size >= 0x40
            && read_volatile((flash_off + 0x38) as *const u32) == ARM64_IMAGE_MAGIC
        {
            let text_off = read_volatile((flash_off + 0x08) as *const u64) as usize;
            let image_size = read_volatile((flash_off + 0x10) as *const u64) as usize;
            let dst = if text_off <= MAX_TEXT_OFFSET {
                PAYLOAD_LOAD_BASE + text_off
            } else {
                PAYLOAD_LOAD_BASE
            };
            let len = if (0x40..=area_size).contains(&image_size) {
                image_size
            } else {
                area_size
            };
            println!(
                "[oreboot:bt0] Detected ARM64 Image header (size=0x{:x}, text_offset=0x{:x})",
                len, text_off
            );
            (dst, len)
        } else {
            (PAYLOAD_LOAD_BASE, area_size)
        };

        core::ptr::copy_nonoverlapping(flash_off as *const u8, load_addr as *mut u8, copy_len);
        return Some((load_addr, copy_len));
    }

    // Fall back to a payload pre-loaded into DRAM (e.g., QEMU `-device loader`).
    let dram_word = read_volatile(PAYLOAD_LOAD_BASE as *const u32);
    if dram_word != 0 && dram_word != u32::MAX {
        println!(
            "[oreboot:bt0] Using payload pre-loaded in DRAM @ 0x{:x}",
            PAYLOAD_LOAD_BASE
        );
        return Some((PAYLOAD_LOAD_BASE, 0));
    }

    None
}

/// Stage 1 entry point invoked by `bootblock.S` after dropping to EL1 and
/// initializing `.data`, `.bss`, and the stack.
///
/// # Safety
/// Must be entered once at cold boot on CPU 0 from `bootblock.S`.
#[no_mangle]
pub unsafe extern "C" fn _start() -> ! {
    setup_identity_mmu();

    let uart = uart::Pl011Uart::new(uart::PL011_BASE);
    uart.init();
    (*addr_of_mut!(SERIAL)).replace(uart);
    if let Some(s) = (*addr_of_mut!(SERIAL)).as_mut() {
        log::init(s);
    }

    println!("[oreboot:bt0] QEMU AArch64 Stage 1 initialized");

    let fdt_slice = core::slice::from_raw_parts(QEMU_FDT_ADDR as *const u8, QEMU_FDT_MAX_SIZE);
    let (fdt_addr, tpm_base) = if let Ok(fdt) = Fdt::new(fdt_slice) {
        let tpm = probe_tpm_tis_base(&fdt);
        if let Some(mem) = fdt.memory().regions().next() {
            println!(
                "[oreboot:fdt] QEMU FDT @ 0x{:x} ({} bytes): DRAM 0x{:x} ({} MiB)",
                QEMU_FDT_ADDR,
                fdt.total_size(),
                mem.starting_address as usize,
                mem.size.unwrap_or(0) / (1024 * 1024)
            );
        }
        (QEMU_FDT_ADDR, tpm)
    } else {
        println!("[oreboot:fdt] No FDT detected @ 0x{:x}", QEMU_FDT_ADDR);
        (0, None)
    };

    let (flash_off, area_size) = payload_area_from_dtfs();
    let Some((entry_addr, copy_len)) = load_payload(flash_off, area_size) else {
        println!("[oreboot:bt0] No payload found in flash or DRAM; halting.");
        loop {
            asm!("wfe");
        }
    };

    let payload_slice = if copy_len > 0 {
        Some(core::slice::from_raw_parts(
            entry_addr as *const u8,
            copy_len,
        ))
    } else {
        None
    };

    let tl_info = tpm_base.and_then(|base| measure_and_emit_transfer_list(base, payload_slice));

    dcache_clean_invalidate_range(entry_addr, copy_len);
    let (x1, x3) = if let Some((tl_addr, tl_used)) = tl_info {
        dcache_clean_invalidate_range(tl_addr, tl_used);
        (DEN0135_AARCH64_X1 as usize, tl_addr)
    } else {
        (0, 0)
    };

    println!(
        "[oreboot:bt0] Jumping to payload @ 0x{:x} (x0=0x{:x}, x1=0x{:x}, x3=0x{:x})",
        entry_addr, fdt_addr, x1, x3
    );
    if let Some(s) = (*addr_of_mut!(SERIAL)).as_ref() {
        s.flush_blocking();
    }

    jump_to_payload(fdt_addr, x1, 0, x3, entry_addr)
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    println!("[oreboot:PANIC] {}", info);
    loop {
        unsafe { asm!("wfe") };
    }
}
