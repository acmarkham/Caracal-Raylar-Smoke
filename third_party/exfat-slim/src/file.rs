use aligned::Aligned;
use alloc::{string::String, vec::Vec};
use core::str::from_utf8;

use super::{
    BlockDevice,
    allocation::{AllocatedRun, StoredChain},
    bisync,
    directory_entry::{
        DirectoryEntryChain, FileAttributes, GeneralSecondaryFlags, Location, RAW_ENTRY_LEN,
        StreamExtensionDirEntry, update_checksum,
    },
    error::ExFatError,
    fat::END_OF_CHAIN,
    file_system::{ExFatResult, FileSystem},
    utils::split_path,
};
use crate::timestamp::Timestamp;

// Aligned caller buffers need no staging. Keep the existing default fallback
// for other targets; RAM-limited targets reuse one existing cache slot.
const WRITE_BATCH_BLOCKS: usize = if cfg!(feature = "small-write-batches") { 1 } else { 128 };
const DIRECT_WRITE_BLOCKS: usize = 128;

#[derive(Clone, Debug, Default)]
pub struct OpenOptions {
    pub read: bool,
    pub write: bool,
    pub append: bool,
    pub truncate: bool,
    pub create: bool,
    pub create_new: bool,
    /// UTC time to use if this open creates a new file or parent directory.
    pub timestamp: Option<Timestamp>,
}

pub(crate) const NO_CLUSTER_ID: u32 = 0;
pub(crate) const DEFAULT_TOUCHED_SECTORS: usize = 6;

impl OpenOptions {
    pub const fn new() -> Self {
        Self {
            read: false,
            write: false,
            append: false,
            truncate: false,
            create: false,
            create_new: false,
            timestamp: None,
        }
    }

    /// Set option for read access
    ///
    /// If read it true the file should be readable if opened
    pub const fn read(mut self, read: bool) -> Self {
        self.read = read;
        self
    }

    /// Set option for write access
    ///
    /// If write is true the file should be writable if opened
    pub const fn write(mut self, write: bool) -> Self {
        self.write = write;
        self
    }

    /// Sets the option for append mode
    ///
    /// If append is true then writes will append to a file instead of overwriting its contents
    /// Setting `.write(true).append(true)` has the same affect as only setting `.append(true)`
    /// This option does not create a file if it does not exist, use create or create_new for that
    pub const fn append(mut self, append: bool) -> Self {
        self.append = append;
        self
    }

    /// Sets the option to truncate the previous file
    ///
    /// If truncate is true, opening the file will truncate the file length to 0 if it already exists.
    /// The file must be opened with `.write(true)` for this to work.
    pub const fn truncate(mut self, truncate: bool) -> Self {
        self.truncate = truncate;
        self
    }

    /// Sets the option to create a new file or simply open it if it already exists
    ///
    /// In order for the file to be created either `.write(true)` or `.append(true)` must be used.
    /// Calling `.create()` without `.write()` or `append()` will return an error on open
    pub const fn create(mut self, create: bool) -> Self {
        self.create = create;
        self
    }

    /// Sets the option to create a new file and failing if it already exists
    ///
    /// In order for the file to be created either `.write(true)` or `.append(true)` must be used.
    /// If true `.create()` and `.truncate()` are ignored
    pub const fn create_new(mut self, create_new: bool) -> Self {
        self.create_new = create_new;
        self
    }

    pub const fn timestamp(mut self, timestamp: Option<Timestamp>) -> Self {
        self.timestamp = timestamp;
        self
    }
}

#[derive(Debug, Clone)]
pub(crate) struct FileDetails {
    pub first_cluster: u32,
    pub data_length: u64,
    pub valid_data_length: u64, // number of valid bytes in the file (reads past valid_data_length should return zeros)
    pub attributes: FileAttributes,
    pub name: heapless::String<1024>,
    pub location: Location,
    pub flags: GeneralSecondaryFlags,
    pub secondary_count: u8,
}

/// State needed by an open file. Names belong to directory entries: none of
/// the file I/O or public Metadata accessors uses their 1 KiB UTF-8 copy.
#[derive(Debug, Clone)]
pub(crate) struct FileMetadata {
    pub first_cluster: u32,
    pub data_length: u64,
    pub valid_data_length: u64,
    pub attributes: FileAttributes,
    pub location: Location,
    pub flags: GeneralSecondaryFlags,
    pub secondary_count: u8,
}

impl From<&FileDetails> for FileMetadata {
    fn from(details: &FileDetails) -> Self {
        Self {
            first_cluster: details.first_cluster,
            data_length: details.data_length,
            valid_data_length: details.valid_data_length,
            attributes: details.attributes,
            location: details.location,
            flags: details.flags,
            secondary_count: details.secondary_count,
        }
    }
}

#[cfg(feature = "defmt")]
impl defmt::Format for FileDetails {
    fn format(&self, f: defmt::Formatter) {
        defmt::write!(
            f,
            "FileDetails {{ first_cluster: {=u32}, data_length: {=u64}, valid_data_length: {=u64}, attributes: {}, location: {}, flags: {}, secondary_count: {=u8} }}",
            self.first_cluster,
            self.data_length,
            self.valid_data_length,
            self.attributes,
            self.location,
            self.flags,
            self.secondary_count,
        );
    }
}

#[derive(Debug)]
pub struct Metadata {
    pub(crate) details: FileMetadata,
}

#[allow(async_fn_in_trait)]
pub(crate) trait Touched {
    fn insert(&mut self, touched: TouchedSector);

