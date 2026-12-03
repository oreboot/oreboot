// SPDX-License-Identifier: GPL-2.0-only

//! Reusable `no_std` TPM 2.0 MMIO TIS Locality 0 driver, TCG PC Client PFP
//! Crypto-Agile Event Log builder, and ARM Firmware Handoff Specification
//! (DEN0135 v1.0) Transfer List builder/validator.

#![cfg_attr(not(test), no_std)]

pub mod eventlog;
pub mod tis;
pub mod transfer_list;
