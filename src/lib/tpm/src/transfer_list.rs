// SPDX-License-Identifier: GPL-2.0-only

//! ARM Firmware Handoff Specification (DEN0135) Transfer List builder
//! and validator (header version 2, AArch64 register convention version 1).

pub const TRANSFER_LIST_SIGNATURE: u32 = 0x4A0F_B10B;
/// Transfer List header version 2 (additive byte-sum checksum; version 1 was
/// withdrawn in Firmware Handoff Specification v0.9/v1.0).
pub const TRANSFER_LIST_VERSION: u8 = 2;
pub const TRANSFER_LIST_HEADER_SIZE: usize = 24;
pub const TRANSFER_ENTRY_HEADER_SIZE: usize = 8;
pub const TRANSFER_LIST_ALIGN_LOG2: u8 = 3; // 2^3 = 8-byte alignment
pub const TRANSFER_LIST_ALIGNMENT: usize = 1 << TRANSFER_LIST_ALIGN_LOG2;

pub const TRANSFER_LIST_FL_HAS_CHECKSUM: u32 = 1 << 0;
pub const TRANSFER_LIST_EVENTLOG_FL_NEED_TO_REPLAY: u32 = 1 << 0;

/// DEN0135 v1.0 AArch64 register convention `x1` value:
/// bits `[31:0]` = `TRANSFER_LIST_SIGNATURE` (`0x4A0FB10B`),
/// bits `[39:32]` = register convention version (`1`).
pub const DEN0135_AARCH64_X1: u64 = (1u64 << 32) | (TRANSFER_LIST_SIGNATURE as u64);

pub const TL_TAG_EMPTY: u32 = 0;
pub const TL_TAG_FDT: u32 = 1;
pub const TL_TAG_HOB_BLOCK: u32 = 2;
pub const TL_TAG_HOB_LIST: u32 = 3;
pub const TL_TAG_ACPI_TABLE_AGGREGATE: u32 = 4;
pub const TL_TAG_TPM_EVENT_LOG: u32 = 5;
pub const TL_TAG_TPM_CRB_BASE: u32 = 6;

const TL_TAG_ID_MASK: u32 = 0x00FF_FFFF;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferListError {
    BufferTooSmall,
    InvalidTag,
    BadSignature,
    UnsupportedVersion,
    BadChecksum,
    MalformedLayout,
}

#[inline]
const fn align_up(val: usize, align: usize) -> Option<usize> {
    match val.checked_add(align - 1) {
        Some(v) => Some(v & !(align - 1)),
        None => None,
    }
}

/// Builder for a DEN0135 v1.0 Transfer List inside a caller-provided buffer.
pub struct TransferListBuilder<'a> {
    buf: &'a mut [u8],
    used: usize,
}

impl<'a> TransferListBuilder<'a> {
    /// Initializes a Transfer List header in `buf`.
    pub fn new(buf: &'a mut [u8]) -> Result<Self, TransferListError> {
        if buf.len() < TRANSFER_LIST_HEADER_SIZE {
            return Err(TransferListError::BufferTooSmall);
        }
        let total_size = u32::try_from(buf.len()).map_err(|_| TransferListError::BufferTooSmall)?;

        buf[..TRANSFER_LIST_HEADER_SIZE].fill(0);
        // TransferListHeader (24 bytes):
        // +0..+4:  signature (u32 LE) = 0x4A0FB10B
        // +4:      checksum (u8, filled in finalize())
        // +5:      version (u8) = 2
        // +6:      hdr_size (u8) = 24
        // +7:      alignment (u8) = 3 (8 bytes)
        // +8..+12: used_size (u32 LE)
        // +12..+16: total_size (u32 LE)
        // +16..+20: flags (u32 LE) = HAS_CHECKSUM
        // +20..+24: reserved (u32 LE) = 0
        buf[0..4].copy_from_slice(&TRANSFER_LIST_SIGNATURE.to_le_bytes());
        buf[5] = TRANSFER_LIST_VERSION;
        buf[6] = TRANSFER_LIST_HEADER_SIZE as u8;
        buf[7] = TRANSFER_LIST_ALIGN_LOG2;
        buf[8..12].copy_from_slice(&(TRANSFER_LIST_HEADER_SIZE as u32).to_le_bytes());
        buf[12..16].copy_from_slice(&total_size.to_le_bytes());
        buf[16..20].copy_from_slice(&TRANSFER_LIST_FL_HAS_CHECKSUM.to_le_bytes());

        Ok(Self {
            buf,
            used: TRANSFER_LIST_HEADER_SIZE,
        })
    }

