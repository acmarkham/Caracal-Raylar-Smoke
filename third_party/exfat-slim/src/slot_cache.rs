use core::marker::PhantomData;
use core::{array, fmt::Debug};

use aligned::Aligned;
use block_device_driver::{blocks_to_slice, blocks_to_slice_mut};

use super::{BlockDevice, bisync, error::ExFatError, file_system::ExFatResult};

#[derive(Debug)]
pub(crate) struct Slot<D, const SIZE: usize>
where
    D: BlockDevice<SIZE>,
{
    sector_id: u32,
    is_dirty: bool, // slot must be written before eviction
    is_used: bool,  // slot was accessed recently
    is_valid: bool, // slot contains a cached sector
    blocks: [Aligned<D::Align, [u8; SIZE]>; 1],
}

impl<D, const SIZE: usize> Slot<D, SIZE>
where
    D: BlockDevice<SIZE>,
{
    pub const fn new() -> Self {
        Self {
            sector_id: 0,
            is_dirty: false,
            is_used: false,
            is_valid: false,
            blocks: [Aligned([0u8; SIZE])],
        }
    }

    pub fn as_blocks_for_read(&mut self) -> &mut [Aligned<D::Align, [u8; SIZE]>] {
        &mut self.blocks
    }

    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        self.is_dirty = true;
        blocks_to_slice_mut(&mut self.blocks)
    }

    pub fn as_slice(&self) -> &[u8] {
        blocks_to_slice(&self.blocks)
    }

    #[bisync]
    pub async fn flush(&mut self, io: &mut D) -> ExFatResult<(), D, SIZE>
    where
        D: BlockDevice<SIZE>,
    {
        if self.is_dirty {
            assert_ne!(self.sector_id, 0);
            io.write(self.sector_id, &self.blocks)
                .await
                .map_err(ExFatError::Io)?;
            self.is_dirty = false;
        }

        Ok(())
    }
}

// this cache uses the clock algorithm for least recently used slot replacement
pub(crate) struct SlotCache<D, const SIZE: usize, const N: usize>
where
    D: BlockDevice<SIZE>,
{
    cache: [Slot<D, SIZE>; N],
    hand: usize,
    _phantom: PhantomData<D>,
}

impl<D, const SIZE: usize, const N: usize> Debug for SlotCache<D, SIZE, N>
where
    D: BlockDevice<SIZE>,
{
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SlotCache")
            .field("hand", &self.hand)
            .field("_phantom", &self._phantom)
            .finish()
    }
}

