use std::fs::{File, OpenOptions};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::devices::virtio::{VirtioMmioDevice, VirtioMmioDevicePlan, VirtioQueueState};
use crate::devices::virtqueue::{
    read_descriptors, write_descriptors, DescriptorChain, QueueError, SplitQueueExecutor,
    UsedElement,
};
use crate::vmm::memory::GuestMemory;

const SECTOR_SIZE: u64 = 512;
const FEATURE_DISCARD: u64 = 1 << 13;
const APFS_BLOCK: usize = 4096;
const DISCARD_ALIGNMENT: u32 = (APFS_BLOCK as u64 / SECTOR_SIZE) as u32;
const MAX_DISCARD_SECTORS: u32 = 128 * 1024 * 1024 / SECTOR_SIZE as u32;

#[derive(Debug, Error)]
pub enum BlockError {
    #[error("block image {path} has invalid capacity {bytes} bytes")]
    InvalidCapacity { path: PathBuf, bytes: u64 },
    #[error("virtio-blk chain is missing request header")]
    MissingHeader,
    #[error("virtio-blk chain is missing status descriptor")]
    MissingStatus,
    #[error("block access exceeds image capacity")]
    OutOfRange,
    #[error(transparent)]
    Queue(#[from] QueueError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
enum RequestType {
    In = 0,
    Out = 1,
    Flush = 4,
    GetId = 8,
    Discard = 11,
}

#[derive(Debug, Clone, Copy)]
struct RequestHeader {
    request_type: u32,
    sector: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Status {
    Ok = 0,
    IoError = 1,
    Unsupported = 2,
}

#[derive(Debug)]
pub struct RawBlockDevice {
    file: File,
    identifier: String,
    read_only: bool,
    capacity_bytes: u64,
    discard: bool,
}

impl RawBlockDevice {
    pub fn open(
        path: impl AsRef<Path>,
        identifier: impl Into<String>,
        read_only: bool,
    ) -> Result<Self, BlockError> {
        let path = path.as_ref().to_path_buf();
        let file = OpenOptions::new()
            .read(true)
            .write(!read_only)
            .open(&path)?;
        Self::from_file(file, path, identifier, read_only)
    }

    pub fn from_file(
        file: File,
        path: PathBuf,
        identifier: impl Into<String>,
        read_only: bool,
    ) -> Result<Self, BlockError> {
        let capacity_bytes = file.metadata()?.len();
        if capacity_bytes < SECTOR_SIZE {
            return Err(BlockError::InvalidCapacity {
                path,
                bytes: capacity_bytes,
            });
        }
        Ok(Self {
            file,
            identifier: identifier.into(),
            read_only,
            capacity_bytes,
            discard: false,
        })
    }

    // Only the exclusively leased native data disk opts in. Check the open
    // descriptor, not a path which may have been replaced since the lease.
    pub(crate) fn with_sparse_storage(mut self) -> Self {
        #[cfg(target_os = "macos")]
        {
            use std::os::fd::AsRawFd;
            let mut stats = std::mem::MaybeUninit::<libc::statfs>::uninit();
            // SAFETY: fstatfs initializes stats only on success.
            if !self.read_only
                && self.file.metadata().is_ok_and(|m| m.is_file())
                && unsafe { libc::fstatfs(self.file.as_raw_fd(), stats.as_mut_ptr()) } == 0
            {
                let stats = unsafe { stats.assume_init() };
                self.discard = stats.f_bsize == APFS_BLOCK as u32
                    && stats.f_fstypename.map(|c| c as u8).starts_with(b"apfs\0");
            }
        }
        self
    }

    pub(crate) fn transport(&self, mut plan: VirtioMmioDevicePlan) -> VirtioMmioDevice {
        if self.discard {
            plan.features |= FEATURE_DISCARD;
        }
        VirtioMmioDevice::new(plan, self.configuration())
    }

    pub fn configuration(&self) -> Vec<u8> {
        let mut config = (self.capacity_bytes / SECTOR_SIZE).to_le_bytes().to_vec();
        if self.discard {
            // virtio_blk_config: capacity followed by optional fields through num_queues.
            config.resize(36, 0);
            config.extend_from_slice(&MAX_DISCARD_SECTORS.to_le_bytes());
            config.extend_from_slice(&1u32.to_le_bytes()); // one range per request
            config.extend_from_slice(&DISCARD_ALIGNMENT.to_le_bytes());
        }
        config
    }

    fn discard_range(&self, payload: &[u8]) -> Status {
        if !self.discard || self.read_only {
            return Status::Unsupported;
        }
        let Ok(range) = <&[u8; 16]>::try_from(payload) else {
            return Status::IoError;
        };
        let sector = u64::from_le_bytes(range[..8].try_into().unwrap());
        let sectors = u32::from_le_bytes(range[8..12].try_into().unwrap());
        if range[12..] != [0; 4] {
            return Status::Unsupported;
        }
        if !(1..=MAX_DISCARD_SECTORS).contains(&sectors)
            || sector % u64::from(DISCARD_ALIGNMENT) != 0
            || sectors % DISCARD_ALIGNMENT != 0
        {
            return Status::IoError;
        }
        let len = u64::from(sectors) * SECTOR_SIZE;
        let Ok(offset) = self.byte_offset(sector, len) else {
            return Status::IoError;
        };
        self.punch_hole(offset, len)
    }

    #[cfg(target_os = "macos")]
    fn punch_hole(&self, offset: u64, len: u64) -> Status {
        use std::os::fd::AsRawFd;
        let range = libc::fpunchhole_t {
            fp_flags: 0,
            reserved: 0,
            fp_offset: offset as libc::off_t,
            fp_length: len as libc::off_t,
        };
        // Complete the deallocation before acknowledging the request. A
        // deferred punch could destroy a later write to a reused guest block.
        if unsafe { libc::fcntl(self.file.as_raw_fd(), libc::F_PUNCHHOLE, &range) } == 0 {
            Status::Ok
        } else {
            Status::IoError
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn punch_hole(&self, _offset: u64, _len: u64) -> Status {
        Status::Unsupported
    }

    fn perform(&self, header: RequestHeader, payload: &[u8], read_len: usize) -> (Status, Vec<u8>) {
        match header.request_type {
            x if x == RequestType::In as u32 => self.read(header.sector, read_len),
            x if x == RequestType::Out as u32 => self.write(header.sector, payload),
            x if x == RequestType::Flush as u32 => self.flush(),
            x if x == RequestType::GetId as u32 => (
                Status::Ok,
                self.identifier.as_bytes()[..self.identifier.len().min(read_len)].to_vec(),
            ),
            _ => (Status::Unsupported, Vec::new()),
        }
    }

    fn read(&self, sector: u64, len: usize) -> (Status, Vec<u8>) {
        let Ok(offset) = self.byte_offset(sector, len as u64) else {
            return (Status::IoError, Vec::new());
        };
        let mut out = vec![0u8; len];
        match self.file.read_at(&mut out, offset) {
            Ok(count) if count == len => (Status::Ok, out),
            Ok(_) => (Status::IoError, Vec::new()),
            Err(_) => (Status::IoError, Vec::new()),
        }
    }

    fn write(&self, sector: u64, payload: &[u8]) -> (Status, Vec<u8>) {
        if self.read_only {
            return (Status::Unsupported, Vec::new());
        }
        let Ok(offset) = self.byte_offset(sector, payload.len() as u64) else {
            return (Status::IoError, Vec::new());
        };
        // ext4 lazily zeroes inode tables after disk growth. Represent whole
        // zero blocks as holes, including overwrites of previously live data.
        // Partial blocks and failed deallocations use the normal write path.
        if self.discard
            && payload.len() >= APFS_BLOCK
            && offset % APFS_BLOCK as u64 == 0
            && payload.len() % APFS_BLOCK == 0
            && payload
                .chunks_exact(APFS_BLOCK)
                .all(|block| block == [0; APFS_BLOCK])
            && self.punch_hole(offset, payload.len() as u64) == Status::Ok
        {
            return (Status::Ok, Vec::new());
        }
        match self.file.write_at(payload, offset) {
            Ok(count) if count == payload.len() => (Status::Ok, Vec::new()),
            Ok(_) => (Status::IoError, Vec::new()),
            Err(_) => (Status::IoError, Vec::new()),
        }
    }

    fn flush(&self) -> (Status, Vec<u8>) {
        if self.read_only {
            return (Status::Ok, Vec::new());
        }
        match self.file.sync_data() {
            Ok(()) => (Status::Ok, Vec::new()),
            Err(_) => (Status::IoError, Vec::new()),
        }
    }

    fn byte_offset(&self, sector: u64, len: u64) -> Result<u64, BlockError> {
        let offset = sector
            .checked_mul(SECTOR_SIZE)
            .ok_or(BlockError::OutOfRange)?;
        let end = offset.checked_add(len).ok_or(BlockError::OutOfRange)?;
        if end > self.capacity_bytes {
            return Err(BlockError::OutOfRange);
        }
        Ok(offset)
    }
}

#[derive(Debug)]
pub struct BlockQueueHandler {
    pub executor: SplitQueueExecutor,
    pub device: RawBlockDevice,
}

impl BlockQueueHandler {
    pub fn new(device: RawBlockDevice) -> Self {
        Self {
            executor: SplitQueueExecutor::default(),
            device,
        }
    }

    pub fn handle_available(
        &mut self,
        queue: VirtioQueueState,
        transport: &mut VirtioMmioDevice,
        memory: &GuestMemory,
        guest_base: u64,
    ) -> Result<Vec<UsedElement>, BlockError> {
        let device = &self.device;
        let discard = transport.negotiated(FEATURE_DISCARD);
        Ok(self.executor.drain_and_publish(
            queue,
            transport,
            memory,
            guest_base,
            None,
            |chain| complete_chain(chain, device, memory, guest_base, discard),
        )?)
    }
}

fn complete_chain(
    chain: &DescriptorChain,
    device: &RawBlockDevice,
    memory: &GuestMemory,
    guest_base: u64,
    discard: bool,
) -> Result<UsedElement, QueueError> {
    let [head, buffers @ .., completion] = chain.descriptors.as_slice() else {
        return Err(QueueError::InvalidSize);
    };
    if head.is_write_only()
        || head.length < 16
        || !completion.is_write_only()
        || completion.length == 0
    {
        return Err(QueueError::InvalidSize);
    }
    // VirtIO puts device-readable buffers before device-writable buffers.
    // Borrow both slices instead of copying the descriptor table on every I/O.
    let split = buffers
        .iter()
        .position(|d| d.is_write_only())
        .unwrap_or(buffers.len());
    let (readable, writable) = buffers.split_at(split);
    if writable.iter().any(|d| !d.is_write_only()) {
        return Err(QueueError::InvalidSize);
    }
    memory.host_address_at(guest_base, completion.address, 1)?;
    let header_bytes = memory.read_at(guest_base, head.address, 16)?;
    let header = parse_header(&header_bytes).map_err(|_| QueueError::InvalidSize)?;
    let read_payload = || match readable {
        [d] => Ok(memory.read_at(guest_base, d.address, d.length as usize)?),
        _ => read_descriptors(memory, guest_base, readable.iter().copied()),
    };
    let (status, copied) = if header.request_type == RequestType::Discard as u32 {
        let status = if !discard {
            Status::Unsupported
        } else if head.length != 16
            || !writable.is_empty()
            || readable.iter().map(|d| u64::from(d.length)).sum::<u64>() != 16
        {
            Status::IoError
        } else {
            device.discard_range(&read_payload()?)
        };
        (status, 0)
    } else {
        let writable_len = writable.iter().map(|d| d.length as usize).sum();
        let (status, response) = device.perform(header, &read_payload()?, writable_len);
        let copied = write_descriptors(memory, guest_base, writable.iter().copied(), &response)?;
        (status, copied)
    };
    memory.write_at(guest_base, completion.address, &[status as u8])?;
    Ok(UsedElement {
        id: u32::from(chain.head_index),
        length: copied as u32 + 1,
    })
}

fn parse_header(bytes: &[u8]) -> Result<RequestHeader, BlockError> {
    if bytes.len() < 16 {
        return Err(BlockError::MissingHeader);
    }
    Ok(RequestHeader {
        request_type: u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
        sector: u64::from_le_bytes(bytes[8..16].try_into().unwrap()),
    })
}

#[cfg(test)]
mod discard_tests {
    use super::*;
    use crate::devices::virtio::VirtioDeviceKind;

    fn range(sector: u64, count: u32) -> [u8; 16] {
        let mut bytes = [0; 16];
        bytes[..8].copy_from_slice(&sector.to_le_bytes());
        bytes[8..12].copy_from_slice(&count.to_le_bytes());
        bytes
    }

    #[test]
    fn ordinary_and_read_only_images_never_offer_discard() {
        let file = tempfile::NamedTempFile::new().unwrap();
        file.as_file().set_len(8192).unwrap();
        for read_only in [false, true] {
            let mut disk = RawBlockDevice::open(file.path(), "ordinary", read_only).unwrap();
            if read_only {
                disk = disk.with_sparse_storage();
            }
            let transport = disk.transport(VirtioMmioDevicePlan::new(VirtioDeviceKind::Block, 0));
            assert_eq!(transport.plan.features & FEATURE_DISCARD, 0);
            assert_eq!(transport.configuration_bytes(), 16u64.to_le_bytes());
            assert_eq!(disk.discard_range(&range(0, 8)), Status::Unsupported);
        }
    }

    #[test]
    fn malformed_discard_cannot_change_the_disk() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let data = [0x53; 8192];
        file.as_file().write_all_at(&data, 0).unwrap();
        let mut disk = RawBlockDevice::open(file.path(), "test", false).unwrap();
        disk.discard = true;
        for request in [
            range(0, 0),
            range(1, 8),
            range(0, 9),
            range(8, 16),
            range(u64::MAX - 7, 8),
            range(0, MAX_DISCARD_SECTORS + 8),
        ] {
            assert_eq!(disk.discard_range(&request), Status::IoError);
        }
        assert_eq!(disk.discard_range(&[0; 32]), Status::IoError);
        assert_eq!(disk.discard_range(&[0; 15]), Status::IoError);
        let mut flagged = range(0, 8);
        flagged[12] = 1;
        assert_eq!(disk.discard_range(&flagged), Status::Unsupported);
        assert_eq!(std::fs::read(file.path()).unwrap(), data);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn zero_writes_reclaim_only_whole_zero_blocks() {
        use std::os::unix::fs::MetadataExt;
        let file = tempfile::NamedTempFile::new().unwrap();
        let mut expected = vec![0x41; 4 * APFS_BLOCK];
        file.as_file().write_all_at(&expected, 0).unwrap();
        file.as_file().sync_all().unwrap();
        let before = file.as_file().metadata().unwrap().blocks();
        let disk = RawBlockDevice::open(file.path(), "zero", false)
            .unwrap()
            .with_sparse_storage();
        expected[4096..12288].fill(0);
        assert_eq!(disk.write(8, &expected[4096..12288]).0, Status::Ok);
        assert_eq!(disk.flush().0, Status::Ok);
        assert_eq!(std::fs::read(file.path()).unwrap(), expected);
        if disk.discard {
            assert!(file.as_file().metadata().unwrap().blocks() < before);
        }
        expected[12288..12800].fill(0);
        assert_eq!(disk.write(24, &[0; 512]).0, Status::Ok);
        expected[8191] = 1;
        assert_eq!(disk.write(8, &expected[4096..12288]).0, Status::Ok);
        assert_eq!(std::fs::read(file.path()).unwrap(), expected);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn negotiated_discard_preserves_neighbors_capacity_and_rewritten_data() {
        use crate::devices::virtio::STATUS_FEATURES_OK;
        use crate::devices::virtqueue::QueueDescriptor;
        let file = tempfile::NamedTempFile::new().unwrap();
        let mut data = vec![0x35; 3 * 4096];
        file.as_file().write_all_at(&data, 0).unwrap();
        let disk = RawBlockDevice::open(file.path(), "test", false)
            .unwrap()
            .with_sparse_storage();
        let mut transport = disk.transport(VirtioMmioDevicePlan::new(VirtioDeviceKind::Block, 1));
        if !disk.discard {
            // Non-APFS temporary volumes retain the capacity-only transport.
            assert_eq!(transport.plan.features & FEATURE_DISCARD, 0);
            return;
        }
        let config = transport.configuration_bytes();
        assert_eq!(&config[..8], &24u64.to_le_bytes());
        assert_eq!(&config[36..40], &MAX_DISCARD_SECTORS.to_le_bytes());
        assert_eq!(&config[40..44], &1u32.to_le_bytes());
        assert_eq!(&config[44..], &8u32.to_le_bytes());
        let memory = GuestMemory::anonymous(1024 * 1024).unwrap();
        memory.write_at(0, 0, &11u32.to_le_bytes()).unwrap();
        memory.write_at(0, 16, &range(8, 8)).unwrap();
        let desc = |address, length, flags| QueueDescriptor {
            address,
            length,
            flags,
            next: 0,
        };
        let mut chain = DescriptorChain {
            head_index: 1,
            descriptors: vec![desc(0, 16, 0), desc(16, 16, 0), desc(32, 1, 2)],
        };
        let submit = |chain: &DescriptorChain, transport: &VirtioMmioDevice| {
            memory.write_at(0, 32, &[255]).unwrap();
            let used = complete_chain(
                chain,
                &disk,
                &memory,
                0,
                transport.negotiated(FEATURE_DISCARD),
            )
            .unwrap();
            assert_eq!(used, UsedElement { id: 1, length: 1 });
            memory.read_at(0, 32, 1).unwrap()[0]
        };
        assert_eq!(submit(&chain, &transport), Status::Unsupported as u8);
        transport.driver_features = transport.plan.features;
        transport.device_status = STATUS_FEATURES_OK;
        chain.descriptors[2].address = u64::MAX;
        assert!(complete_chain(&chain, &disk, &memory, 0, true).is_err());
        chain.descriptors[2].address = 32;
        chain.descriptors[1].length = u32::MAX;
        assert_eq!(submit(&chain, &transport), Status::IoError as u8);
        assert_eq!(std::fs::read(file.path()).unwrap(), data);
        chain.descriptors[1].length = 16;
        assert_eq!(submit(&chain, &transport), Status::Ok as u8);
        data[4096..8192].fill(0);
        assert_eq!(std::fs::read(file.path()).unwrap(), data);
        data[4096..8192].fill(0xca);
        assert_eq!(disk.write(8, &data[4096..8192]).0, Status::Ok);
        assert_eq!(disk.flush().0, Status::Ok);
        assert_eq!(std::fs::read(file.path()).unwrap(), data);
    }
}

#[cfg(test)]
mod flush_tests {
    use super::*;
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;

    #[test]
    fn kernel_sync_failure_returns_io_error() {
        let (socket, _peer) = UnixStream::pair().unwrap();
        let file = File::from(OwnedFd::from(socket));
        assert!(file.sync_data().is_err());
        // A socket is deliberately not a block backing file. Exercise error
        // propagation without invalid descriptors or a product fault switch.
        let device = RawBlockDevice {
            file,
            identifier: "sync-error-test".into(),
            read_only: false,
            capacity_bytes: 512,
            discard: false,
        };
        assert_eq!(device.flush().0, Status::IoError);
    }
}