    #[bisync]
    async fn flush<D, const SIZE: usize, const N: usize>(
        &mut self,
        fs: &mut FileSystem<D, SIZE, N>,
    ) -> ExFatResult<(), D, SIZE>
    where
        D: BlockDevice<SIZE>;
}

#[derive(Debug)]
pub(crate) struct FileDirty<const N: usize = DEFAULT_TOUCHED_SECTORS> {
    sectors: heapless::Vec<TouchedSector, N>,
    overflowed: bool,
    is_dir_entry_dirty: bool,
}

impl FileDirty {
    pub fn new() -> Self {
        Self {
            sectors: heapless::Vec::new(),
            overflowed: false,
            is_dir_entry_dirty: false,
        }
    }
}

#[derive(Debug)]
pub(crate) enum TouchedKind {
    Data,
    Fat,
    Bitmap,
    Dir,
    None,
}

impl Default for TouchedKind {
    fn default() -> Self {
        Self::None
    }
}

#[derive(Debug, Default)]
pub(crate) struct TouchedSector {
    kind: TouchedKind,
    sector: u32,
}

impl TouchedSector {
    pub fn new(kind: TouchedKind, sector: u32) -> Self {
        Self { kind, sector }
    }
}

impl<const NUM_SECTORS: usize> Touched for FileDirty<NUM_SECTORS> {
    fn insert(&mut self, touched: TouchedSector) {
        if self
            .sectors
            .iter()
            .find(|x| x.sector == touched.sector)
            .is_none()
        {
            if self.sectors.push(touched).is_err() {
                self.overflowed = true;
            }
        }
    }

    #[bisync]
    async fn flush<D, const SIZE: usize, const N: usize>(
        &mut self,
        fs: &mut FileSystem<D, SIZE, N>,
    ) -> ExFatResult<(), D, SIZE>
    where
        D: BlockDevice<SIZE>,
    {
        if self.overflowed {
            fs.fat.flush(&mut fs.dev).await?;
            fs.allocator.flush(&mut fs.dev).await?;
            fs.data_blocks.flush(&mut fs.dev).await?;
        } else {
            for item in &self.sectors {
                match item.kind {
                    TouchedKind::Bitmap => {
                        fs.allocator.flush_sector(&mut fs.dev, item.sector).await?
                    }
                    TouchedKind::Fat => fs.fat.flush_sector(&mut fs.dev, item.sector).await?,
                    TouchedKind::Data | TouchedKind::Dir => {
                        fs.data_blocks
                            .flush_sector(&mut fs.dev, item.sector)
                            .await?
                    }
                    TouchedKind::None => {
                        // ignore
                    }
                }
            }
        }

        self.sectors.clear();
        self.overflowed = false;
        self.is_dir_entry_dirty = false;
        Ok(())
    }
}

// TODO: add created and modified timestamps here
impl Metadata {
    /// Size of the file in bytes
    pub fn len(&self) -> u64 {
        self.details.data_length
    }

    /// Returns true if the file contains zero bytes
    pub fn is_empty(&self) -> bool {
        self.details.data_length == 0
    }

    /// Returns true if the metadata is for a directory
    pub fn is_dir(&self) -> bool {
        self.details.attributes.contains(FileAttributes::Directory)
    }

    /// Returns true if the metadata is for a file (aka archive)
    pub fn is_file(&self) -> bool {
        self.details.attributes.contains(FileAttributes::Archive)
    }
}

pub struct File {
    pub(crate) details: FileMetadata,
    current_cluster: u32,
    remaining_bytes_in_cluster: u32,
    cursor: u64,
    open_options: OpenOptions,
    chain: StoredChain,
    touched: FileDirty<DEFAULT_TOUCHED_SECTORS>,
    modified_timestamp: Option<Timestamp>,
    reservation_bytes: u64,
}

impl File {
    pub(crate) fn new(
        file_details: &FileDetails,
        cluster_id: u32,
        cluster_length: u32,
        open_options: &OpenOptions,
        chain: StoredChain,
    ) -> Self {
        let cursor = if open_options.append {
            file_details.valid_data_length
        } else {
            0
        };

        let remaining_bytes_in_cluster = match &chain {
            StoredChain::Empty => 0,
            _ => remaining_bytes_at_cursor(cursor, cluster_length),
        };

        Self {
            details: file_details.into(),
            current_cluster: cluster_id,
            remaining_bytes_in_cluster,
            cursor,
            open_options: open_options.clone(),
            chain,
            touched: FileDirty::new(),
            modified_timestamp: None,
            reservation_bytes: 0,
        }
    }

    /// Set the modified time for the next flush. Does not change creation time.
    pub fn set_modified_timestamp(&mut self, timestamp: Timestamp) {
        self.modified_timestamp = Some(timestamp);
        self.touched.is_dir_entry_dirty = true;
    }

    /// Gets the metadata about the file
    pub fn metadata(&self) -> Metadata {
        Metadata {
            details: self.details.clone(),
        }
    }

    /// Reserve a rolling window. DataLength owns all allocated clusters on disk;
    /// ValidDataLength remains the actual written prefix. Close removes the tail.
    #[bisync]
    pub async fn preallocate<D, const SIZE: usize, const N: usize>(
        &mut self, fs: &mut FileSystem<D, SIZE, N>, bytes: u64,
    ) -> ExFatResult<(), D, SIZE> where D: BlockDevice<SIZE> {
        if !self.open_options.write { return Err(ExFatError::WriteNotEnabled); }
        if bytes == 0 { return self.finish_preallocation(fs).await; }
        self.reservation_bytes = bytes;
        self.flush(fs).await
    }