impl<D, const SIZE: usize, const N: usize> SlotCache<D, SIZE, N>
where
    D: BlockDevice<SIZE>,
{
    pub fn new() -> Self {
        Self {
            cache: array::from_fn(|_| Slot::new()),
            hand: 0,
            _phantom: PhantomData::default(),
        }
    }

    #[bisync]
    pub async fn flush(&mut self, io: &mut D) -> ExFatResult<(), D, SIZE> {
        for slot in &mut self.cache {
            slot.flush(io).await?;
        }

        Ok(())
    }

    #[bisync]
    pub async fn flush_sector(&mut self, io: &mut D, sector: u32) -> ExFatResult<(), D, SIZE> {
        for slot in &mut self.cache {
            if slot.sector_id == sector {
                slot.flush(io).await?;
                break;
            }
        }

        Ok(())
    }

    #[bisync]
    pub async fn read_mut(
        &mut self,
        sector_id: u32,
        io: &mut D,
    ) -> ExFatResult<&mut Slot<D, SIZE>, D, SIZE> {
        self.read_inner(sector_id, io).await
    }

    #[bisync]
    pub async fn read(
        &mut self,
        sector_id: u32,
        io: &mut D,
    ) -> ExFatResult<&Slot<D, SIZE>, D, SIZE> {
        let slot = self.read_inner(sector_id, io).await?;
        Ok(slot)
    }

    #[bisync]
    async fn read_inner(
        &mut self,
        sector_id: u32,
        io: &mut D,
    ) -> ExFatResult<&mut Slot<D, SIZE>, D, SIZE> {
        if let Some(index) = self.cache_hit(sector_id) {
            return Ok(&mut self.cache[index]);
        }

        let index = self.choose_victim(io).await?;

        // The old sector was flushed by choose_victim. Invalidate its identity
        // before DMA can change the buffer: an error or cancelled read must not
        // leave partial bytes available under the old sector's address.
        self.cache[index].is_valid = false;
        let data = self.cache[index].as_blocks_for_read();
        io.read(sector_id, data).await.map_err(ExFatError::Io)?;
        let slot = &mut self.cache[index];
        slot.sector_id = sector_id;
        slot.is_valid = true;
        slot.is_used = true;
        Ok(slot)
    }

    /// Write a physically contiguous run without splitting it into one device
    /// transaction per sector. Invalidate overlapping cached copies before I/O
    /// so cancellation or a partial failed write cannot replay stale dirty data.
    #[bisync]
    pub async fn write_blocks(
        &mut self,
        io: &mut D,
        first_sector_id: u32,
        blocks: &[Aligned<D::Align, [u8; SIZE]>],
    ) -> ExFatResult<(), D, SIZE> {
        self.invalidate_written_blocks(first_sector_id, blocks.len());
        io.write(first_sector_id, blocks)
            .await
            .map_err(ExFatError::Io)?;
        Ok(())
    }

    fn invalidate_written_blocks(&mut self, first_sector_id: u32, count: usize) {
        for offset in 0..count {
            let sector_id = first_sector_id + offset as u32;
            if let Some(index) = self.cache_hit(sector_id) {
                let slot = &mut self.cache[index];
                slot.is_valid = false;
                slot.is_dirty = false;
            }
        }

    }

    /// Write a complete caller sector through an existing cache slot. This
    /// supports bytes outside DMA-accessible/aligned memory without allocating
    /// another sector buffer or reading the sector that will be overwritten.
    #[cfg(feature = "small-write-batches")]
    #[bisync]
    pub async fn write_block_bytes(
        &mut self,
        io: &mut D,
        sector_id: u32,
        bytes: &[u8; SIZE],
    ) -> ExFatResult<(), D, SIZE> {
        let index = match self.cache_hit(sector_id) {
            Some(index) => index,
            None => self.choose_victim(io).await?,
        };
        let slot = &mut self.cache[index];
        // Failure or cancellation must not leave an old identity, a partial
        // successful write, or stale dirty bytes available for later replay.
        slot.is_valid = false;
        slot.is_dirty = false;
        slot.blocks[0].copy_from_slice(bytes);
        io.write(sector_id, &slot.blocks).await.map_err(ExFatError::Io)?;
        slot.sector_id = sector_id;
        slot.is_valid = true;
        slot.is_used = true;
        Ok(())
    }

    /// Initialize directory storage without reading bytes being replaced.
    /// Uses 8 KiB at 512-byte sectors, never a cluster-sized buffer.
    #[bisync]
    pub async fn zero_blocks(
        &mut self,
        io: &mut D,
        mut first_sector_id: u32,
        mut count: u32,
    ) -> ExFatResult<(), D, SIZE> {
        const BATCH_BLOCKS: usize = 16;
        let zeros: [Aligned<D::Align, [u8; SIZE]>; BATCH_BLOCKS] =
            array::from_fn(|_| Aligned([0u8; SIZE]));
        while count >= BATCH_BLOCKS as u32 {
            // Avoid retaining a second async write_blocks frame alongside the
            // zero buffer during directory initialization on RAM-limited MCUs.
            self.invalidate_written_blocks(first_sector_id, BATCH_BLOCKS);
            io.write(first_sector_id, &zeros)
                .await
                .map_err(ExFatError::Io)?;
            first_sector_id = first_sector_id.wrapping_add(BATCH_BLOCKS as u32);
            count -= BATCH_BLOCKS as u32;
        }
        if count != 0 {
            self.invalidate_written_blocks(first_sector_id, count as usize);
            io.write(first_sector_id, &zeros[..count as usize])
                .await
                .map_err(ExFatError::Io)?;
        }
        Ok(())
    }

    fn cache_hit(&mut self, sector_id: u32) -> Option<usize> {
        let (left, right) = self.cache.split_at_mut(self.hand);

        for slot in right.iter_mut().chain(left) {
            if slot.is_valid && slot.sector_id == sector_id {
                slot.is_used = true;
                return Some(self.hand);
            } else {
                self.hand += 1;
                if self.hand == N {
                    self.hand = 0;
                }
            }
        }

        None
    }

    #[bisync]
    async fn choose_victim(&mut self, io: &mut D) -> ExFatResult<usize, D, SIZE> {
        loop {
            let i = self.hand;
            self.hand += 1;
            if self.hand == N {
                self.hand = 0;
            }

            let slot = &mut self.cache[i];

            if !slot.is_valid {
                return Ok(i);
            }

            if slot.is_used {
                // give the slot another chance
                slot.is_used = false;
                continue;
            }

            if slot.is_dirty {
                Self::write_back(io, slot).await?;
                slot.is_dirty = false;
            }

            return Ok(i);
        }
    }

    #[bisync]
    async fn write_back(io: &mut D, slot: &mut Slot<D, SIZE>) -> ExFatResult<(), D, SIZE> {
        io.write(slot.sector_id, &slot.blocks)
            .await
            .map_err(ExFatError::Io)?;
        slot.is_dirty = false;
        Ok(())
    }
}

