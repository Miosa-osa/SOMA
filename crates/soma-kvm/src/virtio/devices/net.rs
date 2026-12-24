//! virtio-net (device id 1): one receive queue, one transmit queue, and a
//! preopened frame backend behind a host-controlled link gate.
//!
//! Legacy contracts (V1 to V6) offer `VIRTIO_NET_F_MAC` only, so every header
//! is the plain 12-byte `virtio_net_hdr_v1` with all fields zero. Contract V7
//! enables checksum, TCP segmentation offload (`HOST_TSO4`/`HOST_TSO6`,
//! `GUEST_TSO4`/`GUEST_TSO6`), mergeable receive buffers (`MRG_RXBUF`), and
//! 1024-entry rings while preserving the 12-byte header layout. The link
//! starts down and is raised only by the host after network repair; while
//! down, transmit frames are dropped and nothing is read from the backend.

mod attachment;
#[cfg(test)]
#[path = "net/attachment_tests.rs"]
mod attachment_tests;
pub mod backend;
pub mod frame;
pub mod offload;
pub mod rx;
pub mod state;
mod tx;

use crate::virtio::device::{
    ActivateError, ConfigAccessError, DeviceStateError, VIRTIO_F_VERSION_1, VirtioDevice,
};
use crate::virtio::queue::chain::ChainLimits;
use backend::NetBackend;
pub use offload::{
    MAX_GSO_FRAME_LEN, NET_OFFLOAD_FEATURES, NET_OFFLOAD_QUEUE_MAX, NetOffloads, VIRTIO_NET_F_CSUM,
    VIRTIO_NET_F_GUEST_CSUM, VIRTIO_NET_F_GUEST_TSO4, VIRTIO_NET_F_GUEST_TSO6,
    VIRTIO_NET_F_HOST_TSO4, VIRTIO_NET_F_HOST_TSO6, VIRTIO_NET_F_MRG_RXBUF,
    VIRTIO_NET_HDR_F_DATA_VALID, VIRTIO_NET_HDR_F_NEEDS_CSUM, VIRTIO_NET_HDR_GSO_NONE,
    VIRTIO_NET_HDR_GSO_TCPV4, VIRTIO_NET_HDR_GSO_TCPV6, VirtioNetHdr,
};

/// Virtio device identifier for a network device.
pub const VIRTIO_NET_DEVICE_ID: u32 = 1;
/// Feature: the configuration space carries a MAC address.
pub const VIRTIO_NET_F_MAC: u64 = 1 << 5;
/// Exact feature allowlist for legacy (no-offload) contracts V1 to V6.
pub const NET_FEATURES: u64 = VIRTIO_F_VERSION_1 | VIRTIO_NET_F_MAC;
/// Receive queue index.
pub const NET_RX_QUEUE: u16 = 0;
/// Transmit queue index.
pub const NET_TX_QUEUE: u16 = 1;
/// Queue count and maximum sizes for legacy contracts V1 to V6.
pub const NET_QUEUE_MAX: [u16; 2] = [256, 256];
/// Configuration space: `mac[6]` then `status` (unused without `F_STATUS`).
pub const NET_CONFIG_LEN: usize = 8;
/// Largest receive chain accepted in legacy mode; Linux posts page-sized buffers.
pub const MAX_RX_CHAIN_BYTES: u64 = 1 << 16;

/// Saturating counters; never frame bytes.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct NetCounters {
    pub tx_ok: u32,
    pub tx_dropped: u32,
    pub rx_ok: u32,
    pub rx_dropped: u32,
}

/// The network device model.
pub struct NetDevice {
    backend: Box<dyn NetBackend + Send>,
    offloads: NetOffloads,
    negotiated_features: u64,
    mac: [u8; 6],
    link_up: bool,
    activated: bool,
    counters: NetCounters,
    /// Reusable transmit bounce buffer; grows up to the negotiated frame ceiling so steady-state
    /// TX incurs zero heap allocations.
    tx_scratch: Vec<u8>,
    /// Reusable receive bounce buffer; sized once to hold the largest receivable packet plus one
    /// overflow-detection byte so steady-state RX incurs zero heap allocations or stack bloat.
    rx_scratch: Vec<u8>,
    /// Length of a validated frame already in `rx_scratch` that the receive ring could not yet
    /// hold; it is delivered before anything else is read from the backend.
    rx_held: Option<usize>,
}

impl NetDevice {
    /// Binds a backend with the Generation's placeholder MAC and legacy features; link down.
    #[must_use]
    pub fn new(backend: Box<dyn NetBackend + Send>, mac: [u8; 6]) -> Self {
        Self::with_offloads(backend, mac, NetOffloads::Disabled)
    }

    /// Binds a backend with the chosen offload profile and placeholder MAC; link down.
    #[must_use]
    pub fn with_offloads(
        backend: Box<dyn NetBackend + Send>,
        mac: [u8; 6],
        offloads: NetOffloads,
    ) -> Self {
        Self {
            backend,
            offloads,
            negotiated_features: 0,
            mac,
            link_up: false,
            activated: false,
            counters: NetCounters::default(),
            tx_scratch: Vec::new(),
            rx_scratch: Vec::new(),
            rx_held: None,
        }
    }

    /// Installs the effective MAC; the caller signals the config change.
    pub const fn set_mac(&mut self, mac: [u8; 6]) {
        self.mac = mac;
    }

    #[must_use]
    pub const fn mac(&self) -> [u8; 6] {
        self.mac
    }

