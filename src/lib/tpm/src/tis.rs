// SPDX-License-Identifier: GPL-2.0-only

//! TPM 2.0 MMIO TIS (TCG PC Client Platform TPM Profile) Locality 0 driver.

use core::ptr::{read_volatile, write_volatile};

pub const TIS_REG_ACCESS: usize = 0x0000;
pub const TIS_REG_STS: usize = 0x0018;
pub const TIS_REG_DATA_FIFO: usize = 0x0024;
pub const TIS_REG_DID_VID: usize = 0x0F00;

pub const ACCESS_VALID: u8 = 1 << 7;
pub const ACCESS_ACTIVE_LOCALITY: u8 = 1 << 5;
pub const ACCESS_REQUEST_USE: u8 = 1 << 1;

pub const STS_VALID: u32 = 1 << 7;
pub const STS_COMMAND_READY: u32 = 1 << 6;
pub const STS_GO: u32 = 1 << 5;
pub const STS_DATA_AVAIL: u32 = 1 << 4;
pub const STS_EXPECT: u32 = 1 << 3;

const TPM_ST_NO_SESSIONS: u16 = 0x8001;
const TPM_ST_SESSIONS: u16 = 0x8002;
const TPM_CC_STARTUP: u32 = 0x0000_0144;
const TPM_CC_PCR_READ: u32 = 0x0000_017E;
const TPM_CC_PCR_EXTEND: u32 = 0x0000_0182;
const TPM_SU_CLEAR: u16 = 0x0000;
const TPM_RS_PW: u32 = 0x4000_0009;
const TPM_ALG_SHA256: u16 = 0x000B;

pub const TPM_RC_SUCCESS: u32 = 0x0000_0000;
pub const TPM_RC_INITIALIZE: u32 = 0x0000_0100;

const DEFAULT_MAX_SPINS: usize = 5_000_000;
const MAX_PCR_INDEX: u32 = 24;
const TPM2_HEADER_LEN: usize = 10;

/// Hardware register transport for TPM 2.0 TIS Locality 0.
pub trait TisTransport {
    fn read8(&self, offset: usize) -> u8;
    fn write8(&self, offset: usize, val: u8);
    fn read32(&self, offset: usize) -> u32;
}

/// Memory-mapped TPM 2.0 TIS transport.
pub struct MmioTis {
    base: usize,
}

impl MmioTis {
    /// Creates an MMIO TIS transport for Locality 0 at `base`.
    ///
    /// # Safety
    /// `base` must point to a mapped TPM 2.0 TIS MMIO region of at least 4 KiB.
    pub const unsafe fn new(base: usize) -> Self {
        Self { base }
    }
}

impl TisTransport for MmioTis {
    #[inline]
    fn read8(&self, offset: usize) -> u8 {
        unsafe { read_volatile((self.base + offset) as *const u8) }
    }

    #[inline]
    fn write8(&self, offset: usize, val: u8) {
        unsafe { write_volatile((self.base + offset) as *mut u8, val) }
    }