    #[bisync]
    async fn reserve_to<D, const SIZE: usize, const N: usize>(
        &mut self, fs: &mut FileSystem<D, SIZE, N>, end: u64,
    ) -> ExFatResult<(), D, SIZE> where D: BlockDevice<SIZE> {
        let required = u32::try_from(end.div_ceil(fs.fs.cluster_length as u64))
            .map_err(|_| ExFatError::Unexpected("reservation exceeds u32 clusters"))?;
        let allocated = match self.chain {
            StoredChain::Empty => 0,
            StoredChain::Contiguous { cluster_count, .. } |
            StoredChain::Fat { cluster_count, .. } => cluster_count,
        };
        if required > allocated {
            self.allocate_clusters(fs, required - allocated).await?;
        }
        self.details.data_length = self.details.data_length.max(end);
        self.touched.is_dir_entry_dirty = true;
        Ok(())
    }

    /// Restore the written length and release every unused cluster before close.
    #[bisync]
    pub async fn finish_preallocation<D, const SIZE: usize, const N: usize>(
        &mut self, fs: &mut FileSystem<D, SIZE, N>,
    ) -> ExFatResult<(), D, SIZE> where D: BlockDevice<SIZE> {
        self.reservation_bytes = 0;
        let length = self.details.valid_data_length;
        let keep = length.div_ceil(fs.fs.cluster_length as u64) as u32;
        let old = self.chain.clone();
        let tail = match old {
            StoredChain::Empty => StoredChain::Empty,
            StoredChain::Contiguous { first, cluster_count } => {
                self.chain = if keep == 0 { StoredChain::Empty } else {
                    StoredChain::Contiguous { first, cluster_count: keep }
                };
                if cluster_count > keep { StoredChain::Contiguous {
                    first: first + keep, cluster_count: cluster_count - keep,
                }} else { StoredChain::Empty }
            }
            StoredChain::Fat { first, last, cluster_count } => {
                if keep == 0 {
                    self.chain = StoredChain::Empty;
                    old
                } else if keep < cluster_count {
                    let mut retained_last = first;
                    for _ in 1..keep {
                        retained_last = fs.fat.next_cluster_in_fat_chain(retained_last, &mut fs.dev)
                            .await?.ok_or(ExFatError::EndOfFatChain)?;
                    }
                    let tail_first = fs.fat.next_cluster_in_fat_chain(retained_last, &mut fs.dev)
                        .await?.ok_or(ExFatError::EndOfFatChain)?;
                    fs.fat.set(&mut fs.dev, &mut self.touched, retained_last, END_OF_CHAIN).await?;
                    self.chain = StoredChain::Fat { first, last: retained_last, cluster_count: keep };
                    StoredChain::Fat { first: tail_first, last, cluster_count: cluster_count - keep }
                } else { StoredChain::Empty }
            }
        };
        self.details.data_length = length;
        if keep == 0 {
            self.details.first_cluster = NO_CLUSTER_ID;
            self.details.flags.set(GeneralSecondaryFlags::NoFatChain, false);
        }
        self.touched.is_dir_entry_dirty = true;
        // Publish the shortened allocation before making its old tail reusable.
        self.flush(fs).await?;
        fs.allocator.free(&mut fs.dev, &mut self.touched, &mut fs.fat, &tail).await?;
        self.touched.flush(fs).await
    }

    #[bisync]
    pub async fn flush<D, const SIZE: usize, const N: usize>(
        &mut self,
        fs: &mut FileSystem<D, SIZE, N>,
    ) -> ExFatResult<(), D, SIZE>
    where
        D: BlockDevice<SIZE>,
    {
        if self.reservation_bytes != 0 {
            let end = self.details.valid_data_length.checked_add(self.reservation_bytes)
                .ok_or(ExFatError::Unexpected("reservation length overflow"))?;
            if end > self.details.data_length { self.reserve_to(fs, end).await?; }
        }
        // Commit audio, bitmap and FAT changes before publishing their lengths.
        // Preserve the directory-dirty flag across the dependency flush.
        let directory_dirty = self.touched.is_dir_entry_dirty;
        self.touched.flush(fs).await?;
        self.touched.is_dir_entry_dirty = directory_dirty;
        // check if we need to update the file directory entry
        if self.touched.is_dir_entry_dirty {
            // read dir entries for this file from disk
            let mut dir_entries = self.get_file_dir_entry_set(fs).await?;

            if let Some(timestamp) = self.modified_timestamp {
                let mut file_entry: super::directory_entry::FileDirEntry = (&dir_entries[0]).into();
                file_entry.set_modified_timestamp(timestamp);
                dir_entries[0] = file_entry.serialize();
            }

            // the stream ext is always the second entry
            let mut stream_ext: StreamExtensionDirEntry = (&dir_entries[1]).into();
            stream_ext.first_cluster = match &self.chain {
                StoredChain::Empty => NO_CLUSTER_ID,
                StoredChain::Contiguous {
                    first,
                    cluster_count: _cluster_count,
                } => *first,
                StoredChain::Fat {
                    first,
                    last: _last,
                    cluster_count: _cluster_count,
                } => *first,
            };
            stream_ext.data_length = self.details.data_length;
            stream_ext.valid_data_length = self.details.valid_data_length;
            stream_ext.general_secondary_flags = self.details.flags;

            // serialize the mutated stream ext back to the dir entry
            dir_entries[1].copy_from_slice(&stream_ext.serialize());

            // recalculate the file checksum and save back to appropriate dir entry
            update_checksum(&mut dir_entries);

            // write to disk - only the directory entries are written.
            fs.write_dir_entries_to_disk(self.details.location, &dir_entries, &mut self.touched)
                .await?;
        }

        self.touched.flush(fs).await?;

        Ok(())
    }