#[allow(unused)]
#[cfg(test)]
mod tests {
    use super::super::only_sync;
    use super::*;
    use aligned::Aligned;
    use alloc::{vec, vec::Vec};

    const SECTOR_OFFSET: usize = 100;
    const BLOCK_SIZE: usize = 512;

    #[derive(Debug)]
    struct DummyBlockDevice {
        blocks: Vec<[u8; BLOCK_SIZE]>,
        write_lengths: Vec<usize>,
        read_addresses: Vec<u32>,
        fail_write: bool,
        fail_read: bool,
    }

    #[only_sync]
    impl BlockDevice<BLOCK_SIZE> for DummyBlockDevice {
        type Error = ();
        type Align = aligned::A4;

        fn read(
            &mut self,
            block_address: u32,
            data: &mut [Aligned<Self::Align, [u8; BLOCK_SIZE]>],
        ) -> Result<(), Self::Error> {
            self.read_addresses.push(block_address);
            if self.fail_read {
                data[0].fill(0xcc);
                return Err(());
            }
            for (offset, block) in data.iter_mut().enumerate() {
                block
                    .copy_from_slice(&self.blocks[block_address as usize - SECTOR_OFFSET + offset]);
            }
            Ok(())
        }

        fn write(
            &mut self,
            block_address: u32,
            data: &[Aligned<Self::Align, [u8; BLOCK_SIZE]>],
        ) -> Result<(), Self::Error> {
            let start = block_address as usize - SECTOR_OFFSET;
            if self.fail_write {
                // Emulate a device that changes part of the range, then fails.
                self.blocks[start].copy_from_slice(data[0].as_slice());
                return Err(());
            }
            for (offset, block) in data.iter().enumerate() {
                self.blocks[start + offset].copy_from_slice(block.as_slice());
            }
            self.write_lengths.push(data.len());
            Ok(())
        }

        fn size(&mut self) -> Result<u64, Self::Error> {
            todo!()
        }
    }

    #[only_sync]
    #[test]
    fn failed_read_cannot_publish_partial_data_under_evicted_sector_address() {
        let mut io = DummyBlockDevice {
            blocks: vec![[0x11; BLOCK_SIZE], [0x22; BLOCK_SIZE]],
            write_lengths: Vec::new(),
            read_addresses: Vec::new(),
            fail_write: false,
            fail_read: false,
        };
        let mut cache = SlotCache::<DummyBlockDevice, BLOCK_SIZE, 1>::new();
        cache.read_mut(100, &mut io).unwrap().as_mut_slice()[0] = 0x33;
        io.fail_read = true;
        assert!(cache.read(101, &mut io).is_err());
        io.fail_read = false;
        // The victim was flushed before its storage was reused for the failed
        // DMA read. It must be read again, not served from that partial buffer.
        let mut expected = [0x11; BLOCK_SIZE];
        expected[0] = 0x33;
        assert_eq!(cache.read(100, &mut io).unwrap().as_slice(), &expected);
        cache.read_mut(100, &mut io).unwrap().as_mut_slice()[1] = 0x44;
        cache.flush(&mut io).unwrap();
        expected[1] = 0x44;
        assert_eq!(io.blocks[0], expected);
        assert_eq!(io.blocks[1], [0x22; BLOCK_SIZE]);
    }

