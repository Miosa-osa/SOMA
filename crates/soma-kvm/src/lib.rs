#![deny(warnings)]
#![deny(unsafe_code)]

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
mod arm64;

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod linux;

/// The SOMA-owned kernel command line: portable string composition, no KVM.
///
/// Lives outside the `x86_64` machine gate because the Generation manifest
/// binds this exact line on every host that compiles a Generation - an ARM64
/// or macOS client must compose and verify it byte for byte even though only
/// a Linux x86_64 host can boot it.
pub mod cmdline;
pub mod head_reads;

/// The versioned `x86_64` machine contract as portable data.
///
/// Lives outside the `x86_64` machine gate for the same reason [`cmdline`] does: a client on a
/// host that cannot boot the machine must still be able to name the contract a Generation was
/// built under and reject one it does not implement.
pub mod contract;

/// The Intel MP table a multi-vCPU guest discovers its processors through.
///
/// Portable and unguarded like [`cmdline`]: it is pure bytes that a host which cannot run the
/// machine must still be able to compose and verify.
pub mod mptable;

/// The pure guest-physical memory geometry of the `x86_64` machine contract.
///
/// Portable like [`cmdline`] and [`mptable`]: the region list, the guest-to-object translation,
/// and the memory map are what a client on another host verifies.
pub mod memory_layout;

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[allow(unsafe_code)]
mod machine;

/// The `x86_64` machine floor: memory slot, protected-mode vCPU, port I/O capture, and `hlt`.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub mod x86_64;

mod virtio;

pub mod snapshot;

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub use linux::{
    KVM_API_VERSION, KvmCapability, KvmProbe, KvmProbeError, KvmProbeOperation, probe,
};

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub use machine::{KvmMachine, KvmMachineError};

pub use cmdline::{
    BootNonce, compose_generation as generation_command_line,
    compose_generation_for as generation_command_line_for,
};
pub use contract::{
    Firmware, MEMORY_STEP_BYTES, MIN_MEMORY_BYTES, MachineContract, UEFI_V1_MAX_MEMORY_BYTES,
    UEFI_V1_MAX_VCPUS, UEFI_V1_MIN_MEMORY_BYTES, UEFI_V1_VERSION, UefiContract,
    UnknownContractVersion, V1_MAX_MEMORY_BYTES, V1_MAX_VCPUS, V2_MAX_MEMORY_BYTES, V2_MAX_VCPUS,
    V4_MAX_VCPUS, V5_MAX_MEMORY_BYTES,
};