    #[bisync]
    pub async fn close<D, const SIZE: usize, const N: usize>(
        mut self,
        fs: &mut FileSystem<D, SIZE, N>,
    ) -> ExFatResult<(), D, SIZE>
    where
        D: BlockDevice<SIZE>,
    {
        if self.reservation_bytes != 0 {
            self.finish_preallocation(fs).await?;
        } else {
            self.flush(fs).await?;
        }
        Ok(())
    }

    /// Read bytes from file into buf and return the number of bytes read
    ///
    /// Read begins at the cursor position and ends at the lesser of the buf or file length
    #[bisync]
    pub async fn read<D, const SIZE: usize, const N: usize>(
        &mut self,
        fs: &mut FileSystem<D, SIZE, N>,
        buf: &mut [u8],
    ) -> ExFatResult<Option<usize>, D, SIZE>
    where
        D: BlockDevice<SIZE>,
    {
        fs.mount().await?;
        if !self.open_options.read {
            return Err(ExFatError::ReadNotEnabled);
        }

        let remainder_in_file = self.details.valid_data_length - self.cursor;

        // check for end of file
        if self.eof() {
            return Ok(None);
        }

        self.next_cluster_if_required(fs).await?;
        let cluster_id = self.current_cluster;
        let cluster_offset = self.get_cluster_offset(fs);
        let start_sector_id = fs.fs.get_heap_sector_id::<D, SIZE>(cluster_id)?;
        let sector_id = start_sector_id + cluster_offset / SIZE as u32;
        let sector_offset = cluster_offset as usize % SIZE;
        let remainder_in_sector = SIZE - sector_offset;

        // calculate max num bytes we can read
        let num_bytes = (remainder_in_sector as u64)
            .min(remainder_in_file)
            .min(buf.len() as u64) as usize;

        // read a single sector and copy the bytes into the user supplied buffer
        let slot = fs.data_blocks.read(sector_id, &mut fs.dev).await?;
        buf[..num_bytes]
            .copy_from_slice(&slot.as_slice()[sector_offset..sector_offset + num_bytes]);

        // update file read cursor position
        self.move_file_cursor::<D, SIZE>(num_bytes).await?;

        Ok(Some(num_bytes))
    }

    /// Read all bytes from file into the buffer, extending the buffer by the length of the file
    ///
    /// This behaves the same way the Rust std library equivalent function works
    /// If you only want the buf to contain file bytes then pass in an empty buf (length zero)
    /// If you pass in a non zero length buf the file bytes will be appended onto the end of the buf
    /// If you want to pass in preallocated memory then you are free to set the capacity of the buf passed in
    /// and the file will be copied from position 0 in the buf (if it is length 0)
    ///
    /// Exfat has the concept of valid_data_length which is less than or equal to data_length.
    /// If a zero length Vec is passed it will be extended to data_length size and the bytes between valid_data_length and data_length will contain zeros.
    #[bisync]
    pub async fn read_to_end<D, const SIZE: usize, const N: usize>(
        &mut self,
        fs: &mut FileSystem<D, SIZE, N>,
        buf: &mut Vec<u8>,
    ) -> ExFatResult<usize, D, SIZE>
    where
        D: BlockDevice<SIZE>,
    {
        fs.mount().await?;
        let len = self.details.valid_data_length as usize;
        let valid_len = self.details.valid_data_length as usize;

        // fill empty space with zeros
        let start = buf.len();
        buf.resize(buf.len() + len, 0);

        // reading in block size chunks from position 0 is the most efficient way to get data off the disk in one go
        // we can ignore the len returned from the read operation as a result
        // we are only interested in reading valid_data_length bytes as the rest are garbage and we return zeros instead (initialized above)
        let (blocks, remainder) = buf[start..start + valid_len].as_chunks_mut::<SIZE>();
        for block in blocks {
            self.read(fs, block.as_mut_slice()).await?;
        }
        self.read(fs, remainder).await?;

        Ok(len)
    }

    /// Read all bytes from file and interprets them as a utf8 encoded string
    #[bisync]
    pub async fn read_to_string<D, const SIZE: usize, const N: usize>(
        &mut self,
        fs: &mut FileSystem<D, SIZE, N>,
    ) -> ExFatResult<String, D, SIZE>
    where
        D: BlockDevice<SIZE>,
    {
        fs.mount().await?;

        // because multi byte characters may cross sector boundaries
        // I recon its safer to read the entire file into a buffer before decoding it
        let mut buf = Vec::new();
        let len = self.read_to_end(fs, &mut buf).await?;
        let decoded = from_utf8(&buf[..len])
            .map_err(|_| ExFatError::Utf8Error)?
            .into();
        Ok(decoded)
    }

    fn should_convert_to_fat_chain(&self, run: &AllocatedRun) -> bool {
        match &self.chain {
            StoredChain::Empty => false,
            StoredChain::Contiguous {
                first,
                cluster_count: len,
            } => {
                let no_fat_chain = self
                    .details
                    .flags
                    .contains(GeneralSecondaryFlags::NoFatChain);

                no_fat_chain && (first + len) != run.first_cluster
            }
            StoredChain::Fat {
                first: _first,
                last: _last,
                cluster_count: _len,
            } => false,
        }
    }

