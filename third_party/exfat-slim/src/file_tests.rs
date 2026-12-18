// Exercise real file I/O, FAT links and allocation on an in-memory device.
use super::*;
use alloc::vec;

const SECTOR: usize = 512;
const CLUSTER: usize = 131_072;
const FAT_SECTOR: usize = 1;
const BITMAP_SECTOR: usize = 2;
const HEAP_SECTOR: usize = 8;
const CLUSTERS: usize = 24;

struct MemoryDevice {
    sectors: Vec<[u8; SECTOR]>,
    bitmap_writes: usize,
    direct_writes: bool,
    writes: Vec<(u32, usize, usize)>,
}

impl BlockDevice<SECTOR> for MemoryDevice {
    type Error = ();
    type Align = aligned::A4;

    fn supports_direct_write(&self, _data: &[u8]) -> bool {
        self.direct_writes
    }

    fn read(
        &mut self,
        address: u32,
        blocks: &mut [Aligned<Self::Align, [u8; SECTOR]>],
    ) -> Result<(), Self::Error> {
        for (offset, block) in blocks.iter_mut().enumerate() {
            block.copy_from_slice(&self.sectors[address as usize + offset]);
        }
        Ok(())
    }

    fn write(
        &mut self,
        address: u32,
        blocks: &[Aligned<Self::Align, [u8; SECTOR]>],
    ) -> Result<(), Self::Error> {
        self.writes.push((address, blocks.len(), blocks.as_ptr() as usize));
        if address as usize <= BITMAP_SECTOR && address as usize + blocks.len() > BITMAP_SECTOR {
            self.bitmap_writes += 1;
        }
        for (offset, block) in blocks.iter().enumerate() {
            self.sectors[address as usize + offset].copy_from_slice(block.as_slice());
        }
        Ok(())
    }

    fn size(&mut self) -> Result<u64, Self::Error> {
        Ok((self.sectors.len() * SECTOR) as u64)
    }
}

type Fs = FileSystem<MemoryDevice, SECTOR, 4>;

fn filesystem(free: &[u32]) -> Fs {
    let mut fs = mounted(MemoryDevice {
        bitmap_writes: 0,
        direct_writes: true,
        writes: Vec::new(),
        sectors: vec![[0; SECTOR]; HEAP_SECTOR + CLUSTERS * CLUSTER / SECTOR],
    });
    // Reserved clusters include neighbouring files; only explicitly freed
    // clusters may be allocated. This also forces fragmented extensions.
    fs.dev.sectors[BITMAP_SECTOR].fill(0xff);
    for &cluster in free {
        let bit = (cluster - 2) as usize;
        fs.dev.sectors[BITMAP_SECTOR][bit / 8] &= !(1 << (bit % 8));
    }
    fs
}

#[test]
fn aligned_payload_reaches_device_without_copying_or_two_kib_splitting() {
    let mut fs = filesystem(&[]);
    let mut f = file(&mut fs, &[5], 8 * SECTOR, false);
    let payload = Aligned::<aligned::A4, _>([0x37; 8 * SECTOR]);
    f.write(&mut fs, &payload[..]).unwrap();
    assert_eq!(fs.dev.writes.len(), 1);
    assert_eq!(fs.dev.writes[0].1, 8);
    assert_eq!(fs.dev.writes[0].2, payload.as_ptr() as usize);
    assert_eq!(read_back(&mut fs, &mut f), payload[..]);
}

