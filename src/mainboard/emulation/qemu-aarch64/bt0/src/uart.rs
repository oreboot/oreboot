// SPDX-License-Identifier: GPL-2.0-only

use core::ptr::{read_volatile, write_volatile};
use embedded_hal_nb::serial::{ErrorType, Read, Write};
use log::{Error, Serial};

pub const PL011_BASE: usize = 0x0900_0000;

const UARTDR: usize = 0x000;
const UARTFR: usize = 0x018;
const UARTIBRD: usize = 0x024;
const UARTFBRD: usize = 0x028;
const UARTLCR_H: usize = 0x02C;
const UARTCR: usize = 0x030;
const UARTIMSC: usize = 0x038;

const FR_BUSY: u32 = 1 << 3;
const FR_RXFE: u32 = 1 << 4;
const FR_TXFF: u32 = 1 << 5;

pub struct Pl011Uart {
    base: usize,
}

impl Pl011Uart {
    pub const fn new(base: usize) -> Self {
        Self { base }
    }

    pub fn init(&self) {
        unsafe {
            write_volatile((self.base + UARTCR) as *mut u32, 0);
            write_volatile((self.base + UARTIMSC) as *mut u32, 0);
            write_volatile((self.base + UARTIBRD) as *mut u32, 13);
            write_volatile((self.base + UARTFBRD) as *mut u32, 1);
            write_volatile((self.base + UARTLCR_H) as *mut u32, (0b11 << 5) | (1 << 4));
            write_volatile(
                (self.base + UARTCR) as *mut u32,
                (1 << 0) | (1 << 8) | (1 << 9),
            );
        }
    }

    pub fn flush_blocking(&self) {
        while unsafe { (read_volatile((self.base + UARTFR) as *const u32) & FR_BUSY) != 0 } {
            core::hint::spin_loop();
        }
    }
}

impl ErrorType for Pl011Uart {
    type Error = Error;
}

impl Read<u8> for Pl011Uart {
    fn read(&mut self) -> nb::Result<u8, Self::Error> {
        let fr = unsafe { read_volatile((self.base + UARTFR) as *const u32) };
        if (fr & FR_RXFE) != 0 {
            Err(nb::Error::WouldBlock)
        } else {
            let dr = unsafe { read_volatile((self.base + UARTDR) as *const u32) };
            Ok((dr & 0xFF) as u8)
        }
    }
}

impl Write<u8> for Pl011Uart {
    fn write(&mut self, word: u8) -> nb::Result<(), Self::Error> {
        let fr = unsafe { read_volatile((self.base + UARTFR) as *const u32) };
        if (fr & FR_TXFF) != 0 {
            Err(nb::Error::WouldBlock)
        } else {
            unsafe {
                write_volatile((self.base + UARTDR) as *mut u32, word as u32);
            }
            Ok(())
        }
    }

    fn flush(&mut self) -> nb::Result<(), Self::Error> {
        let fr = unsafe { read_volatile((self.base + UARTFR) as *const u32) };
        if (fr & FR_BUSY) != 0 {
            Err(nb::Error::WouldBlock)
        } else {
            Ok(())
        }
    }
}

impl Serial for Pl011Uart {}