    #[bisync]
    async fn update_chain<D, const SIZE: usize, const N: usize>(
        &mut self,
        fs: &mut FileSystem<D, SIZE, N>,
        run: &AllocatedRun,
    ) -> ExFatResult<(), D, SIZE>
    where
        D: BlockDevice<SIZE>,
    {
        if matches!(self.chain, StoredChain::Empty) {
            self.details.flags.set(GeneralSecondaryFlags::NoFatChain, true);
        }
        if self.should_convert_to_fat_chain(run) {
            self.convert_file_to_fat_chain_if_required(fs).await?;
        }

        let has_fat_chain = !self
            .details
            .flags
            .contains(GeneralSecondaryFlags::NoFatChain);

        if has_fat_chain {
            // Allocation extends the chain, regardless of the current read/
            // write position (e.g. an overwrite that also extends the file).
            let mut cluster_id = match self.chain {
                StoredChain::Contiguous {
                    first,
                    cluster_count,
                } => first + cluster_count - 1,
                StoredChain::Fat { last, .. } => last,
                StoredChain::Empty => return Err(ExFatError::Unexpected("empty FAT chain")),
            };
            for cluster_next in run.first_cluster..run.first_cluster + run.cluster_count {
                fs.fat
                    .set(&mut fs.dev, &mut self.touched, cluster_id, cluster_next)
                    .await?;
                cluster_id = cluster_next;
            }

            // FAT entries in free clusters are allowed to contain stale data.
            // Always terminate an extended chain explicitly so reopening the
            // file cannot follow an old link into another file's allocation.
            fs.fat
                .set(&mut fs.dev, &mut self.touched, cluster_id, END_OF_CHAIN)
                .await?;
        }

        let old_chain = self.chain.clone();

        match old_chain {
            StoredChain::Empty => {
                // Keep the in-memory details coherent before the directory
                // entry is flushed. A later non-contiguous extension may need
                // to convert this allocation to a FAT chain first.
                self.details.first_cluster = run.first_cluster;
                self.chain = StoredChain::Contiguous {
                    first: run.first_cluster,
                    cluster_count: run.cluster_count,
                };
                self.current_cluster = run.first_cluster;
                self.remaining_bytes_in_cluster = fs.fs.cluster_length;
            }
            StoredChain::Contiguous {
                first,
                cluster_count,
            } => {
                if has_fat_chain {
                    self.chain = StoredChain::Fat {
                        first,
                        last: run.first_cluster + run.cluster_count - 1,
                        cluster_count: cluster_count + run.cluster_count,
                    };
                } else {
                    self.chain = StoredChain::Contiguous {
                        first,
                        cluster_count: cluster_count + run.cluster_count,
                    }
                }
            }
            StoredChain::Fat {
                first,
                last: _last,
                cluster_count,
            } => {
                self.chain = StoredChain::Fat {
                    first,
                    last: run.first_cluster + run.cluster_count - 1,
                    cluster_count: cluster_count + run.cluster_count,
                }
            }
        }
        Ok(())
    }

    #[bisync]
    async fn allocate_clusters<D, const SIZE: usize, const N: usize>(
        &mut self,
        fs: &mut FileSystem<D, SIZE, N>,
        mut cluster_count: u32,
    ) -> ExFatResult<(), D, SIZE>
    where
        D: BlockDevice<SIZE>,
    {
        loop {
            let run = fs
                .allocator
                .allocate(&mut fs.dev, &mut self.touched, &self.chain, cluster_count)
                .await?;
            self.update_chain(fs, &run).await?;
            cluster_count -= run.cluster_count;

            if cluster_count == 0 {
                return Ok(());
            }
        }
    }

    #[bisync]
    async fn next_cluster_if_required<D, const SIZE: usize, const N: usize>(
        &mut self,
        fs: &mut FileSystem<D, SIZE, N>,
    ) -> ExFatResult<(), D, SIZE>
    where
        D: BlockDevice<SIZE>,
    {
        if self.remaining_bytes_in_cluster == 0 {
            self.current_cluster = self.next_cursor_id(fs).await?;
            self.remaining_bytes_in_cluster = fs.fs.cluster_length;
        }

        Ok(())
    }

