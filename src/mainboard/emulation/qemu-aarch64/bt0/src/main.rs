// SPDX-License-Identifier: GPL-2.0-only

#![no_std]
#![no_main]

use core::arch::{asm, global_asm};
use core::panic::PanicInfo;
use core::ptr::{addr_of_mut, read_volatile};

global_asm!(include_str!("bootblock.S"));

#[macro_use]
extern crate log;

mod uart;

use fdt::Fdt;
use layoutflash::areas::get_stage;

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
    fn jump_to_payload(x0: usize, x1: usize, x2: usize, x3: usize, entry: usize) -> !;
}

#[repr(C, align(4096))]
struct PageTable([u64; 512]);

static mut L1_TABLE: PageTable = PageTable([0; 512]);
static mut L2_LOW: PageTable = PageTable([0; 512]);
static mut L2_DRAM: PageTable = PageTable([0; 512]);

static mut SERIAL: Option<uart::Pl011Uart> = None;

/// Enables a 39-bit VA / 40-bit PA identity-mapped MMU so `core` slice copies
/// and FDT parsing run with normal cacheable memory semantics and unaligned
/// access support. Torn down cleanly in `jump_to_payload` before handoff.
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
    let fdt_addr = if let Ok(fdt) = Fdt::new(fdt_slice) {
        if let Some(mem) = fdt.memory().regions().next() {
            println!(
                "[oreboot:fdt] QEMU FDT @ 0x{:x} ({} bytes): DRAM 0x{:x} ({} MiB)",
                QEMU_FDT_ADDR,
                fdt.total_size(),
                mem.starting_address as usize,
                mem.size.unwrap_or(0) / (1024 * 1024)
            );
        }
        QEMU_FDT_ADDR
    } else {
        println!("[oreboot:fdt] No FDT detected @ 0x{:x}", QEMU_FDT_ADDR);
        0
    };

    let (flash_off, area_size) = payload_area_from_dtfs();
    let Some((entry_addr, copy_len)) = load_payload(flash_off, area_size) else {
        println!("[oreboot:bt0] No payload found in flash or DRAM; halting.");
        loop {
            asm!("wfe");
        }
    };

    dcache_clean_invalidate_range(entry_addr, copy_len);

    println!(
        "[oreboot:bt0] Jumping to payload @ 0x{:x} (x0=0x{:x})",
        entry_addr, fdt_addr
    );
    if let Some(s) = (*addr_of_mut!(SERIAL)).as_ref() {
        s.flush_blocking();
    }

    jump_to_payload(fdt_addr, 0, 0, 0, entry_addr)
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    println!("[oreboot:PANIC] {}", info);
    loop {
        unsafe { asm!("wfe") };
    }
}