    /// Appends an arbitrary 8-byte-aligned Transfer Entry with `tag_id`.
    pub fn add_entry(&mut self, tag_id: u32, payload: &[u8]) -> Result<(), TransferListError> {
        self.add_prefixed_entry(tag_id, &[], payload)
    }

    /// Appends a `TL_TAG_TPM_EVENT_LOG` (`5`) entry with its 4-byte `flags`
    /// header followed by the raw TCG2 event log bytes.
    pub fn add_tpm_event_log(
        &mut self,
        flags: u32,
        event_log: &[u8],
    ) -> Result<(), TransferListError> {
        self.add_prefixed_entry(TL_TAG_TPM_EVENT_LOG, &flags.to_le_bytes(), event_log)
    }

    fn add_prefixed_entry(
        &mut self,
        tag_id: u32,
        prefix: &[u8],
        payload: &[u8],
    ) -> Result<(), TransferListError> {
        if tag_id > TL_TAG_ID_MASK {
            return Err(TransferListError::InvalidTag);
        }
        let data_size = prefix
            .len()
            .checked_add(payload.len())
            .ok_or(TransferListError::BufferTooSmall)?;
        let data_size_u32 =
            u32::try_from(data_size).map_err(|_| TransferListError::BufferTooSmall)?;

        let entry_start = align_up(self.used, TRANSFER_LIST_ALIGNMENT)
            .ok_or(TransferListError::BufferTooSmall)?;
        let payload_end = entry_start
            .checked_add(TRANSFER_ENTRY_HEADER_SIZE)
            .and_then(|v| v.checked_add(data_size))
            .ok_or(TransferListError::BufferTooSmall)?;
        let aligned_end = align_up(payload_end, TRANSFER_LIST_ALIGNMENT)
            .ok_or(TransferListError::BufferTooSmall)?;
        if aligned_end > self.buf.len() {
            return Err(TransferListError::BufferTooSmall);
        }

        // Zero any inter-entry or trailing alignment padding.
        self.buf[self.used..entry_start].fill(0);
        self.buf[payload_end..aligned_end].fill(0);

        let tag_and_hdr = ((TRANSFER_ENTRY_HEADER_SIZE as u32) << 24) | (tag_id & TL_TAG_ID_MASK);
        self.buf[entry_start..entry_start + 4].copy_from_slice(&tag_and_hdr.to_le_bytes());
        self.buf[entry_start + 4..entry_start + 8].copy_from_slice(&data_size_u32.to_le_bytes());

        let data_start = entry_start + TRANSFER_ENTRY_HEADER_SIZE;
        self.buf[data_start..data_start + prefix.len()].copy_from_slice(prefix);
        self.buf[data_start + prefix.len()..payload_end].copy_from_slice(payload);

        self.used = aligned_end;
        Ok(())
    }

    /// Finalizes `used_size` and computes the 8-bit wrapping checksum over
    /// `0..used_size`, returning `used_size`.
    pub fn finalize(self) -> usize {
        self.buf[8..12].copy_from_slice(&(self.used as u32).to_le_bytes());
        self.buf[4] = 0;
        let mut sum: u8 = 0;
        for &b in &self.buf[..self.used] {
            sum = sum.wrapping_add(b);
        }
        self.buf[4] = 0u8.wrapping_sub(sum);
        self.used
    }
}