    /// Writes all bytes from buf into the file from the file cursor position
    ///
    /// This function will automatically increase the length of the file if necessary
    #[bisync]
    pub async fn write<D, const SIZE: usize, const N: usize>(
        &mut self,
        fs: &mut FileSystem<D, SIZE, N>,
        buf: &[u8],
    ) -> ExFatResult<(), D, SIZE>
    where
        D: BlockDevice<SIZE>,
    {
        if buf.len() == 0 {
            return Ok(());
        }

        fs.mount().await?;
        if !self.open_options.write {
            return Err(ExFatError::WriteNotEnabled);
        }

        let end = self
            .cursor
            .checked_add(buf.len() as u64)
            .ok_or(ExFatError::Unexpected("file length overflow"))?;
        let required_clusters = u32::try_from(end.div_ceil(fs.fs.cluster_length as u64))
            .map_err(|_| ExFatError::Unexpected("file cluster count exceeds u32"))?;
        let allocated_clusters = match self.chain {
            StoredChain::Empty => 0,
            StoredChain::Contiguous { cluster_count, .. }
            | StoredChain::Fat { cluster_count, .. } => cluster_count,
        };
        // A header rewrite uses existing allocation. Only bytes beyond the
        // allocated extent require clusters, even when EOF is cluster-aligned.
        if required_clusters > allocated_clusters {
            if self.reservation_bytes != 0 {
                self.reserve_to(fs, end.saturating_add(self.reservation_bytes)).await?;
                // A large write may cross a window before the timed checkpoint.
                self.flush(fs).await?;
            } else {
                self.allocate_clusters(fs, required_clusters - allocated_clusters).await?;
            }
        }
        self.update_data_length(buf.len());

        // write the first sector (could be partially full)
        self.next_cluster_if_required(fs).await?;
        let len = self.write_partial_sector(fs, buf).await?;

        // if there are still more bytes to write
        if len < buf.len() {
            let start_index = len;
            let (blocks, remainder) = buf[start_index..].as_chunks::<SIZE>();

            // DMA directly from caller-owned bytes only when both their layout
            // and the device's address constraints permit it. In particular,
            // word alignment alone does not make flash or a CPU stack DMA-safe.
            let alignment = core::mem::align_of::<Aligned<D::Align, [u8; SIZE]>>();
            let direct = core::mem::size_of::<Aligned<D::Align, [u8; SIZE]>>() == SIZE
                && blocks.as_ptr().align_offset(alignment) == 0
                && fs.dev.supports_direct_write(blocks.as_flattened());
            let mut block_index = 0;
            while block_index < blocks.len() {
                let mut batch_len = 0;
                let mut first_sector_id = 0;
                while block_index < blocks.len()
                    && batch_len < if direct { DIRECT_WRITE_BLOCKS } else { WRITE_BATCH_BLOCKS }
                {
                    self.next_cluster_if_required(fs).await?;
                    let sector_id = self.get_current_sector_id(fs)?;
                    if batch_len != 0 && sector_id != first_sector_id + batch_len as u32 {
                        break;
                    }
                    if batch_len == 0 {
                        first_sector_id = sector_id;
                    }
                    self.move_file_cursor::<D, SIZE>(SIZE).await?;
                    batch_len += 1;
                    block_index += 1;
                }
                if direct {
                    // The checked conversion borrows the original buffer until
                    // I/O completes; no aligned copy or ownership transfer.
                    let run = block_device_driver::slice_to_blocks::<D::Align, SIZE>(
                        blocks[block_index - batch_len..block_index].as_flattened(),
                    );
                    fs.data_blocks
                        .write_blocks(&mut fs.dev, first_sector_id, run)
                        .await?;
                } else {
                    #[cfg(feature = "small-write-batches")]
                    fs.data_blocks
                        .write_block_bytes(&mut fs.dev, first_sector_id, &blocks[block_index - batch_len])
                        .await?;
                    #[cfg(not(feature = "small-write-batches"))]
                    {
                        let mut staging: [Aligned<D::Align, [u8; SIZE]>; WRITE_BATCH_BLOCKS] =
                            core::array::from_fn(|_| Aligned([0u8; SIZE]));
                        for (target, source) in staging.iter_mut().zip(&blocks[block_index - batch_len..block_index]) {
                            target.copy_from_slice(source);
                        }
                        fs.data_blocks
                            .write_blocks(&mut fs.dev, first_sector_id, &staging[..batch_len])
                            .await?;
                    }
                }
            }

            // A preceding partial or full-sector write may have ended exactly
            // at a cluster boundary. Move into the newly allocated cluster
            // before writing the final partial sector.
            if !remainder.is_empty() {
                self.next_cluster_if_required(fs).await?;
                self.write_partial_sector(fs, remainder).await?;
            }
        }

        Ok(())
    }

    fn set_current_cluster<D, const SIZE: usize, const N: usize>(
        &mut self,
        cluster_id: u32,
        fs: &FileSystem<D, SIZE, N>,
    ) where
        D: BlockDevice<SIZE>,
    {
        self.current_cluster = cluster_id;
        self.remaining_bytes_in_cluster = fs.fs.cluster_length;
    }

    /// Seek to an offset, in bytes, in the file
    #[bisync]
    pub async fn seek<D, const SIZE: usize, const N: usize>(
        &mut self,
        fs: &mut FileSystem<D, SIZE, N>,
        cursor: u64,
    ) -> ExFatResult<(), D, SIZE>
    where
        D: BlockDevice<SIZE>,
    {
        fs.mount().await?;
        if cursor > self.details.valid_data_length {
            return Err(ExFatError::SeekOutOfRange);
        }

        // At a positive cluster boundary, retain the preceding cluster with
        // zero bytes remaining, just as sequential I/O does. EOF need not have
        // a successor; the next read/write advances only when it needs data.
        let num_clusters = (cursor.saturating_sub(1) / fs.fs.cluster_length as u64) as u32;
        let current_cluster = match self.chain {
            StoredChain::Empty => self.details.first_cluster,
            StoredChain::Contiguous {
                first,
                cluster_count: _cluster_count,
            } => first + num_clusters,
            StoredChain::Fat {
                first,
                last: _last,
                cluster_count: _cluster_count,
            } => {
                let mut cluster_id = first;
                for _ in 0..num_clusters {
                    match fs
                        .fat
                        .next_cluster_in_fat_chain(cluster_id, &mut fs.dev)
                        .await?
                    {
                        Some(cluster_id_next) => cluster_id = cluster_id_next,
                        None => return Err(ExFatError::EndOfFatChain),
                    }
                }

                cluster_id
            }
        };

        // Commit together so a failed FAT traversal leaves a usable cursor.
        self.set_current_cluster(current_cluster, fs);
        self.cursor = cursor;
        self.remaining_bytes_in_cluster = remaining_bytes_at_cursor(cursor, fs.fs.cluster_length);

        Ok(())
    }