    #[only_sync]
    #[test]
    fn read_and_write_cache() {
        let mut io = DummyBlockDevice {
            blocks: vec![
                [0; BLOCK_SIZE],
                [0; BLOCK_SIZE],
                [0; BLOCK_SIZE],
                [0; BLOCK_SIZE],
            ],
            write_lengths: Vec::new(),
            read_addresses: Vec::new(),
            fail_write: false,
            fail_read: false,
        };
        let mut cache = SlotCache::<DummyBlockDevice, BLOCK_SIZE, 4>::new();

        let slot = cache.read_mut(100, &mut io).unwrap();
        slot.as_mut_slice()[..4].copy_from_slice(&[1, 2, 3, 4]);
        cache.flush(&mut io).unwrap();

        assert_eq!(&io.blocks[0][..4], &[1, 2, 3, 4]);
        for slot in &cache.cache {
            assert!(!slot.is_dirty);
        }
    }

    #[only_sync]
    #[test]
    fn evicted_cache_should_flush() {
        let mut io = DummyBlockDevice {
            blocks: vec![
                [0; BLOCK_SIZE],
                [0; BLOCK_SIZE],
                [0; BLOCK_SIZE],
                [0; BLOCK_SIZE],
                [0; BLOCK_SIZE],
                [0; BLOCK_SIZE],
                [0; BLOCK_SIZE],
                [0; BLOCK_SIZE],
            ],
            write_lengths: Vec::new(),
            read_addresses: Vec::new(),
            fail_write: false,
            fail_read: false,
        };
        let mut cache = SlotCache::<DummyBlockDevice, BLOCK_SIZE, 4>::new();

        let slot0 = cache.read_mut(100, &mut io).unwrap();
        slot0.as_mut_slice()[..4].copy_from_slice(&[1, 2, 3, 4]);
        let slot1 = cache.read_mut(101, &mut io).unwrap();
        slot1.as_mut_slice()[..4].copy_from_slice(&[5, 6, 7, 8]);
        let slot2 = cache.read_mut(102, &mut io).unwrap();
        slot2.as_mut_slice()[..4].copy_from_slice(&[9, 10, 11, 12]);
        let slot3 = cache.read_mut(103, &mut io).unwrap();
        slot3.as_mut_slice()[..4].copy_from_slice(&[13, 14, 15, 16]);
        let slot4 = cache.read_mut(104, &mut io).unwrap();
        slot4.as_mut_slice()[..4].copy_from_slice(&[17, 18, 19, 20]);

        assert_eq!(&io.blocks[0][..4], &[1, 2, 3, 4]);
    }

    #[only_sync]
    #[test]
    #[cfg(feature = "small-write-batches")]
    fn fallback_reuses_cache_without_reads_and_invalidates_failed_overwrite() {
        let mut io = DummyBlockDevice {
            blocks: vec![[0x11; BLOCK_SIZE], [0x22; BLOCK_SIZE], [0x55; BLOCK_SIZE]],
            write_lengths: Vec::new(),
            read_addresses: Vec::new(),
            fail_write: false,
            fail_read: false,
        };
        let mut cache = SlotCache::<DummyBlockDevice, BLOCK_SIZE, 1>::new();
        cache.read_mut(100, &mut io).unwrap().as_mut_slice().fill(0xcc);
        io.read_addresses.clear();
        cache.write_block_bytes(&mut io, 101, &[0x33; BLOCK_SIZE]).unwrap();
        assert!(io.read_addresses.is_empty());
        assert_eq!(io.blocks[0], [0xcc; BLOCK_SIZE]);
        assert_eq!(io.blocks[1], [0x33; BLOCK_SIZE]);
        assert_eq!(io.blocks[2], [0x55; BLOCK_SIZE]);
        cache.read_mut(101, &mut io).unwrap().as_mut_slice().fill(0xdd);
        io.fail_write = true;
        assert!(cache.write_block_bytes(&mut io, 101, &[0x44; BLOCK_SIZE]).is_err());
        io.fail_write = false;
        cache.flush(&mut io).unwrap();
        assert_eq!(cache.read(101, &mut io).unwrap().as_slice(), &[0x44; BLOCK_SIZE]);
        assert_eq!(io.read_addresses, [101]);
    }