    /// The offload profile this device advertises.
    #[must_use]
    pub const fn offloads(&self) -> NetOffloads {
        self.offloads
    }

    /// Features accepted by the guest driver at activation.
    #[must_use]
    pub const fn negotiated_features(&self) -> u64 {
        self.negotiated_features
    }

    /// Raises or lowers the host-side link gate.
    ///
    /// Lowering it discards a frame held for a short receive ring, so nothing read before the
    /// gate closed is delivered after it reopens; the frame is counted in `rx_dropped`.
    pub const fn set_link(&mut self, up: bool) {
        self.link_up = up;
        if !up {
            self.drop_held_rx();
        }
    }

    /// Discards the held frame, counting it: it left the backend and never reaches the guest.
    const fn drop_held_rx(&mut self) {
        if self.rx_held.take().is_some() {
            self.count_rx_dropped();
        }
    }

    #[must_use]
    pub const fn link_up(&self) -> bool {
        self.link_up
    }

    /// The host descriptor the device thread must watch to notice inbound frames.
    #[cfg(unix)]
    #[must_use]
    pub fn backend_fd(&self) -> Option<std::os::fd::RawFd> {
        self.backend.readable_fd()
    }

    #[must_use]
    pub const fn counters(&self) -> NetCounters {
        self.counters
    }

    #[must_use]
    pub const fn is_activated(&self) -> bool {
        self.activated
    }

    pub(super) const fn feature_allowlist_value(&self) -> u64 {
        self.offloads.features()
    }

    pub(super) const fn rx_limits(&self) -> ChainLimits {
        self.offloads.rx_limits()
    }

    pub(super) fn backend_has_vnet_hdr(&self) -> bool {
        self.backend.has_vnet_hdr()
    }

    /// Ensures the reusable RX scratch buffer has length `capacity`, returning it alongside a
    /// read from the backend. `Err` means the backend is unusable.
    pub(super) fn receive_into_scratch(
        &mut self,
        capacity: usize,
        offset: usize,
    ) -> Result<Option<usize>, ()> {
        if self.rx_scratch.len() < capacity {
            self.rx_scratch.resize(capacity, 0);
        }
        self.rx_scratch[..offset].fill(0);
        self.backend
            .receive(&mut self.rx_scratch[offset..capacity])
            .map_err(|_| ())
    }

    pub(super) fn rx_scratch_mut(&mut self) -> &mut [u8] {
        &mut self.rx_scratch
    }

    /// Keeps the validated `total`-byte frame in the scratch buffer for the next delivery.
    pub(super) const fn hold_rx(&mut self, total: usize) {
        self.rx_held = Some(total);
    }

    /// The frame a short receive ring left undelivered, if any.
    pub(super) const fn take_held_rx(&mut self) -> Option<usize> {
        self.rx_held.take()
    }

    pub(super) const fn count_rx_ok(&mut self) {
        self.counters.rx_ok = self.counters.rx_ok.saturating_add(1);
    }

    pub(super) const fn count_rx_dropped(&mut self) {
        self.counters.rx_dropped = self.counters.rx_dropped.saturating_add(1);
    }

    pub(super) fn drop_tx(&mut self) -> u32 {
        self.counters.tx_dropped = self.counters.tx_dropped.saturating_add(1);
        0
    }
}

impl VirtioDevice for NetDevice {
    fn device_id(&self) -> u32 {
        VIRTIO_NET_DEVICE_ID
    }

    fn feature_allowlist(&self) -> u64 {
        self.offloads.features()
    }

    fn queue_max_sizes(&self) -> &[u16] {
        self.offloads.queue_max_sizes()
    }

    fn config_len(&self) -> usize {
        NET_CONFIG_LEN
    }

    fn read_config(&self, offset: usize, buf: &mut [u8]) -> Result<(), ConfigAccessError> {
        let mut raw = [0u8; NET_CONFIG_LEN];
        raw[..6].copy_from_slice(&self.mac);
        let end = offset
            .checked_add(buf.len())
            .filter(|end| *end <= NET_CONFIG_LEN)
            .ok_or(ConfigAccessError::OutOfBounds)?;
        buf.copy_from_slice(&raw[offset..end]);
        Ok(())
    }

    fn write_config(&mut self, _offset: usize, _data: &[u8]) -> Result<(), ConfigAccessError> {
        Err(ConfigAccessError::ReadOnly)
    }

    fn activate(&mut self, negotiated_features: u64) -> Result<(), ActivateError> {
        if negotiated_features & !self.offloads.features() != 0
            || !offload::feature_dependencies_ok(negotiated_features)
        {
            return Err(ActivateError::UnsupportedFeatures {
                negotiated: negotiated_features,
            });
        }
        self.negotiated_features = negotiated_features;
        self.activated = true;
        Ok(())
    }

    fn reset(&mut self) {
        self.activated = false;
        self.negotiated_features = 0;
        self.tx_scratch.clear();
        self.rx_scratch.clear();
        self.drop_held_rx();
    }

    fn snapshot_state(&self) -> Vec<u8> {
        state::NetState::capture(self).to_bytes().to_vec()
    }

    fn restore_state(&mut self, bytes: &[u8]) -> Result<(), DeviceStateError> {
        state::NetState::from_bytes(bytes)?.apply(self)
    }
}

#[cfg(test)]
mod hostile_tests;
#[cfg(test)]
mod offload_tests;
#[cfg(test)]
mod tests;
