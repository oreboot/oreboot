# SPDX-License-Identifier: GPL-2.0-only

IMAGE   := $(CURDIR)/oreboot-emulation-qemu-aarch64.bin
QEMU    ?= qemu-system-aarch64
VERBOSE ?= -vvvv

PAYLOAD_ARG  := $(if $(PAYLOAD),--payload $(PAYLOAD),)
DRAM_LOADER  := $(if $(DRAM_PAYLOAD),-device loader,addr=0x40200000,file=$(DRAM_PAYLOAD),)

cibuild: mainboard

nop:
	echo nope...

ciclippy: nop
citest: nop
checkformat: nop
objdump:
	cargo xtask asm --release

mainboard:
	cargo xtask make --release $(VERBOSE) $(PAYLOAD_ARG)

run: mainboard
	$(QEMU) -machine virt -cpu cortex-a53 -m 512M -nographic -bios $(IMAGE) $(DRAM_LOADER)
