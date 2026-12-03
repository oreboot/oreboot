// SPDX-License-Identifier: GPL-2.0-only

.section ".text.boot", "ax"

.global _boot
_boot:
    // Park secondary CPUs across all affinity levels (Aff0..Aff3).
    mrs     x0, mpidr_el1
    ldr     x1, =0x00ff00ffffff
    tst     x0, x1
    b.ne    _asm_halt

    mrs     x0, CurrentEL
    lsr     x0, x0, #2
    cmp     x0, #3
    b.eq    .Ldrop_from_el3
    cmp     x0, #2
    b.eq    .Ldrop_from_el2
    b       .Lel1_entry

.Ldrop_from_el3:
    // Drop to AArch64 Secure EL1h (SCR_EL3.RW=1, NS=0) so execution can
    // continue from Secure pflash0 at 0x0000_0000 under `virt,secure=on`.
    mov     x0, #(1 << 10)          // SCR_EL3.RW = 1
    msr     scr_el3, x0
    msr     cptr_el3, xzr
    ldr     x0, =0x30d00800         // SCTLR_EL1 RES1 bits, MMU/C/I disabled
    msr     sctlr_el1, x0
    mov     x0, #0x3c5              // DAIF masked, EL1h
    msr     spsr_el3, x0
    adr     x0, .Lel1_entry
    msr     elr_el3, x0
    eret

.Ldrop_from_el2:
    mov     x0, #(1 << 31)          // HCR_EL2.RW = 1 (AArch64 EL1)
    msr     hcr_el2, x0
    mov     x0, #3                  // CNTHCTL_EL2: EL1PCTEN | EL1PCEN
    msr     cnthctl_el2, x0
    msr     cntvoff_el2, xzr
    msr     cptr_el2, xzr
    ldr     x0, =0x30d00800         // SCTLR_EL1 RES1 bits, MMU/C/I disabled
    msr     sctlr_el1, x0
    mov     x0, #0x3c5              // DAIF masked, EL1h
    msr     spsr_el2, x0
    adr     x0, .Lel1_entry
    msr     elr_el2, x0
    eret

.Lel1_entry:
    // Allow FP/SIMD in EL1 for downstream payloads.
    mov     x0, #(3 << 20)
    msr     cpacr_el1, x0
    isb

    // Initialize stack in DRAM.
    ldr     x0, =_stack
    mov     sp, x0

    // Copy .data from flash (_sidata) to DRAM (_sdata .. _edata).
    ldr     x0, =_sidata
    ldr     x1, =_sdata
    ldr     x2, =_edata
.Lcopy_data:
    cmp     x1, x2
    b.hs    .Lzero_bss
    ldr     x3, [x0], #8
    str     x3, [x1], #8
    b       .Lcopy_data

.Lzero_bss:
    // Zero .bss (_sbss .. _ebss).
    ldr     x1, =_sbss
    ldr     x2, =_ebss
.Lzero_bss_loop:
    cmp     x1, x2
    b.hs    .Lcall_main
    str     xzr, [x1], #8
    b       .Lzero_bss_loop

.Lcall_main:
    bl      _start

_asm_halt:
    wfe
    b       _asm_halt

// extern "C" fn jump_to_payload(x0: usize, x1: usize, x2: usize, x3: usize, entry: usize) -> !
// Disables MMU and D-cache with no memory accesses after SCTLR_EL1 update,
// invalidates TLB and I-cache, and branches to the payload entry point.
.global jump_to_payload
jump_to_payload:
    dsb     sy
    mrs     x5, sctlr_el1
    bic     x5, x5, #(1 << 0)       // M = 0 (MMU disabled)
    bic     x5, x5, #(1 << 2)       // C = 0 (D-cache disabled)
    msr     sctlr_el1, x5
    isb
    tlbi    vmalle1
    ic      iallu
    dsb     sy
    isb
    br      x4