#[test]
fn compact_open_file_metadata_preserves_long_unicode_names_and_file_operations() {
    let mut fs = filesystem(&[5, 6, 7, 8]);
    // Maximum exFAT name length in UTF-16 units, well beyond any logger path.
    let name = "界".repeat(255);
    let options = OpenOptions::new().create_new(true).read(true).write(true);
    let mut f = fs.open(&name, options).unwrap();
    let empty = f.metadata();
    let mut expected = vec![0x37; 4096 + 37];
    f.write(&mut fs, &expected).unwrap();
    assert_eq!(empty.len(), 0);
    assert!(empty.is_file());
    assert!(!empty.is_dir());
    assert_eq!(f.metadata().len(), expected.len() as u64);
    f.seek(&mut fs, 8).unwrap();
    f.write(&mut fs, &[0x49; 34]).unwrap();
    expected[8..42].fill(0x49);
    f.close(&mut fs).unwrap();

    let mut fs = mounted(fs.dev);
    let mut entries = fs.read_dir("/").unwrap();
    let entry = entries.next_entry(&mut fs).unwrap().unwrap();
    assert_eq!(entry.file_name(), name);
    assert_eq!(entry.metadata().len(), expected.len() as u64);
    assert!(entry.metadata().is_file());
    assert!(!entry.metadata().is_dir());
    let mut f = fs.open(&name, OpenOptions::new().write(true).append(true)).unwrap();
    f.write(&mut fs, &[0x51; 13]).unwrap();
    f.close(&mut fs).unwrap();
    expected.extend_from_slice(&[0x51; 13]);
    let mut fs = mounted(fs.dev);
    assert_eq!(fs.read(&name).unwrap(), expected);
}

#[test]
fn unaligned_or_device_inaccessible_payload_uses_fallback_and_preserves_bytes() {
    for unaligned in [false, true] {
        for accessible in [false, true] {
            let mut fs = filesystem(&[]);
            fs.dev.direct_writes = accessible;
            let mut f = file(&mut fs, &[5], 8 * SECTOR, false);
            let mut storage = Aligned::<aligned::A4, _>([0; 8 * SECTOR + 4]);
            for (i, byte) in storage.iter_mut().enumerate() { *byte = (i % 251) as u8; }
            let start = usize::from(unaligned);
            let payload = &storage[start..start + 8 * SECTOR];
            f.write(&mut fs, payload).unwrap();
            if unaligned || !accessible {
                let range = storage.as_ptr() as usize..storage.as_ptr() as usize + storage.len();
                assert!(fs.dev.writes.iter().all(|&(_, _, pointer)| !range.contains(&pointer)));
                #[cfg(feature = "small-write-batches")]
                assert_eq!(fs.dev.writes.iter().map(|&(_, n, _)| n).collect::<Vec<_>>(), [1; 8]);
            }
            assert_eq!(read_back(&mut fs, &mut f), payload);
        }
    }
}

#[test]
fn direct_writes_split_at_fragmented_clusters_without_touching_neighbours() {
    let mut fs = filesystem(&[]);
    let mut f = file(&mut fs, &[5, 9], 2 * CLUSTER, true);
    f.seek(&mut fs, (CLUSTER - 2 * SECTOR) as u64).unwrap();
    let payload = Aligned::<aligned::A4, _>([0x73; 8 * SECTOR]);
    f.write(&mut fs, &payload[..]).unwrap();
    let first = (HEAP_SECTOR + (5 - 2) * CLUSTER / SECTOR + CLUSTER / SECTOR - 2) as u32;
    let second = (HEAP_SECTOR + (9 - 2) * CLUSTER / SECTOR) as u32;
    assert_eq!(fs.dev.writes, [
        (first, 2, payload.as_ptr() as usize),
        (second, 6, payload.as_ptr() as usize + 2 * SECTOR),
    ]);
    let mut expected = vec![0x5a; 2 * CLUSTER];
    expected[CLUSTER - 2 * SECTOR..CLUSTER + 6 * SECTOR].copy_from_slice(&payload[..]);
    assert_eq!(read_back(&mut fs, &mut f), expected);
    assert!(fs.dev.sectors[first as usize + 2..second as usize].iter().all(|b| b == &[0; SECTOR]));
}