    #[inline]
    fn read32(&self, offset: usize) -> u32 {
        unsafe { read_volatile((self.base + offset) as *const u32) }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TpmError {
    NotPresent,
    LocalityTimeout,
    CommandReadyTimeout,
    BurstCountTimeout,
    DataExpectError,
    DataAvailTimeout,
    MalformedResponse,
    BufferTooSmall { needed: usize },
    InvalidParameter,
    TpmRc(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupOutcome {
    Initialized,
    AlreadyInitialized,
}

pub struct Tpm2Tis<T: TisTransport> {
    transport: T,
    max_spins: usize,
}

impl<T: TisTransport> Tpm2Tis<T> {
    pub const fn new(transport: T) -> Self {
        Self {
            transport,
            max_spins: DEFAULT_MAX_SPINS,
        }
    }

    pub const fn with_max_spins(transport: T, max_spins: usize) -> Self {
        Self {
            transport,
            max_spins,
        }
    }

    /// Reads `TPM_DID_VID_0` and returns `(vendor_id, device_id)`.
    pub fn probe(&self) -> Result<(u16, u16), TpmError> {
        let did_vid = self.transport.read32(TIS_REG_DID_VID);
        if did_vid == 0 || did_vid == u32::MAX {
            return Err(TpmError::NotPresent);
        }
        let vid = (did_vid & 0xFFFF) as u16;
        let did = ((did_vid >> 16) & 0xFFFF) as u16;
        Ok((vid, did))
    }

    /// Claims Locality 0 for command submission.
    pub fn claim_locality0(&self) -> Result<(), TpmError> {
        let acc = self.transport.read8(TIS_REG_ACCESS);
        if acc == 0xFF {
            return Err(TpmError::NotPresent);
        }
        if (acc & (ACCESS_VALID | ACCESS_ACTIVE_LOCALITY))
            == (ACCESS_VALID | ACCESS_ACTIVE_LOCALITY)
        {
            return Ok(());
        }
        self.transport.write8(TIS_REG_ACCESS, ACCESS_REQUEST_USE);
        for _ in 0..self.max_spins {
            let cur = self.transport.read8(TIS_REG_ACCESS);
            if (cur & (ACCESS_VALID | ACCESS_ACTIVE_LOCALITY))
                == (ACCESS_VALID | ACCESS_ACTIVE_LOCALITY)
            {
                return Ok(());
            }
            core::hint::spin_loop();
        }
        Err(TpmError::LocalityTimeout)
    }

    /// Relinquishes Locality 0 (W1C on `ACCESS_ACTIVE_LOCALITY`).
    pub fn relinquish_locality0(&self) {
        self.transport
            .write8(TIS_REG_ACCESS, ACCESS_ACTIVE_LOCALITY);
    }

    fn wait_command_ready(&self) -> Result<(), TpmError> {
        if (self.transport.read32(TIS_REG_STS) & STS_COMMAND_READY) != 0 {
            return Ok(());
        }
        self.transport.write8(TIS_REG_STS, STS_COMMAND_READY as u8);
        for _ in 0..self.max_spins {
            if (self.transport.read32(TIS_REG_STS) & STS_COMMAND_READY) != 0 {
                return Ok(());
            }
            core::hint::spin_loop();
        }
        Err(TpmError::CommandReadyTimeout)
    }

    fn wait_burst_count(&self) -> Result<usize, TpmError> {
        for _ in 0..self.max_spins {
            let burst = ((self.transport.read32(TIS_REG_STS) >> 8) & 0xFFFF) as usize;
            if burst > 0 {
                return Ok(burst);
            }
            core::hint::spin_loop();
        }
        Err(TpmError::BurstCountTimeout)
    }

    fn wait_sts_valid(&self) -> Result<u32, TpmError> {
        for _ in 0..self.max_spins {
            let sts = self.transport.read32(TIS_REG_STS);
            if (sts & STS_VALID) != 0 {
                return Ok(sts);
            }
            core::hint::spin_loop();
        }
        Err(TpmError::DataAvailTimeout)
    }

    fn wait_data_avail(&self) -> Result<(), TpmError> {
        for _ in 0..self.max_spins {
            let sts = self.transport.read32(TIS_REG_STS);
            if (sts & (STS_VALID | STS_DATA_AVAIL)) == (STS_VALID | STS_DATA_AVAIL) {
                return Ok(());
            }
            core::hint::spin_loop();
        }
        Err(TpmError::DataAvailTimeout)
    }

    fn abort_to_ready(&self) {
        self.transport.write8(TIS_REG_STS, STS_COMMAND_READY as u8);
    }

    /// Submits a raw TPM 2.0 command frame and reads the full response into `resp`.
    pub fn submit(&self, cmd: &[u8], resp: &mut [u8]) -> Result<usize, TpmError> {
        if cmd.len() < TPM2_HEADER_LEN || resp.len() < TPM2_HEADER_LEN {
            return Err(TpmError::InvalidParameter);
        }

        self.claim_locality0()?;
        self.wait_command_ready()?;

        // Stream command bytes honoring burstCount and checking STS_EXPECT.
        let mut idx = 0usize;
        while idx < cmd.len() {
            let burst = match self.wait_burst_count() {
                Ok(b) => b,
                Err(e) => {
                    self.abort_to_ready();
                    return Err(e);
                }
            };
            let chunk = burst.min(cmd.len() - idx);
            for _ in 0..chunk {
                self.transport.write8(TIS_REG_DATA_FIFO, cmd[idx]);
                idx += 1;
            }
            if idx < cmd.len() {
                let sts = self
                    .wait_sts_valid()
                    .inspect_err(|_| self.abort_to_ready())?;
                if (sts & STS_EXPECT) == 0 {
                    self.abort_to_ready();
                    return Err(TpmError::DataExpectError);
                }
            }
        }

        // After the final command byte, the TPM must deassert STS_EXPECT.
        let final_sts = self
            .wait_sts_valid()
            .inspect_err(|_| self.abort_to_ready())?;
        if (final_sts & STS_EXPECT) != 0 {
            self.abort_to_ready();
            return Err(TpmError::DataExpectError);
        }

        self.transport.write8(TIS_REG_STS, STS_GO as u8);
        self.wait_data_avail()
            .inspect_err(|_| self.abort_to_ready())?;

        // Read the 10-byte TPM2_RESPONSE_HEADER.
        for byte in resp.iter_mut().take(TPM2_HEADER_LEN) {
            self.wait_data_avail()
                .inspect_err(|_| self.abort_to_ready())?;
            *byte = self.transport.read8(TIS_REG_DATA_FIFO);
        }

        let total = u32::from_be_bytes([resp[2], resp[3], resp[4], resp[5]]) as usize;
        if total < TPM2_HEADER_LEN {
            self.abort_to_ready();
            return Err(TpmError::MalformedResponse);
        }
        if total > resp.len() {
            self.abort_to_ready();
            return Err(TpmError::BufferTooSmall { needed: total });
        }

        for byte in resp.iter_mut().take(total).skip(TPM2_HEADER_LEN) {
            self.wait_data_avail()
                .inspect_err(|_| self.abort_to_ready())?;
            *byte = self.transport.read8(TIS_REG_DATA_FIFO);
        }

        self.abort_to_ready();
        Ok(total)
    }

    /// Sends `TPM2_Startup(TPM_SU_CLEAR)`.
    pub fn startup_clear(&self) -> Result<StartupOutcome, TpmError> {
        let mut cmd = [0u8; 12];
        cmd[0..2].copy_from_slice(&TPM_ST_NO_SESSIONS.to_be_bytes());
        cmd[2..6].copy_from_slice(&12u32.to_be_bytes());
        cmd[6..10].copy_from_slice(&TPM_CC_STARTUP.to_be_bytes());
        cmd[10..12].copy_from_slice(&TPM_SU_CLEAR.to_be_bytes());

        let mut resp = [0u8; 32];
        let len = self.submit(&cmd, &mut resp)?;
        if len < TPM2_HEADER_LEN {
            return Err(TpmError::MalformedResponse);
        }
        let rc = u32::from_be_bytes([resp[6], resp[7], resp[8], resp[9]]);
        match rc {
            TPM_RC_SUCCESS => Ok(StartupOutcome::Initialized),
            TPM_RC_INITIALIZE => Ok(StartupOutcome::AlreadyInitialized),
            other => Err(TpmError::TpmRc(other)),
        }
    }

    /// Sends `TPM2_PCR_Extend` for a single SHA-256 digest on `pcr_idx`.
    pub fn pcr_extend_sha256(&self, pcr_idx: u32, digest: &[u8; 32]) -> Result<(), TpmError> {
        if pcr_idx >= MAX_PCR_INDEX {
            return Err(TpmError::InvalidParameter);
        }

        let mut cmd = [0u8; 65];
        cmd[0..2].copy_from_slice(&TPM_ST_SESSIONS.to_be_bytes());
        cmd[2..6].copy_from_slice(&65u32.to_be_bytes());
        cmd[6..10].copy_from_slice(&TPM_CC_PCR_EXTEND.to_be_bytes());
        cmd[10..14].copy_from_slice(&pcr_idx.to_be_bytes());
        cmd[14..18].copy_from_slice(&9u32.to_be_bytes()); // authorizationSize
        cmd[18..22].copy_from_slice(&TPM_RS_PW.to_be_bytes());
        cmd[22..24].copy_from_slice(&0u16.to_be_bytes()); // nonce
        cmd[24] = 0x00; // sessionAttributes = 0 for TPM_RS_PW
        cmd[25..27].copy_from_slice(&0u16.to_be_bytes()); // hmac
        cmd[27..31].copy_from_slice(&1u32.to_be_bytes()); // digests.count = 1
        cmd[31..33].copy_from_slice(&TPM_ALG_SHA256.to_be_bytes());
        cmd[33..65].copy_from_slice(digest);

        let mut resp = [0u8; 64];
        let len = self.submit(&cmd, &mut resp)?;
        if len < TPM2_HEADER_LEN {
            return Err(TpmError::MalformedResponse);
        }
        let rc = u32::from_be_bytes([resp[6], resp[7], resp[8], resp[9]]);
        if rc != TPM_RC_SUCCESS {
            return Err(TpmError::TpmRc(rc));
        }
        Ok(())
    }

    /// Reads the current SHA-256 PCR value for `pcr_idx` via `TPM2_PCR_Read`.
    pub fn pcr_read_sha256(&self, pcr_idx: u32) -> Result<[u8; 32], TpmError> {
        if pcr_idx >= MAX_PCR_INDEX {
            return Err(TpmError::InvalidParameter);
        }

        let mut cmd = [0u8; 20];
        cmd[0..2].copy_from_slice(&TPM_ST_NO_SESSIONS.to_be_bytes());
        cmd[2..6].copy_from_slice(&20u32.to_be_bytes());
        cmd[6..10].copy_from_slice(&TPM_CC_PCR_READ.to_be_bytes());
        cmd[10..14].copy_from_slice(&1u32.to_be_bytes()); // pcrSelectionIn.count = 1
        cmd[14..16].copy_from_slice(&TPM_ALG_SHA256.to_be_bytes());
        cmd[16] = 3; // sizeofSelect = 3
        cmd[17 + (pcr_idx / 8) as usize] = 1u8 << (pcr_idx % 8);

        let mut resp = [0u8; 128];
        let len = self.submit(&cmd, &mut resp)?;
        if len < 18 {
            return Err(TpmError::MalformedResponse);
        }
        let rc = u32::from_be_bytes([resp[6], resp[7], resp[8], resp[9]]);
        if rc != TPM_RC_SUCCESS {
            return Err(TpmError::TpmRc(rc));
        }

        // Skip pcrUpdateCounter (4B @ +10) and walk TPML_PCR_SELECTION (@ +14).
        let sel_count = u32::from_be_bytes([resp[14], resp[15], resp[16], resp[17]]) as usize;
        let mut off = 18usize;
        for _ in 0..sel_count {
            if off + 3 > len {
                return Err(TpmError::MalformedResponse);
            }
            let sizeof_select = resp[off + 2] as usize;
            off = off
                .checked_add(3 + sizeof_select)
                .filter(|&end| end <= len)
                .ok_or(TpmError::MalformedResponse)?;
        }

        // Parse TPML_DIGEST: count (4B) + TPM2B_DIGEST (2B size + 32B digest).
        if off + 6 > len {
            return Err(TpmError::MalformedResponse);
        }
        let digest_count =
            u32::from_be_bytes([resp[off], resp[off + 1], resp[off + 2], resp[off + 3]]);
        if digest_count < 1 {
            return Err(TpmError::MalformedResponse);
        }
        let digest_size = u16::from_be_bytes([resp[off + 4], resp[off + 5]]) as usize;
        if digest_size != 32 || off + 6 + 32 > len {
            return Err(TpmError::MalformedResponse);
        }

        let mut out = [0u8; 32];
        out.copy_from_slice(&resp[off + 6..off + 38]);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::VecDeque;

    struct MockTisState {
        did_vid: u32,
        access: u8,
        sts: u32,
        deny_locality: bool,
        deny_ready: bool,
        zero_burst: bool,
        drop_expect_early: bool,
        keep_expect_after_last: bool,
        deny_data_avail: bool,
        tx_buf: Vec<u8>,
        last_tx: Vec<u8>,
        rx_queue: VecDeque<u8>,
        next_response: Vec<u8>,
        relinquished: bool,
    }

    impl MockTisState {
        fn new(next_response: Vec<u8>) -> Self {
            Self {
                did_vid: 0x0001_1014,
                access: ACCESS_VALID,
                sts: STS_VALID | (64 << 8),
                deny_locality: false,
                deny_ready: false,
                zero_burst: false,
                drop_expect_early: false,
                keep_expect_after_last: false,
                deny_data_avail: false,
                tx_buf: Vec::new(),
                last_tx: Vec::new(),
                rx_queue: VecDeque::new(),
                next_response,
                relinquished: false,
            }
        }
    }

    struct MockTis(RefCell<MockTisState>);

    impl MockTis {
        fn new(resp: Vec<u8>) -> Self {
            Self(RefCell::new(MockTisState::new(resp)))
        }
    }

    impl TisTransport for MockTis {
        fn read8(&self, offset: usize) -> u8 {
            let mut st = self.0.borrow_mut();
            match offset {
                TIS_REG_ACCESS => st.access,
                TIS_REG_DATA_FIFO => {
                    let b = st.rx_queue.pop_front().unwrap_or(0);
                    if st.rx_queue.is_empty() {
                        st.sts &= !STS_DATA_AVAIL;
                    }
                    b
                }
                _ => 0,
            }
        }

        fn write8(&self, offset: usize, val: u8) {
            let mut st = self.0.borrow_mut();
            match offset {
                TIS_REG_ACCESS => {
                    if (val & ACCESS_REQUEST_USE) != 0 && !st.deny_locality {
                        st.access = ACCESS_VALID | ACCESS_ACTIVE_LOCALITY;
                    }
                    if (val & ACCESS_ACTIVE_LOCALITY) != 0 {
                        st.access = ACCESS_VALID;
                        st.relinquished = true;
                    }
                }
                TIS_REG_STS => {
                    if (val as u32 & STS_COMMAND_READY) != 0 {
                        st.tx_buf.clear();
                        st.rx_queue.clear();
                        if !st.deny_ready {
                            st.sts = STS_VALID | STS_COMMAND_READY | (64 << 8);
                        }
                    }
                    if (val as u32 & STS_GO) != 0 && !st.deny_data_avail {
                        st.last_tx = st.tx_buf.clone();
                        st.rx_queue = st.next_response.iter().copied().collect();
                        st.sts = STS_VALID | STS_DATA_AVAIL | (64 << 8);
                    }
                }
                TIS_REG_DATA_FIFO => {
                    st.tx_buf.push(val);
                    let expected_len = if st.tx_buf.len() >= 6 {
                        u32::from_be_bytes([st.tx_buf[2], st.tx_buf[3], st.tx_buf[4], st.tx_buf[5]])
                            as usize
                    } else {
                        usize::MAX
                    };
                    let expect_more = if st.drop_expect_early {
                        false
                    } else if st.tx_buf.len() >= expected_len {
                        st.keep_expect_after_last
                    } else {
                        true
                    };
                    let burst = if st.zero_burst { 0 } else { 4 };
                    st.sts = STS_VALID | (burst << 8) | if expect_more { STS_EXPECT } else { 0 };
                }
                _ => {}
            }
        }

        fn read32(&self, offset: usize) -> u32 {
            let st = self.0.borrow();
            match offset {
                TIS_REG_DID_VID => st.did_vid,
                TIS_REG_STS => {
                    if st.zero_burst {
                        st.sts & !(0xFFFF << 8)
                    } else {
                        st.sts
                    }
                }
                _ => 0,
            }
        }
    }

    fn tpm_header_resp(rc: u32) -> Vec<u8> {
        let mut r = Vec::with_capacity(10);
        r.extend_from_slice(&TPM_ST_NO_SESSIONS.to_be_bytes());
        r.extend_from_slice(&10u32.to_be_bytes());
        r.extend_from_slice(&rc.to_be_bytes());
        r
    }

    #[test]
    fn probe_valid_and_missing() {
        let mock = MockTis::new(Vec::new());
        let tpm = Tpm2Tis::with_max_spins(mock, 16);
        assert_eq!(tpm.probe(), Ok((0x1014, 0x0001)));

        tpm.transport.0.borrow_mut().did_vid = u32::MAX;
        assert_eq!(tpm.probe(), Err(TpmError::NotPresent));

        tpm.transport.0.borrow_mut().did_vid = 0;
        assert_eq!(tpm.probe(), Err(TpmError::NotPresent));
    }

    #[test]
    fn startup_clear_success_already_init_and_error() {
        let tpm = Tpm2Tis::with_max_spins(MockTis::new(tpm_header_resp(TPM_RC_SUCCESS)), 32);
        assert_eq!(tpm.startup_clear(), Ok(StartupOutcome::Initialized));

        tpm.transport.0.borrow_mut().next_response = tpm_header_resp(TPM_RC_INITIALIZE);
        assert_eq!(tpm.startup_clear(), Ok(StartupOutcome::AlreadyInitialized));

        tpm.transport.0.borrow_mut().next_response = tpm_header_resp(0x0000_0101);
        assert_eq!(tpm.startup_clear(), Err(TpmError::TpmRc(0x0101)));

        tpm.relinquish_locality0();
        assert!(tpm.transport.0.borrow().relinquished);
    }

    #[test]
    fn pcr_extend_and_read_round_trip() {
        let digest = [0xA5u8; 32];
        let tpm = Tpm2Tis::with_max_spins(MockTis::new(tpm_header_resp(TPM_RC_SUCCESS)), 64);
        assert_eq!(tpm.pcr_extend_sha256(0, &digest), Ok(()));
        {
            let st = tpm.transport.0.borrow();
            assert_eq!(st.last_tx.len(), 65);
            assert_eq!(&st.last_tx[18..22], &TPM_RS_PW.to_be_bytes());
            assert_eq!(st.last_tx[24], 0x00);
            assert_eq!(&st.last_tx[33..65], &digest);
        }
        assert_eq!(
            tpm.pcr_extend_sha256(24, &digest),
            Err(TpmError::InvalidParameter)
        );

        // Build valid TPM2_PCR_Read response with sizeofSelect = 3.
        let mut resp = Vec::new();
        resp.extend_from_slice(&TPM_ST_NO_SESSIONS.to_be_bytes());
        resp.extend_from_slice(&62u32.to_be_bytes());
        resp.extend_from_slice(&TPM_RC_SUCCESS.to_be_bytes());
        resp.extend_from_slice(&1u32.to_be_bytes()); // pcrUpdateCounter
        resp.extend_from_slice(&1u32.to_be_bytes()); // sel count
        resp.extend_from_slice(&TPM_ALG_SHA256.to_be_bytes());
        resp.push(3);
        resp.extend_from_slice(&[0x01, 0x00, 0x00]);
        resp.extend_from_slice(&1u32.to_be_bytes()); // digest count
        resp.extend_from_slice(&32u16.to_be_bytes());
        resp.extend_from_slice(&digest);

        tpm.transport.0.borrow_mut().next_response = resp;
        assert_eq!(tpm.pcr_read_sha256(0), Ok(digest));
    }

    #[test]
    fn tis_timeout_and_error_paths() {
        // Locality timeout
        let mock = MockTis::new(tpm_header_resp(TPM_RC_SUCCESS));
        mock.0.borrow_mut().deny_locality = true;
        let tpm = Tpm2Tis::with_max_spins(mock, 8);
        assert_eq!(tpm.startup_clear(), Err(TpmError::LocalityTimeout));

        // commandReady timeout
        let mock = MockTis::new(tpm_header_resp(TPM_RC_SUCCESS));
        mock.0.borrow_mut().deny_ready = true;
        let tpm = Tpm2Tis::with_max_spins(mock, 8);
        assert_eq!(tpm.startup_clear(), Err(TpmError::CommandReadyTimeout));

        // burstCount timeout
        let mock = MockTis::new(tpm_header_resp(TPM_RC_SUCCESS));
        mock.0.borrow_mut().zero_burst = true;
        let tpm = Tpm2Tis::with_max_spins(mock, 8);
        assert_eq!(tpm.startup_clear(), Err(TpmError::BurstCountTimeout));

        // STS_EXPECT still asserted after final byte
        let mock = MockTis::new(tpm_header_resp(TPM_RC_SUCCESS));
        mock.0.borrow_mut().keep_expect_after_last = true;
        let tpm = Tpm2Tis::with_max_spins(mock, 8);
        assert_eq!(tpm.startup_clear(), Err(TpmError::DataExpectError));

        // dataAvail timeout
        let mock = MockTis::new(tpm_header_resp(TPM_RC_SUCCESS));
        mock.0.borrow_mut().deny_data_avail = true;
        let tpm = Tpm2Tis::with_max_spins(mock, 8);
        assert_eq!(tpm.startup_clear(), Err(TpmError::DataAvailTimeout));

        // BufferTooSmall when TPM reports a larger response than caller buffer
        let mut oversized = Vec::new();
        oversized.extend_from_slice(&TPM_ST_NO_SESSIONS.to_be_bytes());
        oversized.extend_from_slice(&200u32.to_be_bytes());
        oversized.extend_from_slice(&TPM_RC_SUCCESS.to_be_bytes());
        let tpm = Tpm2Tis::with_max_spins(MockTis::new(oversized), 16);
        let cmd = [0x80, 0x01, 0, 0, 0, 12, 0, 0, 0x01, 0x44, 0, 0];
        let mut small = [0u8; 32];
        assert_eq!(
            tpm.submit(&cmd, &mut small),
            Err(TpmError::BufferTooSmall { needed: 200 })
        );
    }
}
