// SPDX-License-Identifier: GPL-2.0-only

//! TCG PC Client Platform Firmware Profile (PFP) Crypto-Agile Event Log
//! builder and SHA-256 PCR replay verifier.

use sha2::{Digest, Sha256};

pub const EV_POST_CODE: u32 = 0x0000_0001;
pub const EV_NO_ACTION: u32 = 0x0000_0003;
pub const EV_S_CRTM_CONTENTS: u32 = 0x0000_0007;
pub const EV_S_CRTM_VERSION: u32 = 0x0000_0008;

pub const TPM_ALG_SHA256: u16 = 0x000B;
pub const SHA256_DIGEST_SIZE: usize = 32;

/// Length of the initial `TCG_PCClientPCREvent` wrapping `TCG_EfiSpecIDEventStruct`
/// for a single SHA-256 algorithm entry with zero vendor info.
pub const SPEC_ID_EVENT03_LEN: usize = 65;

const SPEC_ID_SIGNATURE: &[u8; 16] = b"Spec ID Event03\0";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventLogError {
    BufferTooSmall,
    MalformedHeader,
    MalformedEvent,
}

/// Streaming SHA-256 hasher wrapper for `no_std` callers (for example, hashing
/// flash starting at physical address `0` without forming a null slice).
pub struct Sha256Hasher {
    inner: Sha256,
}

impl Sha256Hasher {
    pub fn new() -> Self {
        Self {
            inner: Sha256::new(),
        }
    }

    pub fn update(&mut self, data: &[u8]) {
        self.inner.update(data);
    }

    pub fn finalize(self) -> [u8; SHA256_DIGEST_SIZE] {
        let result = self.inner.finalize();
        let mut out = [0u8; SHA256_DIGEST_SIZE];
        out.copy_from_slice(&result);
        out
    }
}

impl Default for Sha256Hasher {
    fn default() -> Self {
        Self::new()
    }
}

/// Computes the SHA-256 digest of `data`.
pub fn sha256_digest(data: &[u8]) -> [u8; SHA256_DIGEST_SIZE] {
    let mut hasher = Sha256Hasher::new();
    hasher.update(data);
    hasher.finalize()
}

/// Bounds-checked builder for a TCG2 Crypto-Agile Event Log (SHA-256 bank).
pub struct Tcg2EventLog<'a> {
    buf: &'a mut [u8],
    cursor: usize,
}

impl<'a> Tcg2EventLog<'a> {
    /// Initializes `buf` with a TCG PC Client PFP `Spec ID Event03` header.
    pub fn new(buf: &'a mut [u8]) -> Result<Self, EventLogError> {
        if buf.len() < SPEC_ID_EVENT03_LEN {
            return Err(EventLogError::BufferTooSmall);
        }

        buf[..SPEC_ID_EVENT03_LEN].fill(0);
        // TCG_PCClientPCREvent header (32 bytes)
        buf[0..4].copy_from_slice(&0u32.to_le_bytes()); // PCRIndex = 0
        buf[4..8].copy_from_slice(&EV_NO_ACTION.to_le_bytes()); // EventType
                                                                // 8..28: 20-byte legacy SHA-1 digest (zeroed)
        buf[28..32].copy_from_slice(&33u32.to_le_bytes()); // EventSize = 33

        // TCG_EfiSpecIDEventStruct (33 bytes)
        buf[32..48].copy_from_slice(SPEC_ID_SIGNATURE);
        buf[48..52].copy_from_slice(&0u32.to_le_bytes()); // platformClass = 0 (Client)
        buf[52] = 0; // specVersionMinor = 0
        buf[53] = 2; // specVersionMajor = 2
        buf[54] = 0; // specErrata = 0
        buf[55] = 2; // uintnSize = 2 (UINT64)
        buf[56..60].copy_from_slice(&1u32.to_le_bytes()); // numberOfAlgorithms = 1
        buf[60..62].copy_from_slice(&TPM_ALG_SHA256.to_le_bytes());
        buf[62..64].copy_from_slice(&(SHA256_DIGEST_SIZE as u16).to_le_bytes());
        buf[64] = 0; // vendorInfoSize = 0

        Ok(Self {
            buf,
            cursor: SPEC_ID_EVENT03_LEN,
        })
    }