    /// Copies a file from one file to another
    ///
    /// If directories in the to_path do not exist they will be created
    /// File attributes will also be copied but timestamps will be new
    #[bisync]
    pub(crate) async fn copy_to<D, const SIZE: usize, const N: usize>(
        &mut self,
        fs: &mut FileSystem<D, SIZE, N>,
        to_path: &str,
    ) -> ExFatResult<(), D, SIZE>
    where
        D: BlockDevice<SIZE>,
    {
        let (dir_path, file_or_dir_name) = split_path(to_path);
        let num_clusters = self.num_clusters(fs);

        let run = fs
            .allocator
            .find_free_clusters(&mut fs.dev, num_clusters)
            .await?;

        if run.cluster_count != num_clusters {
            unimplemented!("writing to a file using the fat chain is not yet supported")
        }

        // find directory or recursively create it if it does not already exist
        let mut directory = fs
            .get_or_create_directory(&mut self.touched, dir_path, None)
            .await?;

        let flags = GeneralSecondaryFlags::AllocationPossible | GeneralSecondaryFlags::NoFatChain;

        fs.create_file_dir_entry_at(
            file_or_dir_name,
            &mut directory,
            run.first_cluster,
            self.details.attributes,
            flags,
            self.details.valid_data_length,
            self.details.data_length,
            None,
        )
        .await?;

        fs.allocator
            .mark_allocated(&mut fs.dev, &mut self.touched, &run, true)
            .await?;

        let mut sector_id = fs.fs.get_heap_sector_id::<D, SIZE>(run.first_cluster)?;
        let mut buf = Aligned([0u8; SIZE]);

        while let Some(_len) = self.read(fs, buf.as_mut_slice()).await? {
            fs.dev
                .write(sector_id, &[buf])
                .await
                .map_err(ExFatError::Io)?;
            sector_id += 1;
        }

        Ok(())
    }

    fn update_data_length(&mut self, num_bytes: usize) {
        let valid_data_length =
            (self.cursor + num_bytes as u64).max(self.details.valid_data_length);
        self.details.data_length = valid_data_length.max(self.details.data_length);
        self.details.valid_data_length = valid_data_length;
        self.touched.is_dir_entry_dirty = true;
    }

    fn get_current_sector_id<D, const SIZE: usize, const N: usize>(
        &self,
        fs: &mut FileSystem<D, SIZE, N>,
    ) -> ExFatResult<u32, D, SIZE>
    where
        D: BlockDevice<SIZE>,
    {
        let cluster_offset_bytes = self.cursor % fs.fs.cluster_length as u64;
        let start_sector_id = fs.fs.get_heap_sector_id::<D, SIZE>(self.current_cluster)?;
        let sector_id = start_sector_id + cluster_offset_bytes as u32 / SIZE as u32;
        Ok(sector_id)
    }

    fn num_clusters<D, const SIZE: usize, const N: usize>(
        &self,
        fs: &mut FileSystem<D, SIZE, N>,
    ) -> u32
    where
        D: BlockDevice<SIZE>,
    {
        self.details
            .data_length
            .div_ceil(fs.fs.cluster_length as u64) as u32
    }

    /// helps to convert a file that had no_fat_chain to one with a fat chain
    #[bisync]
    async fn convert_file_to_fat_chain_if_required<D, const SIZE: usize, const N: usize>(
        &mut self,
        fs: &mut FileSystem<D, SIZE, N>,
    ) -> ExFatResult<(), D, SIZE>
    where
        D: BlockDevice<SIZE>,
    {
        if self
            .details
            .flags
            .contains(GeneralSecondaryFlags::NoFatChain)
        {
            // unset the no_fat_chain flag
            self.details
                .flags
                .set(GeneralSecondaryFlags::NoFatChain, false);
            self.touched.is_dir_entry_dirty = true;

            // `self.chain` is authoritative while a file is open. In
            // particular, a newly-created file may not have flushed its first
            // cluster into the directory entry yet, leaving the old details
            // value at NO_CLUSTER_ID (0). Using that stale value here causes a
            // FAT write for cluster 0 and trips Fat::set's validity assertion.
            let (first_cluster, cluster_count) = match self.chain {
                StoredChain::Contiguous {
                    first,
                    cluster_count,
                } => (first, cluster_count),
                StoredChain::Empty | StoredChain::Fat { .. } => {
                    return Err(ExFatError::Unexpected(
                        "FAT conversion requires a contiguous chain",
                    ));
                }
            };

            for cluster_id in first_cluster..first_cluster + cluster_count - 1 {
                fs.fat
                    .set(&mut fs.dev, &mut self.touched, cluster_id, cluster_id + 1)
                    .await?;
            }
        }

        Ok(())
    }

    #[bisync]
    async fn write_partial_sector<D, const SIZE: usize, const N: usize>(
        &mut self,
        fs: &mut FileSystem<D, SIZE, N>,
        buf: &[u8],
    ) -> ExFatResult<usize, D, SIZE>
    where
        D: BlockDevice<SIZE>,
    {
        if buf.is_empty() {
            return Ok(0);
        }

        let start_index = (self.cursor % SIZE as u64) as usize;
        let end_index = SIZE.min(start_index + buf.len());
        let sector_id = self.get_current_sector_id(fs)?;

        // for the first block, if the write does not start on a block boundary
        // we need to read the existing sector and add in the bit we want to write
        // for max efficiency the user should write in block size chunks
        if start_index > 0 || end_index < SIZE {
            let slot = fs.data_blocks.read_mut(sector_id, &mut fs.dev).await?;
            let len = end_index - start_index;
            slot.as_mut_slice()[start_index..end_index].copy_from_slice(&buf[..len]);
            self.touched
                .insert(TouchedSector::new(TouchedKind::Data, sector_id));
            self.move_file_cursor::<D, SIZE>(len).await?;
            return Ok(len);
        }

        Ok(0)
    }

