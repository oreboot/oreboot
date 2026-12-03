# QEMU AArch64 (`virt`)

Stage 1 (`bt0`) firmware for `qemu-system-aarch64 -machine virt`.

## Memory Map

- `0x0000_0000 .. 0x0003_8000`: `bt0` flash bootblock (224 KiB)
- `0x0003_8000 .. 0x0004_0000`: `layoutflash` DTFS manifest (`platform.dtb`)
- `0x0004_0000 .. 0x0040_0000`: Flash `payload` area (3.75 MiB)
- `0x4000_0000 .. 0x4010_0000`: QEMU-supplied FDT
- `0x4011_0000 .. 0x4020_0000`: `bt0` `.data`, `.bss`, page tables, and stack
- `0x4020_0000`: Payload load / execution address

## Build & Run

```sh
# Build ROM image (uses aarch64-unknown-none-softfloat)
cargo xtask make --release --mainboard emulation/qemu-aarch64

# Embed a payload in flash or pass one to QEMU
make -C src/mainboard/emulation/qemu-aarch64 run PAYLOAD=/path/to/Image
```

`bt0` drops to EL1h, initializes PL011 UART, loads the payload (supporting both
raw binaries and standard Linux ARM64 `Image` headers), optionally measures
`bt0` and the payload into PCR 0 via a QEMU `tcg,tpm-tis-mmio` device and emits
an ARM Firmware Handoff Specification (DEN0135 v1.0) Transfer List
(`TL_TAG_TPM_EVENT_LOG = 5`), cleans and invalidates caches, disables the MMU
and D-cache, and jumps to the payload with `x0 = fdt_addr` (and
`x1 = 0x0000_0001_4a0f_b10b`, `x3 = transfer_list_addr` when measured boot is
active).

## Testing with `swtpm`

```sh
swtpm socket --tpmstate dir=/tmp/swtpm --ctrl type=unixio,path=/tmp/swtpm/sock --tpm2 --daemon
qemu-system-aarch64 -machine virt -cpu cortex-a53 -m 512M -nographic \
  -bios src/mainboard/emulation/qemu-aarch64/oreboot-emulation-qemu-aarch64.bin \
  -chardev socket,id=chrtpm,path=/tmp/swtpm/sock \
  -tpmdev emulator,id=tpm0,chardev=chrtpm \
  -device tpm-tis-device,tpmdev=tpm0
```