    #[only_sync]
    #[test]
    fn contiguous_blocks_use_one_device_transaction() {
        let mut io = DummyBlockDevice {
            blocks: vec![[0; BLOCK_SIZE]; 128],
            write_lengths: Vec::new(),
            read_addresses: Vec::new(),
            fail_write: false,
            fail_read: false,
        };
        let mut cache = SlotCache::<DummyBlockDevice, BLOCK_SIZE, 2>::new();
        let blocks: [Aligned<aligned::A4, [u8; BLOCK_SIZE]>; 128] =
            core::array::from_fn(|index| Aligned([index as u8; BLOCK_SIZE]));

        cache.write_blocks(&mut io, 100, &blocks).unwrap();

        assert_eq!(io.write_lengths, [128]);
        for (index, block) in io.blocks.iter().enumerate() {
            assert_eq!(*block, [index as u8; BLOCK_SIZE]);
        }
    }

    #[only_sync]
    #[test]
    fn zeroing_batches_without_reads_and_preserves_range_boundaries() {
        for count in [0u32, 1, 17, 256] {
            let mut io = DummyBlockDevice {
                blocks: vec![[0xa5; BLOCK_SIZE]; 258],
                write_lengths: Vec::new(),
                read_addresses: Vec::new(),
                fail_write: false,
                fail_read: false,
            };
            let mut cache = SlotCache::<DummyBlockDevice, BLOCK_SIZE, 4>::new();
            cache.zero_blocks(&mut io, 101, count).unwrap();
            assert!(io.read_addresses.is_empty());
            assert_eq!(io.write_lengths.len(), (count as usize).div_ceil(16));
            assert_eq!(io.write_lengths.iter().sum::<usize>(), count as usize);
            assert!(io.write_lengths.iter().all(|&n| n <= 16));
            for (index, block) in io.blocks.iter().enumerate() {
                assert_eq!(
                    *block,
                    if index >= 1 && index <= count as usize {
                        [0; BLOCK_SIZE]
                    } else {
                        [0xa5; BLOCK_SIZE]
                    }
                );
            }
        }
    }

    #[only_sync]
    #[test]
    fn zeroing_invalidates_dirty_overlaps_and_propagates_failure() {
        for fail in [false, true] {
            let mut io = DummyBlockDevice {
                blocks: vec![[0xa5; BLOCK_SIZE]; 32],
                write_lengths: Vec::new(),
                read_addresses: Vec::new(),
                fail_write: false,
                fail_read: false,
            };
            let mut cache = SlotCache::<DummyBlockDevice, BLOCK_SIZE, 4>::new();
            cache
                .read_mut(100, &mut io)
                .unwrap()
                .as_mut_slice()
                .fill(0xcc);
            cache
                .read_mut(101, &mut io)
                .unwrap()
                .as_mut_slice()
                .fill(0xdd);
            cache
                .read_mut(102, &mut io)
                .unwrap()
                .as_mut_slice()
                .fill(0xbb);
            io.read_addresses.clear();
            io.fail_write = fail;
            assert_eq!(cache.zero_blocks(&mut io, 101, 17).is_err(), fail);
            assert!(io.read_addresses.is_empty());
            if fail {
                assert!(io.write_lengths.is_empty());
            }
            io.fail_write = false;
            cache.flush(&mut io).unwrap();
            assert_eq!(io.blocks[0], [0xcc; BLOCK_SIZE]);
            assert_eq!(
                cache.read(101, &mut io).unwrap().as_slice(),
                &[0; BLOCK_SIZE]
            );
            assert_eq!(
                cache.read(102, &mut io).unwrap().as_slice(),
                if fail {
                    &[0xa5; BLOCK_SIZE]
                } else {
                    &[0; BLOCK_SIZE]
                }
            );
            assert_eq!(io.blocks[18], [0xa5; BLOCK_SIZE]);
        }
    }
}