/// Validates a DEN0135 v1.0 Transfer List header and checksum, returning `used_size`.
pub fn validate(buf: &[u8]) -> Result<usize, TransferListError> {
    if buf.len() < TRANSFER_LIST_HEADER_SIZE {
        return Err(TransferListError::BufferTooSmall);
    }
    let sig = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    if sig != TRANSFER_LIST_SIGNATURE {
        return Err(TransferListError::BadSignature);
    }
    let version = buf[5];
    if version != TRANSFER_LIST_VERSION {
        return Err(TransferListError::UnsupportedVersion);
    }
    let hdr_size = buf[6] as usize;
    let align_log2 = buf[7];
    if hdr_size != TRANSFER_LIST_HEADER_SIZE
        || !(TRANSFER_LIST_ALIGN_LOG2..16).contains(&align_log2)
    {
        return Err(TransferListError::MalformedLayout);
    }
    let used_size = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]) as usize;
    let total_size = u32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]) as usize;
    let flags = u32::from_le_bytes([buf[16], buf[17], buf[18], buf[19]]);

    if used_size < hdr_size || used_size > total_size || used_size > buf.len() {
        return Err(TransferListError::MalformedLayout);
    }
    if (flags & TRANSFER_LIST_FL_HAS_CHECKSUM) != 0 {
        let sum = buf[..used_size]
            .iter()
            .fold(0u8, |acc, &b| acc.wrapping_add(b));
        if sum != 0 {
            return Err(TransferListError::BadChecksum);
        }
    }
    Ok(used_size)
}