#[test]
fn reserved_writes_do_not_rewrite_the_bitmap_and_checkpoint_replenishes() {
    let mut fs = filesystem(&[5, 6, 7, 8, 9, 10, 11, 12]);
    let mut f = fs.open("audio.flac", OpenOptions::new().create_new(true).write(true)).unwrap();
    f.preallocate(&mut fs, (2 * CLUSTER) as u64).unwrap();
    assert_eq!(f.details.data_length, (2 * CLUSTER) as u64);
    assert_eq!(f.details.valid_data_length, 0);
    let writes = fs.dev.bitmap_writes;
    let free = fs.allocator.free_cluster_count(&mut fs.dev, CLUSTERS as u32).unwrap();
    for _ in 0..8 { f.write(&mut fs, &[0x31; SECTOR]).unwrap(); }
    assert_eq!(fs.dev.bitmap_writes, writes);
    assert_eq!(fs.allocator.free_cluster_count(&mut fs.dev, CLUSTERS as u32).unwrap(), free);
    f.flush(&mut fs).unwrap();
    assert_eq!(f.details.valid_data_length, (8 * SECTOR) as u64);
    assert_eq!(f.details.data_length, (2 * CLUSTER + 8 * SECTOR) as u64);
    assert!(fs.dev.bitmap_writes > writes);
    // Discard the open file without close: both lengths/allocation survive remount.
    let mut fs = mounted(fs.dev);
    let mut f = fs.open("audio.flac", OpenOptions::new().read(true)).unwrap();
    assert_eq!(f.metadata().len(), (2 * CLUSTER + 8 * SECTOR) as u64);
    assert_eq!(read_back(&mut fs, &mut f), vec![0x31; 8 * SECTOR]);
}

#[test]
fn close_trims_reservations_and_reclaims_all_unused_clusters() {
    for fragmented in [false, true] {
        for length in [0, 37, CLUSTER, CLUSTER + 17] {
            let free: &[u32] = if fragmented { &[5, 6, 9, 10, 13, 14, 17, 18] }
                else { &[5, 6, 7, 8, 9, 10, 11, 12] };
            let mut fs = filesystem(free);
            let before = fs.allocator.free_cluster_count(&mut fs.dev, CLUSTERS as u32).unwrap();
            let options = OpenOptions::new().create_new(true).read(true).write(true);
            let mut f = fs.open("audio.flac", options).unwrap();
            f.preallocate(&mut fs, (3 * CLUSTER) as u64).unwrap();
            if fragmented { assert!(matches!(f.chain, StoredChain::Fat { .. })); }
            f.write(&mut fs, &vec![0x61; length]).unwrap();
            if length >= 42 {
                f.seek(&mut fs, 8).unwrap();
                f.write(&mut fs, &[0x42; 34]).unwrap();
            }
            // Includes early USER-button stop, empty preparation and aligned EOF.
            f.close(&mut fs).unwrap();
            let mut fs = mounted(fs.dev);
            assert_eq!(fs.allocator.free_cluster_count(&mut fs.dev, CLUSTERS as u32).unwrap(),
                before - length.div_ceil(CLUSTER) as u32);
            let mut f = fs.open("audio.flac", OpenOptions::new().read(true).write(true).append(true)).unwrap();
            assert_eq!(f.metadata().len(), length as u64);
            let mut expected = vec![0x61; length];
            if length >= 42 { expected[8..42].fill(0x42); }
            assert_eq!(read_back(&mut fs, &mut f), expected);
            f.seek(&mut fs, length as u64).unwrap();
            f.write(&mut fs, &[0x72; 13]).unwrap();
            f.close(&mut fs).unwrap();
            let mut fs = mounted(fs.dev);
            expected.extend_from_slice(&[0x72; 13]);
            assert_eq!(fs.read("audio.flac").unwrap(), expected);
        }
    }
}