    /// Appends a single-digest SHA-256 `TCG_PCR_EVENT2` entry.
    pub fn append_sha256(
        &mut self,
        pcr_index: u32,
        event_type: u32,
        digest: &[u8; SHA256_DIGEST_SIZE],
        event_data: &[u8],
    ) -> Result<(), EventLogError> {
        let event_data_len_u32 =
            u32::try_from(event_data.len()).map_err(|_| EventLogError::BufferTooSmall)?;
        let entry_len = 50usize
            .checked_add(event_data.len())
            .ok_or(EventLogError::BufferTooSmall)?;
        let end = self
            .cursor
            .checked_add(entry_len)
            .ok_or(EventLogError::BufferTooSmall)?;
        if end > self.buf.len() {
            return Err(EventLogError::BufferTooSmall);
        }

        let c = self.cursor;
        self.buf[c..c + 4].copy_from_slice(&pcr_index.to_le_bytes());
        self.buf[c + 4..c + 8].copy_from_slice(&event_type.to_le_bytes());
        self.buf[c + 8..c + 12].copy_from_slice(&1u32.to_le_bytes()); // Digests.count = 1
        self.buf[c + 12..c + 14].copy_from_slice(&TPM_ALG_SHA256.to_le_bytes());
        self.buf[c + 14..c + 46].copy_from_slice(digest);
        self.buf[c + 46..c + 50].copy_from_slice(&event_data_len_u32.to_le_bytes());
        self.buf[c + 50..end].copy_from_slice(event_data);

        self.cursor = end;
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.cursor
    }

    pub fn is_empty(&self) -> bool {
        self.cursor == 0
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.cursor]
    }
}