/// Validates `buf` and returns the payload slice of the first entry with `tag_id`.
pub fn find_entry(buf: &[u8], target_tag: u32) -> Result<Option<&[u8]>, TransferListError> {
    let used_size = validate(buf)?;
    let hdr_size = buf[6] as usize;

    // Transfer Entry headers always step on the 8-byte granule (DEN0135
    // TRANSFER_LIST_GRANULE); `buf[7]` only records the maximum data alignment.
    let mut off = hdr_size;
    while off < used_size {
        if off + TRANSFER_ENTRY_HEADER_SIZE > used_size {
            return Err(TransferListError::MalformedLayout);
        }
        let tag_and_hdr = u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]);
        let tag_id = tag_and_hdr & TL_TAG_ID_MASK;
        let entry_hdr_size = (tag_and_hdr >> 24) as usize;
        let data_size =
            u32::from_le_bytes([buf[off + 4], buf[off + 5], buf[off + 6], buf[off + 7]]) as usize;

        if entry_hdr_size < TRANSFER_ENTRY_HEADER_SIZE {
            return Err(TransferListError::MalformedLayout);
        }
        let data_start = off
            .checked_add(entry_hdr_size)
            .filter(|&v| v <= used_size)
            .ok_or(TransferListError::MalformedLayout)?;
        let data_end = data_start
            .checked_add(data_size)
            .filter(|&v| v <= used_size)
            .ok_or(TransferListError::MalformedLayout)?;

        if tag_id == target_tag {
            return Ok(Some(&buf[data_start..data_end]));
        }

        off = align_up(data_end, TRANSFER_LIST_ALIGNMENT)
            .ok_or(TransferListError::MalformedLayout)?;
    }

    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eventlog::{
        replay_pcr_sha256, sha256_digest, Tcg2EventLog, EV_POST_CODE, EV_S_CRTM_CONTENTS,
    };

    #[test]
    fn header_offsets_and_tpm_event_log_round_trip() {
        assert_eq!(DEN0135_AARCH64_X1, 0x0000_0001_4A0F_B10B);
        assert_eq!(TL_TAG_TPM_EVENT_LOG, 5);

        let mut ev_buf = [0u8; 256];
        let mut ev = Tcg2EventLog::new(&mut ev_buf).unwrap();
        let d0 = sha256_digest(b"bt0");
        let d1 = sha256_digest(b"payload");
        ev.append_sha256(0, EV_S_CRTM_CONTENTS, &d0, b"bt0")
            .unwrap();
        ev.append_sha256(0, EV_POST_CODE, &d1, b"payload").unwrap();
        let ev_bytes = ev.as_bytes();

        let mut tl_buf = [0xAAu8; 1024];
        let mut builder = TransferListBuilder::new(&mut tl_buf).unwrap();
        builder.add_tpm_event_log(0, ev_bytes).unwrap();
        let used = builder.finalize();

        // Check exact DEN0135 header byte layout.
        assert_eq!(&tl_buf[0..4], &0x4A0F_B10Bu32.to_le_bytes());
        assert_eq!(tl_buf[5], 2); // version
        assert_eq!(tl_buf[6], 24); // hdr_size
        assert_eq!(tl_buf[7], 3); // alignment = 2^3
        assert_eq!(
            u32::from_le_bytes(tl_buf[8..12].try_into().unwrap()) as usize,
            used
        );
        assert_eq!(u32::from_le_bytes(tl_buf[12..16].try_into().unwrap()), 1024);
        assert_eq!(
            u32::from_le_bytes(tl_buf[16..20].try_into().unwrap()),
            TRANSFER_LIST_FL_HAS_CHECKSUM
        );
        assert_eq!(
            tl_buf[..used].iter().fold(0u8, |a, &b| a.wrapping_add(b)),
            0
        );

        // Validate and recover the TCG2 event log entry.
        let found = find_entry(&tl_buf, TL_TAG_TPM_EVENT_LOG)
            .unwrap()
            .expect("TPM event log entry must exist");
        assert_eq!(&found[0..4], &0u32.to_le_bytes());
        assert_eq!(&found[4..], ev_bytes);
        assert!(replay_pcr_sha256(&found[4..], 0).is_ok());
        assert_eq!(find_entry(&tl_buf, TL_TAG_FDT), Ok(None));
    }

    #[test]
    fn reject_corrupt_signature_checksum_and_overflow() {
        let mut small = [0u8; 16];
        assert_eq!(
            TransferListBuilder::new(&mut small).err(),
            Some(TransferListError::BufferTooSmall)
        );

        let mut tl_buf = [0u8; 64];
        let mut builder = TransferListBuilder::new(&mut tl_buf).unwrap();
        assert_eq!(
            builder.add_entry(0x0100_0000, b"bad-tag"),
            Err(TransferListError::InvalidTag)
        );
        assert_eq!(
            builder.add_entry(TL_TAG_FDT, &[0u8; 40]),
            Err(TransferListError::BufferTooSmall)
        );
        builder.add_entry(TL_TAG_FDT, b"ok").unwrap();
        let used = builder.finalize();
        assert_eq!(validate(&tl_buf), Ok(used));

        // Corrupt checksum
        tl_buf[4] ^= 0xFF;
        assert_eq!(validate(&tl_buf), Err(TransferListError::BadChecksum));
        tl_buf[4] ^= 0xFF;

        // Corrupt version (withdrawn v1)
        tl_buf[5] = 1;
        assert_eq!(
            validate(&tl_buf),
            Err(TransferListError::UnsupportedVersion)
        );
        tl_buf[5] = TRANSFER_LIST_VERSION;

        // Invalid hdr_size and alignment < 3 (8 bytes)
        tl_buf[6] = 32;
        assert_eq!(validate(&tl_buf), Err(TransferListError::MalformedLayout));
        tl_buf[6] = TRANSFER_LIST_HEADER_SIZE as u8;

        tl_buf[7] = 2;
        assert_eq!(validate(&tl_buf), Err(TransferListError::MalformedLayout));
        tl_buf[7] = TRANSFER_LIST_ALIGN_LOG2;

        // Corrupt signature
        tl_buf[0] ^= 0x01;
        assert_eq!(validate(&tl_buf), Err(TransferListError::BadSignature));
    }

    #[test]
    fn find_entry_steps_by_8byte_granule_when_max_align_exceeds_8() {
        let mut tl_buf = [0u8; 256];
        let mut builder = TransferListBuilder::new(&mut tl_buf).unwrap();
        builder.add_entry(TL_TAG_EMPTY, b"pad").unwrap();
        builder.add_entry(TL_TAG_TPM_EVENT_LOG, b"evlog").unwrap();
        let used = builder.finalize();

        // Simulate a producer recording 4 KiB max data alignment (2^12) while
        // individual TE headers still step on 8-byte boundaries.
        tl_buf[7] = 12;
        tl_buf[4] = 0;
        let sum = tl_buf[..used]
            .iter()
            .fold(0u8, |acc, &b| acc.wrapping_add(b));
        tl_buf[4] = 0u8.wrapping_sub(sum);

        assert_eq!(
            find_entry(&tl_buf, TL_TAG_TPM_EVENT_LOG),
            Ok(Some(b"evlog".as_slice()))
        );
    }
}