pub use virtio::{
    AccessWidth, ActivateError, BLK_ID_LEN, BLOCK_CONFIG_LEN, BLOCK_QUEUE_MAX, BLOCK_SERIAL_LEN,
    BLOCK_STATE_LEN, BLOCK_STATE_VERSION, BlockBackend, BlockBackendError, BlockConfigError,
    BlockCounters, BlockDevice, BlockOp, BlockRequest, BlockRole, BlockState, BusConfigError,
    BusDevices, BusEvent, BusViolation, CID_ANY, ChainHandler, ChainLimits, ChainSegment,
    ChainViolation, ConfigAccessError, Credit, CreditError, DESCRIPTOR_SIZE, Descriptor,
    DescriptorChain, DeviceFault, DeviceSet, DeviceStateError, DeviceStatus,
    EXTRA_VOLUME_PLACEHOLDER_BYTES, EXTRA_VOLUME_SLOT_COUNT, EntropyBackend, EntropyError,
    FIRST_EXTRA_VOLUME_SLOT, FIRST_GSI, FrameError, GuestAddress, GuestMemory, GuestMemoryError,
    GuestValue, HOST_BUF_ALLOC, HOST_CID, HOST_TX_BUFFER, HostEndpoint, INTERRUPT_CONFIG_CHANGE,
    INTERRUPT_USED_BUFFER, IrqSink, LOOPBACK_QUEUE_LIMIT, LayoutViolation, LoopbackBackend,
    LoopbackHandle, MAX_CONFIG_LEN, MAX_ENTROPY_REQUEST, MAX_FRAME_LEN, MAX_GSO_FRAME_LEN,
    MAX_OUTBOUND_PACKETS, MAX_PAYLOAD_LEN, MAX_PENDING_EVENTS, MAX_QUEUE_SIZE, MAX_QUEUES,
    MAX_REQUEST_BYTES, MAX_RX_CHAIN_BYTES, MIN_FRAME_LEN, MIN_GUEST_CID, MMIO_PAGE_SIZE,
    MMIO_WINDOW_BASE, MemoryBackend, MmioBus, MmioTransport, NET_CONFIG_LEN, NET_FEATURES,
    NET_OFFLOAD_FEATURES, NET_OFFLOAD_QUEUE_MAX, NET_QUEUE_MAX, NET_RX_QUEUE, NET_STATE_LEN,
    NET_STATE_VERSION, NET_TX_QUEUE, NetBackend, NetBackendError, NetCounters, NetDevice,
    NetOffloads, NetState, NotifySource, PacketError, PendingWork, QUEUE_STATE_LEN, Queue,
    QueueLayout, QueueState, QueueStateError, QueueViolation, QueueViolationCounters,
    QueueViolationKind, REQUEST_HEADER_LEN, RNG_FEATURES, RNG_QUEUE_MAX, RNG_STATE_LEN,
    RNG_STATE_VERSION, RegionLayoutError, Register, RequestError, RequestLimits, RestoreError,
    RngCounters, RngDevice, RngState, SECTOR_SIZE, SLOT_COUNT, SOMA_CONTROL_PORT, SOMA_VENDOR_ID,
    ServiceError, ServiceReport, Slot, SlotRestoreError, SlotSnapshot, StatusViolation,
    StatusWrite, TRANSFER_SEG_MAX, TRANSPORT_STATE_HEADER_LEN, TapBackend, TransferShape,
    TransportConfigError, TransportEvent, TransportState, TransportStateError, TransportViolation,
    TransportViolationCounters, TransportViolationKind, VIRTIO_BLK_DEVICE_ID,
    VIRTIO_BLK_F_BLK_SIZE, VIRTIO_BLK_F_FLUSH, VIRTIO_BLK_F_RO, VIRTIO_BLK_F_SEG_MAX,
    VIRTIO_BLK_F_SIZE_MAX, VIRTIO_BLK_S_IOERR, VIRTIO_BLK_S_OK, VIRTIO_BLK_S_UNSUPP,
    VIRTIO_BLK_T_FLUSH, VIRTIO_BLK_T_GET_ID, VIRTIO_BLK_T_IN, VIRTIO_BLK_T_OUT, VIRTIO_F_VERSION_1,
    VIRTIO_NET_DEVICE_ID, VIRTIO_NET_F_CSUM, VIRTIO_NET_F_GUEST_CSUM, VIRTIO_NET_F_GUEST_TSO4,
    VIRTIO_NET_F_GUEST_TSO6, VIRTIO_NET_F_HOST_TSO4, VIRTIO_NET_F_HOST_TSO6, VIRTIO_NET_F_MAC,
    VIRTIO_NET_F_MRG_RXBUF, VIRTIO_NET_HDR_F_DATA_VALID, VIRTIO_NET_HDR_F_NEEDS_CSUM,
    VIRTIO_NET_HDR_GSO_NONE, VIRTIO_NET_HDR_GSO_TCPV4, VIRTIO_NET_HDR_GSO_TCPV6,
    VIRTIO_NET_HDR_LEN, VIRTIO_RNG_DEVICE_ID, VIRTIO_VSOCK_DEVICE_ID, VIRTQ_AVAIL_F_NO_INTERRUPT,
    VIRTQ_DESC_F_INDIRECT, VIRTQ_DESC_F_NEXT, VIRTQ_DESC_F_WRITE, VSOCK_CONFIG_LEN,
    VSOCK_EVENT_QUEUE, VSOCK_EVENT_TRANSPORT_RESET, VSOCK_FEATURES, VSOCK_HDR_LEN,
    VSOCK_OP_CREDIT_REQUEST, VSOCK_OP_CREDIT_UPDATE, VSOCK_OP_INVALID, VSOCK_OP_REQUEST,
    VSOCK_OP_RESPONSE, VSOCK_OP_RST, VSOCK_OP_RW, VSOCK_OP_SHUTDOWN, VSOCK_QUEUE_MAX,
    VSOCK_RX_QUEUE, VSOCK_SHUTDOWN_RCV, VSOCK_SHUTDOWN_SEND, VSOCK_STATE_LEN, VSOCK_STATE_VERSION,
    VSOCK_TX_QUEUE, VSOCK_TYPE_STREAM, VecGuestMemory, VirtioDevice, VirtioNetHdr,
    VsockConfigError, VsockCounters, VsockDevice, VsockHeader, VsockState, deliver_events,
    deliver_rx, deliver_vsock_rx, kernel_command_line, parse_request, parse_tx, read_readable,
    service_queue, validate_size, validate_tx, walk_chain, write_writable,
};

#[cfg(unix)]
pub use virtio::{FileBackend, OsEntropy};
pub use virtio::{
    MEM_BLOCK_SIZE, MEM_CONFIG_LEN, MEM_FEATURES, MEM_QUEUE_MAX, MEM_STATE_LEN, MEM_STATE_VERSION,
    MemCounters, MemDevice, MemState, RecordingBacking, RegionBacking, SizeError,
    VIRTIO_MEM_DEVICE_ID,
};

/// Whether this build target can run SOMA's initial KVM capability probe.
pub const SUPPORTED_TARGET: bool = cfg!(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
));