/// Validates a TCG2 Crypto-Agile Event Log header and replays all SHA-256
/// events targeting `target_pcr` (skipping `EV_NO_ACTION`).
pub fn replay_pcr_sha256(
    event_log: &[u8],
    target_pcr: u32,
) -> Result<[u8; SHA256_DIGEST_SIZE], EventLogError> {
    if event_log.len() < 32 {
        return Err(EventLogError::MalformedHeader);
    }
    let event_type = u32::from_le_bytes([event_log[4], event_log[5], event_log[6], event_log[7]]);
    let spec_size =
        u32::from_le_bytes([event_log[28], event_log[29], event_log[30], event_log[31]]) as usize;
    let header_end = 32usize
        .checked_add(spec_size)
        .filter(|&e| e <= event_log.len() && spec_size >= 24)
        .ok_or(EventLogError::MalformedHeader)?;
    if event_type != EV_NO_ACTION || &event_log[32..48] != SPEC_ID_SIGNATURE {
        return Err(EventLogError::MalformedHeader);
    }
    let minor = event_log[52];
    let major = event_log[53];
    if major != 2 || minor != 0 {
        return Err(EventLogError::MalformedHeader);
    }

    let mut pcr = [0u8; SHA256_DIGEST_SIZE];
    let mut off = header_end;
    while off < event_log.len() {
        if off + 12 > event_log.len() {
            return Err(EventLogError::MalformedEvent);
        }
        let pcr_idx = u32::from_le_bytes([
            event_log[off],
            event_log[off + 1],
            event_log[off + 2],
            event_log[off + 3],
        ]);
        let ev_type = u32::from_le_bytes([
            event_log[off + 4],
            event_log[off + 5],
            event_log[off + 6],
            event_log[off + 7],
        ]);
        let digest_count = u32::from_le_bytes([
            event_log[off + 8],
            event_log[off + 9],
            event_log[off + 10],
            event_log[off + 11],
        ]) as usize;
        off += 12;

        for _ in 0..digest_count {
            if off + 2 > event_log.len() {
                return Err(EventLogError::MalformedEvent);
            }
            let alg_id = u16::from_le_bytes([event_log[off], event_log[off + 1]]);
            off += 2;
            let dsize = match alg_id {
                0x0004 => 20, // SHA-1
                0x000B => 32, // SHA-256
                0x000C => 48, // SHA-384
                0x000D => 64, // SHA-512
                _ => return Err(EventLogError::MalformedEvent),
            };
            if off + dsize > event_log.len() {
                return Err(EventLogError::MalformedEvent);
            }
            if pcr_idx == target_pcr && ev_type != EV_NO_ACTION && alg_id == TPM_ALG_SHA256 {
                let mut h = Sha256::new();
                h.update(pcr);
                h.update(&event_log[off..off + 32]);
                pcr.copy_from_slice(&h.finalize());
            }
            off += dsize;
        }

        if off + 4 > event_log.len() {
            return Err(EventLogError::MalformedEvent);
        }
        let data_len = u32::from_le_bytes([
            event_log[off],
            event_log[off + 1],
            event_log[off + 2],
            event_log[off + 3],
        ]) as usize;
        off = off
            .checked_add(4)
            .and_then(|v| v.checked_add(data_len))
            .filter(|&end| end <= event_log.len())
            .ok_or(EventLogError::MalformedEvent)?;
    }

    Ok(pcr)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_id_header_and_pcr_replay() {
        let mut buf = [0u8; 256];
        let mut log = Tcg2EventLog::new(&mut buf).unwrap();
        let d1 = sha256_digest(b"stage1-bt0");
        let d2 = sha256_digest(b"stage2-payload");

        log.append_sha256(0, EV_S_CRTM_CONTENTS, &d1, b"oreboot bt0")
            .unwrap();
        log.append_sha256(0, EV_POST_CODE, &d2, b"payload").unwrap();

        let raw = log.as_bytes();
        // Verify TCG_EfiSpecIDEventStruct minor/major/errata/uintnSize order.
        assert_eq!(&raw[32..48], b"Spec ID Event03\0");
        assert_eq!(&raw[52..56], &[0, 2, 0, 2]);

        // Replaying PCR 0 must equal SHA256(SHA256(0^32 || d1) || d2).
        let mut expected = [0u8; 32];
        let mut h = Sha256::new();
        h.update(expected);
        h.update(d1);
        expected.copy_from_slice(&h.finalize());
        let mut h2 = Sha256::new();
        h2.update(expected);
        h2.update(d2);
        expected.copy_from_slice(&h2.finalize());

        assert_eq!(replay_pcr_sha256(raw, 0), Ok(expected));
        assert_eq!(replay_pcr_sha256(raw, 1), Ok([0u8; 32]));
    }

    #[test]
    fn reject_small_buffer_and_corrupt_version() {
        let mut tiny = [0u8; SPEC_ID_EVENT03_LEN - 1];
        assert_eq!(
            Tcg2EventLog::new(&mut tiny).err(),
            Some(EventLogError::BufferTooSmall)
        );

        let mut exact = [0u8; SPEC_ID_EVENT03_LEN + 10];
        let mut log = Tcg2EventLog::new(&mut exact).unwrap();
        assert_eq!(
            log.append_sha256(0, EV_POST_CODE, &[0u8; 32], b"too-big"),
            Err(EventLogError::BufferTooSmall)
        );
        // Failed append must leave cursor unchanged.
        assert_eq!(log.len(), SPEC_ID_EVENT03_LEN);

        // Swapped minor/major (0.2 instead of 2.0) must be rejected.
        let mut bad = [0u8; SPEC_ID_EVENT03_LEN];
        let _ = Tcg2EventLog::new(&mut bad).unwrap();
        bad[52] = 2;
        bad[53] = 0;
        assert_eq!(
            replay_pcr_sha256(&bad, 0),
            Err(EventLogError::MalformedHeader)
        );
    }
}