    #[bisync]
    async fn get_file_dir_entry_set<D, const SIZE: usize, const N: usize>(
        &mut self,
        fs: &mut FileSystem<D, SIZE, N>,
    ) -> ExFatResult<heapless::Vec<[u8; RAW_ENTRY_LEN], 19>, D, SIZE>
    where
        D: BlockDevice<SIZE>,
    {
        let mut chain = DirectoryEntryChain::new_from_location(&self.details.location, &fs.fs);

        let mut counter = 0;

        let mut dir_entries = heapless::Vec::<_, 19>::new();

        // copy all directory entries for the file into a Vec
        while let Some((dir_entry, _location)) = chain.next(fs).await? {
            let mut entry = [0u8; RAW_ENTRY_LEN];
            entry.copy_from_slice(dir_entry);
            dir_entries.push(entry).map_err(|_| ExFatError::InvalidFileName { reason: "too many directory entries" })?;
            counter += 1;
            if counter == self.details.secondary_count + 1 {
                break;
            }
        }

        Ok(dir_entries)
    }

    fn get_cluster_offset<D, const SIZE: usize, const N: usize>(
        &self,
        fs: &mut FileSystem<D, SIZE, N>,
    ) -> u32
    where
        D: BlockDevice<SIZE>,
    {
        (self.cursor % fs.fs.cluster_length as u64) as u32
    }

    // end of file
    fn eof(&self) -> bool {
        self.cursor == self.details.data_length
    }

    #[bisync]
    async fn move_file_cursor<D, const SIZE: usize>(
        &mut self,
        num_bytes: usize,
    ) -> ExFatResult<(), D, SIZE>
    where
        D: BlockDevice<SIZE>,
    {
        let num_bytes = u32::try_from(num_bytes)
            .map_err(|_| ExFatError::Unexpected("cursor movement exceeds u32"))?;
        let remaining = self
            .remaining_bytes_in_cluster
            .checked_sub(num_bytes)
            .ok_or(ExFatError::Unexpected(
                "cursor movement crossed a cluster boundary",
            ))?;
        let cursor = self
            .cursor
            .checked_add(num_bytes as u64)
            .ok_or(ExFatError::Unexpected("file cursor overflow"))?;
        self.cursor = cursor;
        self.remaining_bytes_in_cluster = remaining;
        Ok(())
    }

    #[bisync]
    async fn next_cursor_id<D, const SIZE: usize, const N: usize>(
        &mut self,
        fs: &mut FileSystem<D, SIZE, N>,
    ) -> ExFatResult<u32, D, SIZE>
    where
        D: BlockDevice<SIZE>,
    {
        match self.chain {
            StoredChain::Empty => Err(ExFatError::EndOfFatChain),
            StoredChain::Contiguous {
                first,
                cluster_count,
            } => {
                let cursor_id = self.current_cluster + 1;
                if (first..first + cluster_count).contains(&cursor_id) {
                    Ok(cursor_id)
                } else {
                    Err(ExFatError::EndOfFatChain)
                }
            }
            StoredChain::Fat {
                first: _first,
                last: _last,
                cluster_count: _len,
            } => {
                match fs
                    .fat
                    .next_cluster_in_fat_chain(self.current_cluster, &mut fs.dev)
                    .await?
                {
                    Some(cluster_id) => Ok(cluster_id),
                    None => Err(ExFatError::EndOfFatChain),
                }
            }
        }
    }
}

fn remaining_bytes_at_cursor(cursor: u64, cluster_length: u32) -> u32 {
    let used = (cursor % cluster_length as u64) as u32;
    if cursor != 0 && used == 0 {
        0
    } else {
        cluster_length - used
    }
}

#[cfg(test)]
#[super::only_sync]
mod io_tests {
    include!("file_tests.rs");
}

#[cfg(test)]
mod tests {
    use super::remaining_bytes_at_cursor;
    #[cfg(not(feature = "small-write-batches"))]
    use super::WRITE_BATCH_BLOCKS;

    #[test]
    #[cfg(not(feature = "small-write-batches"))]
    fn write_batch_matches_64_kib_storage_window() {
        assert_eq!(WRITE_BATCH_BLOCKS * 512, 64 * 1024);
    }

    #[test]
    fn cursor_at_start_has_a_full_cluster_remaining() {
        assert_eq!(remaining_bytes_at_cursor(0, 32_768), 32_768);
    }

    #[test]
    fn cursor_inside_cluster_reports_bytes_to_boundary() {
        assert_eq!(remaining_bytes_at_cursor(100, 32_768), 32_668);
        assert_eq!(remaining_bytes_at_cursor(32_868, 32_768), 32_668);
    }

    #[test]
    fn positive_exact_cluster_boundary_requires_advancing() {
        assert_eq!(remaining_bytes_at_cursor(32_768, 32_768), 0);
        assert_eq!(remaining_bytes_at_cursor(65_536, 32_768), 0);
    }
}