#[test]
fn paired_checkpoint_header_rewrite_and_safe_close_leave_exact_sizes() {
    let mut fs = filesystem(&[5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
    let options = OpenOptions::new().create_new(true).write(true);
    let mut reference = fs.open("audio.flac", options.clone()).unwrap();
    reference.preallocate(&mut fs, (2 * CLUSTER) as u64).unwrap();
    let mut companion = fs.open("audio.CRCL", options).unwrap();
    companion.preallocate(&mut fs, CLUSTER as u64).unwrap();
    reference.write(&mut fs, &vec![0x11; CLUSTER + 17]).unwrap();
    companion.write(&mut fs, &[0x22; 53]).unwrap();
    reference.flush(&mut fs).unwrap();
    companion.flush(&mut fs).unwrap();
    reference.seek(&mut fs, 8).unwrap();
    reference.write(&mut fs, &[0x33; 34]).unwrap();
    reference.close(&mut fs).unwrap();
    companion.write(&mut fs, &[0x44; 52]).unwrap();
    companion.close(&mut fs).unwrap();
    let mut fs = mounted(fs.dev);
    let mut expected = vec![0x11; CLUSTER + 17];
    expected[8..42].fill(0x33);
    assert_eq!(fs.open("audio.flac", OpenOptions::new().read(true)).unwrap().metadata().len(), expected.len() as u64);
    assert_eq!(fs.read("audio.flac").unwrap(), expected);
    assert_eq!(fs.open("audio.CRCL", OpenOptions::new().read(true)).unwrap().metadata().len(), 105);
    let mut expected = vec![0x22; 53];
    expected.extend_from_slice(&[0x44; 52]);
    assert_eq!(fs.read("audio.CRCL").unwrap(), expected);
}

fn mounted(device: MemoryDevice) -> Fs {
    let mut fs = Fs::new(device);
    fs.is_mounted = true;
    fs.fs.cluster_count = CLUSTERS as u32;
    fs.fs.cluster_length = CLUSTER as u32;
    fs.fs.sectors_per_cluster = (CLUSTER / SECTOR) as u32;
    fs.fs.cluster_heap_offset = HEAP_SECTOR as u32;
    fs.fs.first_cluster_of_root_dir = 2;
    fs.upcase_table = Default::default();
    fs.fat.start_of_fat_sector = Some(FAT_SECTOR as u32);
    fs.allocator.bitmap.first_sector = BITMAP_SECTOR as u32;
    fs.allocator.bitmap.num_sectors = 1;
    fs
}

fn file(fs: &mut Fs, clusters: &[u32], len: usize, fat: bool) -> File {
    let first = clusters.first().copied().unwrap_or(NO_CLUSTER_ID);
    let mut flags = GeneralSecondaryFlags::AllocationPossible;
    let chain = if clusters.is_empty() {
        flags |= GeneralSecondaryFlags::NoFatChain;
        StoredChain::Empty
    } else if fat {
        for (i, &cluster) in clusters.iter().enumerate() {
            let next = clusters.get(i + 1).copied().unwrap_or(END_OF_CHAIN);
            let offset = cluster as usize * 4;
            fs.dev.sectors[FAT_SECTOR][offset..offset + 4].copy_from_slice(&next.to_le_bytes());
        }
        StoredChain::Fat {
            first,
            last: *clusters.last().unwrap(),
            cluster_count: clusters.len() as u32,
        }
    } else {
        flags |= GeneralSecondaryFlags::NoFatChain;
        StoredChain::Contiguous {
            first,
            cluster_count: clusters.len() as u32,
        }
    };
    for &cluster in clusters {
        let sector = HEAP_SECTOR + (cluster as usize - 2) * CLUSTER / SECTOR;
        for block in &mut fs.dev.sectors[sector..sector + CLUSTER / SECTOR] {
            block.fill(0x5a);
        }
    }
    File::new(
        &FileDetails {
            first_cluster: first,
            data_length: len as u64,
            valid_data_length: len as u64,
            attributes: FileAttributes::Archive,
            name: heapless::String::new(),
            location: Location::new(0, 0),
            flags,
            secondary_count: 2,
        },
        first,
        CLUSTER as u32,
        &OpenOptions::new().read(true).write(true),
        chain,
    )
}

fn read_back(fs: &mut Fs, file: &mut File) -> Vec<u8> {
    file.seek(fs, 0).unwrap();
    let mut data = Vec::new();
    file.read_to_end(fs, &mut data).unwrap();
    data
}

fn fat_links(fs: &mut Fs, first: u32) -> Vec<u32> {
    let mut chain = vec![first];
    while let Some(next) = fs
        .fat
        .next_cluster_in_fat_chain(*chain.last().unwrap(), &mut fs.dev)
        .unwrap()
    {
        assert!(!chain.contains(&next), "FAT cycle");
        chain.push(next);
    }
    chain
}

#[test]
fn seek_to_fragmented_eof_then_append_preserves_existing_data() {
    let mut fs = filesystem(&[14]);
    let mut f = file(&mut fs, &[5, 9, 13], 3 * CLUSTER, true);
    f.seek(&mut fs, (3 * CLUSTER) as u64).unwrap();
    assert_eq!(f.read(&mut fs, &mut [0; 8]).unwrap(), None);
    f.write(&mut fs, &[0x77; 37]).unwrap();
    assert_eq!(fat_links(&mut fs, 5), [5, 9, 13, 14]);
    let mut expected = vec![0x5a; 3 * CLUSTER];
    expected.extend_from_slice(&[0x77; 37]);
    assert_eq!(read_back(&mut fs, &mut f), expected);
}

#[test]
fn header_rewrite_does_not_allocate_or_change_chain() {
    for fat in [false, true] {
        for len in [2 * CLUSTER - 1, 2 * CLUSTER, 2 * CLUSTER + 1] {
            let clusters: &[u32] = match (fat, len > 2 * CLUSTER) {
                (false, false) => &[5, 6],
                (false, true) => &[5, 6, 7],
                (true, false) => &[5, 9],
                (true, true) => &[5, 9, 13],
            };
            let mut fs = filesystem(&[15, 16]);
            let mut f = file(&mut fs, clusters, len, fat);
            let free_before = fs
                .allocator
                .free_cluster_count(&mut fs.dev, CLUSTERS as u32)
                .unwrap();
            f.seek(&mut fs, 8).unwrap();
            f.write(&mut fs, &[0x33; 34]).unwrap();
            assert_eq!(
                fs.allocator
                    .free_cluster_count(&mut fs.dev, CLUSTERS as u32)
                    .unwrap(),
                free_before,
                "header rewrite allocated storage (fat={fat}, len={len})"
            );
            if fat {
                assert_eq!(fat_links(&mut fs, clusters[0]), clusters);
            } else {
                assert!(matches!(f.chain, StoredChain::Contiguous { .. }));
            }
            // Match StorageDriver::rewrite: restore EOF after patching.
            f.seek(&mut fs, len as u64).unwrap();
            let mut expected = vec![0x5a; len];
            expected[8..42].fill(0x33);
            assert_eq!(read_back(&mut fs, &mut f), expected);
        }
    }
}

#[test]
fn extending_overwrite_links_new_clusters_at_tail() {
    for fat in [false, true] {
        let clusters: &[u32] = if fat { &[5, 9] } else { &[5, 6] };
        let mut fs = filesystem(&[15, 16, 17]);
        let mut f = file(&mut fs, clusters, 2 * CLUSTER, fat);
        f.seek(&mut fs, 8).unwrap();
        let payload = vec![0x88; 2 * CLUSTER + 37];
        f.write(&mut fs, &payload).unwrap();
        let mut expected_chain = clusters.to_vec();
        expected_chain.push(15);
        assert_eq!(fat_links(&mut fs, 5), expected_chain);
        let mut expected = vec![0x5a; 8];
        expected.extend_from_slice(&payload);
        assert_eq!(read_back(&mut fs, &mut f), expected);
    }
}

#[test]
fn initial_write_spanning_fragmented_runs_keeps_every_cluster() {
    let mut fs = filesystem(&[5, 6, 9, 10, 13, 14]);
    let mut f = file(&mut fs, &[], 0, false);
    let payload: Vec<u8> = (0..5 * CLUSTER + 17).map(|i| (i % 251) as u8).collect();
    f.write(&mut fs, &payload).unwrap();
    assert_eq!(fat_links(&mut fs, 5), [5, 6, 9, 10, 13, 14]);
    assert_eq!(read_back(&mut fs, &mut f), payload);
}

#[test]
fn seek_boundary_inside_fragmented_file_reads_next_cluster() {
    let mut fs = filesystem(&[]);
    let mut f = file(&mut fs, &[5, 9, 13], 3 * CLUSTER, true);
    let sector = HEAP_SECTOR + (9 - 2) * CLUSTER / SECTOR;
    fs.dev.sectors[sector][..8].fill(0x44);
    f.seek(&mut fs, CLUSTER as u64).unwrap();
    let mut data = [0; 8];
    assert_eq!(f.read(&mut fs, &mut data).unwrap(), Some(8));
    assert_eq!(data, [0x44; 8]);
}

#[test]
fn paired_files_survive_header_rewrite_close_and_reopen_with_fresh_caches() {
    let mut fs = filesystem(&[5, 6, 7, 8, 9]);
    let options = OpenOptions::new().create_new(true).read(true).write(true);
    let mut reference = fs.open("audio.flac", options.clone()).unwrap();
    reference.write(&mut fs, &vec![0x11; CLUSTER]).unwrap();
    let mut sidecar = fs.open("audio.crcl", options).unwrap();
    sidecar.write(&mut fs, &vec![0x22; CLUSTER]).unwrap();
    reference.write(&mut fs, &vec![0x33; CLUSTER]).unwrap();
    assert!(matches!(reference.chain, StoredChain::Fat { .. }));
    reference.seek(&mut fs, 8).unwrap();
    reference.write(&mut fs, &[0x44; 34]).unwrap();
    reference.seek(&mut fs, (2 * CLUSTER) as u64).unwrap();
    reference.close(&mut fs).unwrap();
    sidecar.close(&mut fs).unwrap();

    // Discard every cache and rediscover the files from directory entries.
    let mut reopened = mounted(fs.dev);
    let mut expected = vec![0x11; CLUSTER];
    expected[8..42].fill(0x44);
    expected.extend_from_slice(&vec![0x33; CLUSTER]);
    assert_eq!(reopened.read("audio.flac").unwrap(), expected);
    assert_eq!(reopened.read("audio.crcl").unwrap(), vec![0x22; CLUSTER]);

    let mut reference = reopened
        .open("audio.flac", OpenOptions::new().write(true).append(true))
        .unwrap();
    reference.write(&mut reopened, &[0x55; 17]).unwrap();
    reference.close(&mut reopened).unwrap();
    let mut reopened = mounted(reopened.dev);
    expected.extend_from_slice(&[0x55; 17]);
    assert_eq!(reopened.read("audio.flac").unwrap(), expected);
    assert_eq!(reopened.read("audio.crcl").unwrap(), vec![0x22; CLUSTER]);
}

#[test]
fn failed_fat_seek_preserves_previous_cursor() {
    let mut fs = filesystem(&[]);
    let mut f = file(&mut fs, &[5, 9], 2 * CLUSTER, true);
    fs.dev.sectors[FAT_SECTOR][20..24].copy_from_slice(&END_OF_CHAIN.to_le_bytes());
    f.seek(&mut fs, 8).unwrap();
    let before = (f.cursor, f.current_cluster, f.remaining_bytes_in_cluster);
    assert!(matches!(
        f.seek(&mut fs, CLUSTER as u64 + 1),
        Err(ExFatError::EndOfFatChain)
    ));
    assert_eq!(
        (f.cursor, f.current_cluster, f.remaining_bytes_in_cluster),
        before
    );
    let mut data = [0; 8];
    assert_eq!(f.read(&mut fs, &mut data).unwrap(), Some(8));
    assert_eq!(data, [0x5a; 8]);
}

fn root_names(fs: &mut Fs) -> Vec<alloc::string::String> {
    let mut entries = fs.read_dir("/").unwrap();
    let mut names = Vec::new();
    while let Some(entry) = entries.next_entry(fs).unwrap() {
        names.push(entry.file_name());
    }
    names
}

#[test]
fn directory_end_marker_ignores_reserved_bytes_and_stale_storage() {
    let mut fs = filesystem(&[]);
    fs.dev.sectors[HEAP_SECTOR..HEAP_SECTOR + CLUSTER / SECTOR].fill([0xa5; SECTOR]);
    // Only EntryType is defined for an end marker. Its other bytes are reserved.
    fs.dev.sectors[HEAP_SECTOR][0] = 0;
    assert!(root_names(&mut fs).is_empty());
    fs.open("first", OpenOptions::new().create_new(true).write(true))
        .unwrap()
        .close(&mut fs)
        .unwrap();
    let mut reopened = mounted(fs.dev);
    assert_eq!(root_names(&mut reopened), ["first"]);
}

#[test]
fn directory_append_moves_end_marker_across_sector_boundary() {
    let mut fs = filesystem(&[]);
    fs.dev.sectors[HEAP_SECTOR + 1..HEAP_SECTOR + CLUSTER / SECTOR].fill([0xa5; SECTOR]);
    for index in 0..12 {
        let name = alloc::format!("file{index:02}");
        fs.open(&name, OpenOptions::new().create_new(true).write(true))
            .unwrap()
            .close(&mut fs)
            .unwrap();
    }
    let mut reopened = mounted(fs.dev);
    assert_eq!(
        root_names(&mut reopened),
        (0..12)
            .map(|i| alloc::format!("file{i:02}"))
            .collect::<Vec<_>>()
    );
    assert_eq!(reopened.dev.sectors[HEAP_SECTOR + 2][4 * 32], 0);
}

#[test]
fn directory_entry_set_crosses_fragmented_cluster_boundary() {
    let mut fs = filesystem(&[5, 9]);
    fs.fs.cluster_length = SECTOR as u32;
    fs.fs.sectors_per_cluster = 1;
    fs.dev.sectors[HEAP_SECTOR + 1].fill(0x5a); // Another file's cluster.
    for index in 0..12 {
        let name = alloc::format!("file{index:02}");
        fs.open(&name, OpenOptions::new().create_new(true).write(true))
            .unwrap()
            .close(&mut fs)
            .unwrap();
    }
    assert_eq!(fs.dev.sectors[HEAP_SECTOR + 1], [0x5a; SECTOR]);
    assert_eq!(fat_links(&mut fs, 2), [2, 5, 9]);
    let mut reopened = mounted(fs.dev);
    reopened.fs.cluster_length = SECTOR as u32;
    reopened.fs.sectors_per_cluster = 1;
    assert_eq!(
        root_names(&mut reopened),
        (0..12)
            .map(|i| alloc::format!("file{i:02}"))
            .collect::<Vec<_>>()
    );
}

#[test]
fn reusing_deleted_directory_entries_keeps_following_files() {
    let mut fs = filesystem(&[]);
    for name in ["first", "second"] {
        fs.open(name, OpenOptions::new().create_new(true).write(true))
            .unwrap()
            .close(&mut fs)
            .unwrap();
    }
    let mut fs = mounted(fs.dev);
    for offset in [0, 32, 64] {
        fs.dev.sectors[HEAP_SECTOR][offset] &= 0x7f;
    }
    fs.open("third", OpenOptions::new().create_new(true).write(true))
        .unwrap()
        .close(&mut fs)
        .unwrap();
    let mut reopened = mounted(fs.dev);
    assert_eq!(root_names(&mut reopened), ["third", "second"]);
}

#[test]
fn directory_cluster_references_are_checked_before_sector_arithmetic() {
    let fs = filesystem(&[]);
    for cluster in [0, 1, CLUSTERS as u32 + 2, u32::MAX] {
        assert!(
            matches!(fs.fs.get_heap_sector_id::<MemoryDevice, SECTOR>(cluster),
            Err(ExFatError::InvalidClusterId(value)) if value == cluster)
        );
    }
    assert_eq!(
        fs.fs.get_heap_sector_id::<MemoryDevice, SECTOR>(2).unwrap(),
        HEAP_SECTOR as u32
    );
}
