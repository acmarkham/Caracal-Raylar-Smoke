use aligned::Aligned;
use alloc::{string::String, vec::Vec};

use super::{
    BlockDevice,
    allocation::{AllocationBitmap, Allocator, StoredChain},
    bisync,
    boot_sector::BootSector,
    directory::{DirectoryIterator, ExactNameFilter, directory_list, get_leaf_file_entry},
    directory_entry::{
        AllocationBitmapDirEntry, DirectoryEntryChain, EntryType, FileAttributes, FileDirEntry,
        FileNameDirEntry, GeneralSecondaryFlags, Location, RAW_ENTRY_LEN, RawDirEntry,
        StreamExtensionDirEntry, UpcaseTableDirEntry, VolumeLabelDirEntry, is_end_of_directory,
        update_checksum,
    },
    error::ExFatError,
    fat::{END_OF_CHAIN, Fat},
    file::{
        File, FileDetails, FileDirty, NO_CLUSTER_ID, OpenOptions, Touched, TouchedKind,
        TouchedSector,
    },
    slot_cache::SlotCache,
    upcase_table::UpcaseTable,
    utils::{calc_dir_entry_set_len, encode_utf16_and_hash, split_path},
};
use crate::timestamp::Timestamp;

pub type ExFatResult<T, D, const SIZE: usize> =
    core::result::Result<T, ExFatError<<D as BlockDevice<SIZE>>::Error>>;

#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[derive(Debug, Clone)]
pub(crate) struct FileSystemDetails {
    pub cluster_count: u32,
    /// volume-relative sector offset of the cluster heap
    pub cluster_heap_offset: u32,

    /// volume-relative sector offset of the first FAT
    pub fat_offset: u32,

    /// number of sectors per cluster (64 is normal for an SD card of 8GB - that equates to 32KB per cluster)
    pub sectors_per_cluster: u32,

    /// number of bytes in a cluster
    pub cluster_length: u32,

    /// first cluster of root directory
    pub first_cluster_of_root_dir: u32,
}

impl FileSystemDetails {
    pub(crate) const fn empty() -> Self {
        Self {
            cluster_count: 0,
            cluster_heap_offset: 0,
            fat_offset: 0,
            sectors_per_cluster: 64,
            cluster_length: 32768,
            first_cluster_of_root_dir: 0,
        }
    }

    pub(crate) fn new(boot_sector: &BootSector) -> Self {
        let cluster_length = boot_sector.bytes_per_sector as u32 * boot_sector.sectors_per_cluster;
        Self {
            cluster_count: boot_sector.cluster_count,
            cluster_heap_offset: boot_sector.cluster_heap_offset,
            sectors_per_cluster: boot_sector.sectors_per_cluster,
            cluster_length,
            fat_offset: boot_sector.fat_offset,
            first_cluster_of_root_dir: boot_sector.first_cluster_of_root_dir,
        }
    }

    pub(crate) fn get_heap_sector_id<D, const SIZE: usize>(
        &self,
        cluster_id: u32,
    ) -> ExFatResult<u32, D, SIZE>
    where
        D: BlockDevice<SIZE>,
    {
        cluster_id
            .checked_sub(2)
            .filter(|&index| index < self.cluster_count)
            .and_then(|index| index.checked_mul(self.sectors_per_cluster))
            .and_then(|offset| self.cluster_heap_offset.checked_add(offset))
            .ok_or(ExFatError::InvalidClusterId(cluster_id))
    }
}

#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[derive(Debug)]
pub struct FileSystem<D, const SIZE: usize, const N: usize>
where
    D: BlockDevice<SIZE>,
{
    pub(crate) dev: D,
    pub(crate) is_mounted: bool,
    pub(crate) fs: FileSystemDetails,
    pub(crate) upcase_table: UpcaseTable,
    pub(crate) allocator: Allocator<D, SIZE, N>,
    pub(crate) fat: Fat<D, SIZE, N>,
    pub(crate) data_blocks: SlotCache<D, SIZE, N>,
}

pub(crate) struct FileSystemMetadata<const SIZE: usize> {
    details: FileSystemDetails,
    upcase_table: UpcaseTable,
    alloc_bitmap: AllocationBitmap<SIZE>,
}

pub(crate) struct DirectoryDetails {
    cluster_id: u32,
    file_details: Option<FileDetails>,
}

impl DirectoryDetails {
    fn root(cluster_id: u32) -> Self {
        Self {
            cluster_id,
            file_details: None,
        }
    }

    fn from_file(file_details: FileDetails) -> Self {
        Self {
            cluster_id: file_details.first_cluster,
            file_details: Some(file_details),
        }
    }
}

impl<D, const SIZE: usize, const N: usize> FileSystem<D, SIZE, N>
where
    D: BlockDevice<SIZE>,
{
    pub fn new(io: D) -> Self {
        let fs = FileSystemDetails::empty();
        let upcase_table = UpcaseTable::empty();
        let fat = Fat::new();
        let allocator = Allocator::new();
        let data_blocks: SlotCache<D, SIZE, N> = SlotCache::new();

        Self {
            dev: io,
            fs,
            upcase_table,
            is_mounted: false,
            fat,
            allocator,
            data_blocks,
        }
    }
}

impl<D, const SIZE: usize, const N: usize> FileSystem<D, SIZE, N>
where
    D: BlockDevice<SIZE>,
{
    /// Calling this is optional as the file system will be automatically mounted upon first use if it is not already mounted
    /// Reads the boot sector using the block device and initializes the file system returning an instance of it
    #[bisync]
    pub async fn mount(&mut self) -> ExFatResult<(), D, SIZE> {
        if self.is_mounted {
            return Ok(());
        }

        let FileSystemMetadata {
            details,
            upcase_table,
            alloc_bitmap,
        } = read_file_system_metadata(&mut self.dev).await?;
        self.fat.start_of_fat_sector = Some(details.fat_offset);
        self.fs = details;
        self.allocator.bitmap.first_sector = self
            .fs
            .get_heap_sector_id::<D, SIZE>(alloc_bitmap.first_cluster)?;
        self.allocator.bitmap.num_sectors = alloc_bitmap.num_sectors;
        self.upcase_table = upcase_table;
        self.is_mounted = true;
        Ok(())
    }

    #[bisync]
    pub async fn open(&mut self, path: &str, options: OpenOptions) -> ExFatResult<File, D, SIZE> {
        self.mount().await?;

        // attempt to get the file details
        let file_details = self
            .find_file_or_directory(path, Some(FileAttributes::Archive))
            .await;

        // get file details or create if required
        let file_details = match file_details {
            Ok(mut file_details) => {
                if options.create_new {
                    return Err(ExFatError::AlreadyExists);
                }

                if options.truncate {
                    self.truncate_file(&mut file_details, 0).await?;
                }

                file_details
            }
            Err(ExFatError::FileNotFound) => {
                if options.create || options.create_new {
                    self.create_file(path, options.timestamp).await?
                } else {
                    return Err(ExFatError::FileNotFound);
                }
            }
            Err(e) => return Err(e),
        };

        let chain = self.get_stored_chain(&file_details).await?;
        let cluster_id = if options.append {
            match &chain {
                StoredChain::Empty => file_details.first_cluster,
                StoredChain::Contiguous {
                    first,
                    cluster_count,
                } => first + cluster_count - 1,
                StoredChain::Fat {
                    first: _first,
                    last,
                    cluster_count: _cluster_count,
                } => *last,
            }
        } else {
            file_details.first_cluster
        };

        Ok(File::new(
            &file_details,
            cluster_id,
            self.fs.cluster_length,
            &options,
            chain,
        ))
    }

    /// Returns true if the file or directory exists
    ///
    /// Symbolic link following is not supported
    #[bisync]
    pub async fn exists(&mut self, path: &str) -> ExFatResult<bool, D, SIZE> {
        self.mount().await?;

        match self.find_file_or_directory(path, None).await {
            Ok(_file) => Ok(true),
            Err(ExFatError::FileNotFound) => Ok(false),
            Err(ExFatError::DirectoryNotFound) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Reads the entire contents of the file into a byte vector
    ///
    /// Supports nested paths
    #[bisync]
    pub async fn read(&mut self, path: &str) -> ExFatResult<Vec<u8>, D, SIZE> {
        self.mount().await?;
        let options = OpenOptions::new().read(true);
        let mut file = self.open(path, options).await?;
        //let mut file = self.with_options().read(true).open(path).await?;
        let mut buf = Vec::new();
        file.read_to_end(self, &mut buf).await?;
        Ok(buf)
    }

    /// Reads the entire contents of the file into a string
    ///
    /// Supports nested paths
    #[bisync]
    pub async fn read_to_string(&mut self, path: &str) -> ExFatResult<String, D, SIZE> {
        self.mount().await?;
        let options = OpenOptions::new().read(true);
        let mut file = self.open(path, options).await?;
        file.read_to_string(self).await
    }

    /// Returns an iterator over the entries in a directory
    ///
    /// Supports nested paths
    #[bisync]
    pub async fn read_dir(&mut self, path: &str) -> ExFatResult<DirectoryIterator<SIZE>, D, SIZE> {
        self.mount().await?;
        directory_list(self, path).await
    }

    /// Deletes a file
    ///
    /// Returns an error if the file does not exist or something else failed
    #[bisync]
    pub async fn remove_file(&mut self, path: &str) -> ExFatResult<(), D, SIZE> {
        self.mount().await?;
        let file_details = self
            .find_file_inner(path, Some(FileAttributes::Archive))
            .await?;
        self.delete_inner(&file_details).await?;
        Ok(())
    }

    /// Creates a directory recursively
    ///
    /// The dir path can be nested
    #[bisync]
    pub async fn create_directory(&mut self, path: &str) -> ExFatResult<(), D, SIZE> {
        self.create_directory_at(path, None).await
    }

    /// Creates a directory, recording UTC time on newly created components.
    #[bisync]
    pub async fn create_directory_at(
        &mut self,
        path: &str,
        timestamp: Option<Timestamp>,
    ) -> ExFatResult<(), D, SIZE> {
        self.mount().await?;
        let mut touched = FileDirty::new();

        // find directory or recursively create it if it does not already exist
        let _cluster_id = self
            .get_or_create_directory(&mut touched, path, timestamp)
            .await?;

        touched.flush(self).await?;
        Ok(())
    }

    /// Copies a file from one file to another
    ///
    /// If directories in the to_path do not exist they will be created
    /// File attributes will also be copied but timestamps will be new
    #[bisync]
    pub async fn copy(&mut self, from_path: &str, to_path: &str) -> ExFatResult<(), D, SIZE> {
        self.mount().await?;
        if from_path == to_path {
            return Err(ExFatError::InvalidFileName {
                reason: "cannot copy file to the same exact location",
            });
        }
        let options = OpenOptions::new().read(true);
        let mut file = self.open(from_path, options).await?;
        file.copy_to(self, to_path).await?;
        Ok(())
    }

    /// Rename a file or folder (also know as `move`)
    ///
    /// The from_path is the old file or directory path (including all sub directories)
    /// The to_path is the new file or directory path (including all sub directories)
    /// If the file or directory changes parent directories then this is considered to be a file move, otherwise a rename
    /// If the to_path contains directories that don't yet exist they will be created.
    #[bisync]
    pub async fn rename(&mut self, from_path: &str, to_path: &str) -> ExFatResult<(), D, SIZE> {
        self.mount().await?;
        // in exFAT a directory cannot have a directory and file with the same name in it so no need to filter here
        let file_details = self.find_file_inner(from_path, None).await?;

        // mark dir entries as free
        let mut freed_dir_entries = Vec::with_capacity(1 + file_details.secondary_count as usize);
        for _ in 0..freed_dir_entries.capacity() {
            let mut dir_entry = [0u8; RAW_ENTRY_LEN];
            Self::mark_dir_entry_free(&mut dir_entry);
            freed_dir_entries.push(dir_entry);
        }

        let (dir_path, file_or_dir_name) = split_path(to_path);

        let mut touched = FileDirty::new();
        self.write_dir_entries_to_disk(file_details.location, &freed_dir_entries, &mut touched)
            .await?;

        // find directory or recursively create it if it does not already exist
        let mut directory = self
            .get_or_create_directory(&mut touched, dir_path, None)
            .await?;

        self.create_file_dir_entry_at(
            file_or_dir_name,
            &mut directory,
            file_details.first_cluster,
            file_details.attributes,
            file_details.flags,
            file_details.valid_data_length,
            file_details.data_length,
            None,
        )
        .await?;

        touched.flush(self).await?;

        Ok(())
    }

    /// Removes an empty directory
    ///
    /// Will return an error if the directory does not exist or is not empty
    #[bisync]
    pub async fn remove_dir(&mut self, path: &str) -> ExFatResult<(), D, SIZE> {
        self.mount().await?;
        let file_details = self
            .find_file_inner(path, Some(FileAttributes::Directory))
            .await?;
        self.delete_inner(&file_details).await?;
        Ok(())
    }

    /// Writes the entire contents to a file.
    ///
    /// The file will be overwritten if it already exists.
    /// This function will create any directories in the path that do not already exist.
    /// Relative paths are not supported.
    #[bisync]
    pub async fn write(
        &mut self,
        path: &str,
        contents: impl AsRef<[u8]>,
    ) -> ExFatResult<(), D, SIZE> {
        self.mount().await?;
        let options = OpenOptions::new().create(true).truncate(true).write(true);
        let mut file = self.open(path, options).await?;
        file.write(self, contents.as_ref()).await?;
        file.close(self).await?;
        Ok(())
    }

    #[bisync]
    pub(crate) async fn get_stored_chain(
        &mut self,
        file_details: &FileDetails,
    ) -> ExFatResult<StoredChain, D, SIZE> {
        let no_fat_chain = file_details
            .flags
            .contains(GeneralSecondaryFlags::NoFatChain);
        let cluster_count = file_details
            .data_length
            .div_ceil(self.fs.cluster_length as u64) as u32;
        let is_empty = file_details.first_cluster == NO_CLUSTER_ID;

        let chain = if is_empty {
            StoredChain::Empty
        } else if no_fat_chain {
            StoredChain::Contiguous {
                first: file_details.first_cluster,
                cluster_count,
            }
        } else {
            let last = self
                .get_cluster_id_at(file_details.data_length, &file_details)
                .await?;
            StoredChain::Fat {
                first: file_details.first_cluster,
                last,
                cluster_count,
            }
        };

        Ok(chain)
    }

    #[bisync]
    pub(crate) async fn find_file_or_directory(
        &mut self,
        path: &str,
        file_attributes: Option<FileAttributes>,
    ) -> ExFatResult<FileDetails, D, SIZE> {
        let file_details = self.find_file_inner(path, file_attributes).await?;
        Ok(file_details)
    }

    // TODO: figure out visibility (pub or private)
    #[bisync]
    pub(crate) async fn find_file_inner(
        &mut self,
        path: &str,
        file_attributes: Option<FileAttributes>,
    ) -> ExFatResult<FileDetails, D, SIZE> {
        match get_leaf_file_entry(self, path, file_attributes).await? {
            Some(file_details) => Ok(file_details),
            None => Err(ExFatError::FileNotFound),
        }
    }

    /// Sets a file to length specified and allocates or frees up all the clusters linked to the file
    /// If length is set to zero then only the first cluster in the file will be allocated.
    #[bisync]
    pub(crate) async fn truncate_file(
        &mut self,
        file_details: &mut FileDetails,
        length: u64,
    ) -> ExFatResult<(), D, SIZE> {
        // TODO: support length greater than 0 for preallocated files
        if length > 0 {
            unimplemented!("length greater than 0 not yet supported")
        }

        let mut chain = DirectoryEntryChain::new_from_location(&file_details.location, &self.fs);
        let mut counter = 0;
        let mut dir_entries = Vec::with_capacity(file_details.secondary_count as usize + 1);

        // copy all directory entries for the file into a Vec
        while let Some((dir_entry, _location)) = chain.next(self).await? {
            let mut entry = [0u8; RAW_ENTRY_LEN];
            entry.copy_from_slice(dir_entry);
            dir_entries.push(entry);
            counter += 1;
            if counter == file_details.secondary_count + 1 {
                break;
            }
        }

        // set file length to 0
        file_details.data_length = length;
        file_details.valid_data_length = file_details.valid_data_length.min(length);
        let mut stream_ext: StreamExtensionDirEntry = (&dir_entries[1]).into();
        stream_ext.data_length = file_details.data_length;
        stream_ext.valid_data_length = file_details.valid_data_length;
        dir_entries[1].copy_from_slice(&stream_ext.serialize());

        let mut touched = FileDirty::new();

        // mark all clusters as free
        let chain = self.get_stored_chain(file_details).await?;
        self.allocator
            .free(&mut self.dev, &mut touched, &mut self.fat, &chain)
            .await?;

        // calculate and update the set_checksum field
        update_checksum(&mut dir_entries);

        // write to disk - only the directory entries are written.
        // the data the file points to is left as is (but is free to be overwritten)
        self.write_dir_entries_to_disk(file_details.location, &dir_entries, &mut touched)
            .await?;

        touched.flush(self).await?;

        Ok(())
    }

    #[bisync]
    pub(crate) async fn create_file(
        &mut self,
        path: &str,
        timestamp: Option<Timestamp>,
    ) -> ExFatResult<FileDetails, D, SIZE> {
        let (dir_path, file_or_dir_name) = split_path(path);
        let mut touched = FileDirty::new();

        // find directory or recursively create it if it does not already exist
        let mut directory = self
            .get_or_create_directory(&mut touched, dir_path, timestamp)
            .await?;
        let flags = GeneralSecondaryFlags::AllocationPossible | GeneralSecondaryFlags::NoFatChain;

        let attributes = FileAttributes::Archive;
        let first_cluster = NO_CLUSTER_ID; // sentinel value for no allocation
        let file_details = self
            .create_file_dir_entry_at(
                file_or_dir_name,
                &mut directory,
                first_cluster,
                attributes,
                flags,
                0,
                0,
                timestamp,
            )
            .await?;

        touched.flush(self).await?;

        Ok(file_details)
    }

    #[bisync]
    pub(crate) async fn get_or_create_directory(
        &mut self,
        touched: &mut impl Touched,
        path: &str,
        timestamp: Option<Timestamp>,
    ) -> ExFatResult<DirectoryDetails, D, SIZE> {
        let mut names = path_to_iter(path).peekable();
        let mut directory = DirectoryDetails::root(self.fs.first_cluster_of_root_dir);

        while let Some(dir_name) = names.next() {
            let is_last = names.peek().is_none();

            let filter = ExactNameFilter::new(
                dir_name,
                &self.upcase_table,
                Some(FileAttributes::Directory),
            );
            let mut entries = DirectoryEntryChain::new(directory.cluster_id, &self.fs);
            let file_details = entries.next_file_entry(self, &filter).await?;

            match file_details {
                Some(file_details) => {
                    // directory already exists
                    directory = DirectoryDetails::from_file(file_details);
                }
                None => {
                    // directory does not exist, create it
                    let run = self.allocator.find_free_clusters(&mut self.dev, 1).await?;
                    self.allocator
                        .mark_allocated(&mut self.dev, touched, &run, true)
                        .await?;

                    // Do not expose stale entries from the cluster's previous use.
                    // Clearing the FAT entry also makes a later chain extension safe.
                    self.fat
                        .set(&mut self.dev, touched, run.first_cluster, NO_CLUSTER_ID)
                        .await?;
                    self.zero_cluster(run.first_cluster).await?;

                    let file_details = self
                        .create_file_dir_entry_at(
                            dir_name,
                            &mut directory,
                            run.first_cluster,
                            FileAttributes::Directory,
                            GeneralSecondaryFlags::AllocationPossible
                                | GeneralSecondaryFlags::NoFatChain,
                            self.fs.cluster_length as u64,
                            self.fs.cluster_length as u64,
                            timestamp,
                        )
                        .await?;

                    directory = DirectoryDetails::from_file(file_details);
                }
            }

            if is_last {
                return Ok(directory);
            }
        }

        // return the root directory cluster
        Ok(directory)
    }

    // assume that the file dir entry does NOT already exist
    // TODO: this is a fairly dangerous assumption, try to enforce it without redundant checks
    // assume that name is valid
    #[allow(clippy::too_many_arguments)]
    #[bisync]
    pub(crate) async fn create_file_dir_entry_at(
        &mut self,
        name: &str,
        directory: &mut DirectoryDetails,
        first_cluster: u32, // the directory or file that this entry points to
        file_attributes: FileAttributes,
        stream_ext_flags: GeneralSecondaryFlags,
        valid_data_length: u64,
        data_length: u64,
        timestamp: Option<Timestamp>,
    ) -> ExFatResult<FileDetails, D, SIZE> {
        let (utf16_name, name_hash) =
            encode_utf16_and_hash(name, &self.upcase_table).ok_or(ExFatError::InvalidFileName {
                reason: "filename exceeds 255 UTF-16 units",
            })?;
        let dir_entry_set_len = calc_dir_entry_set_len(&utf16_name);
        let (location, end_marker) = self
            .find_empty_dir_entry_set(directory, dir_entry_set_len)
            .await?;
        let mut dir_entries: heapless::Vec<RawDirEntry, 19> = heapless::Vec::new();

        let secondary_count = dir_entry_set_len as u8 - 1;

        // write file directory entry set
        let file = FileDirEntry::new(secondary_count, file_attributes, timestamp);
        dir_entries
            .push(file.serialize())
            .map_err(|_| ExFatError::InvalidFileName {
                reason: "directory entry overflow",
            })?;

        // write stream extension directory entry
        let stream_ext = StreamExtensionDirEntry {
            general_secondary_flags: stream_ext_flags,
            name_length: utf16_name.len() as u8,
            name_hash,
            valid_data_length,
            first_cluster,
            data_length,
        };
        dir_entries
            .push(stream_ext.serialize())
            .map_err(|_| ExFatError::InvalidFileName {
                reason: "directory entry overflow",
            })?;

        // write file name directory entries chunked by 15 characters
        let (chunks, remainder) = utf16_name.as_chunks::<15>();
        for chunk in chunks {
            let file_name = FileNameDirEntry {
                general_secondary_flags: GeneralSecondaryFlags::empty(),
                file_name: *chunk,
            };
            dir_entries
                .push(file_name.serialize())
                .map_err(|_| ExFatError::InvalidFileName {
                    reason: "directory entry overflow",
                })?;
        }
        if !remainder.is_empty() {
            // any file name ness than 15 characters gets zeros after the name
            let mut file_name = FileNameDirEntry {
                general_secondary_flags: GeneralSecondaryFlags::empty(),
                file_name: [0u16; 15],
            };
            file_name.file_name[..remainder.len()].copy_from_slice(remainder);
            dir_entries
                .push(file_name.serialize())
                .map_err(|_| ExFatError::InvalidFileName {
                    reason: "directory entry overflow",
                })?;
        }

        // calculate and update the set_checksum field
        update_checksum(&mut dir_entries);

        // write to disk
        let mut touched = FileDirty::new();
        if let Some(end_marker) = end_marker {
            // A quick format need not clear storage beyond the first end marker.
            // Persist its replacement before publishing entries over the old one,
            // including when the next marker lies in a different sector.
            self.write_dir_entries_to_disk(end_marker, &[[0; RAW_ENTRY_LEN]], &mut touched)
                .await?;
            touched.flush(self).await?;
        }
        self.write_dir_entries_to_disk(location, &dir_entries, &mut touched)
            .await?;
        touched.flush(self).await?;

        let mut bounded_name = heapless::String::<1024>::new();
        bounded_name
            .push_str(name)
            .map_err(|_| ExFatError::InvalidFileName {
                reason: "decoded filename exceeds capacity",
            })?;
        let file_details = FileDetails {
            attributes: file_attributes,
            data_length,
            valid_data_length,
            first_cluster,
            flags: stream_ext_flags,
            location,
            name: bounded_name,
            secondary_count,
        };
        Ok(file_details)
    }

    #[bisync]
    pub async fn space_info(&mut self) -> ExFatResult<(u64, u64, u32), D, SIZE> {
        self.mount().await?;
        let free = self
            .allocator
            .free_cluster_count(&mut self.dev, self.fs.cluster_count)
            .await?;
        let cluster = self.fs.cluster_length;
        Ok((
            u64::from(self.fs.cluster_count) * u64::from(cluster),
            u64::from(free) * u64::from(cluster),
            cluster,
        ))
    }

    pub fn unmount(self) -> D {
        self.dev
    }

    #[inline(always)]
    fn mark_dir_entry_free(dir_entry: &mut [u8; RAW_ENTRY_LEN]) {
        dir_entry[0] = 0x01;
    }

    #[bisync]
    async fn get_cluster_id_at(
        &mut self,
        cursor: u64,
        file_details: &FileDetails,
    ) -> ExFatResult<u32, D, SIZE> {
        if cursor == 0 {
            return Ok(file_details.first_cluster);
        }

        let steps_to_last_cluster = steps_to_last_cluster(cursor, self.fs.cluster_length);

        if file_details
            .flags
            .contains(GeneralSecondaryFlags::NoFatChain)
        {
            let cluster_id = file_details.first_cluster + steps_to_last_cluster;
            Ok(cluster_id)
        } else {
            let mut cluster_id = file_details.first_cluster;
            for _ in 0..steps_to_last_cluster {
                if let Some(x) = self
                    .fat
                    .next_cluster_in_fat_chain(cluster_id, &mut self.dev)
                    .await?
                {
                    cluster_id = x;
                } else {
                    return Err(ExFatError::EndOfFatChain);
                }
            }
            Ok(cluster_id)
        }
    }

    #[bisync]
    async fn confirm_has_no_children(
        &mut self,
        file_details: &FileDetails,
    ) -> ExFatResult<(), D, SIZE> {
        if file_details.attributes.contains(FileAttributes::Directory) {
            let mut reader = DirectoryEntryChain::new(file_details.first_cluster, &self.fs);

            while let Some((dir_entry, _location)) = reader.next(self).await? {
                let entry_type_val = dir_entry[0];
                match EntryType::from(entry_type_val) {
                    EntryType::UnusedOrEndOfDirectory => {
                        // TODO: consider checking for end of directory
                        // as this cluster may contain junk from previous use after the end of directory marker
                        continue;
                    }
                    _ => return Err(ExFatError::DirectoryNotEmpty),
                }
            }
        }

        Ok(())
    }

    // the only difference between deleting a file and a directory is that we must
    // first check tha the directory is empty.
    #[bisync]
    async fn delete_inner(&mut self, file_details: &FileDetails) -> ExFatResult<(), D, SIZE> {
        self.confirm_has_no_children(file_details).await?;
        let mut touched = FileDirty::new();

        // TODO: if this is no-fat-chain then don't use the FAT
        let chain = self.get_stored_chain(file_details).await?;
        self.allocator
            .free(&mut self.dev, &mut touched, &mut self.fat, &chain)
            .await?;

        let mut sector_id = file_details.location.sector_id;
        let dir_entry_offset = file_details.location.dir_entry_offset;

        let mut count = None;
        let mut from = dir_entry_offset;
        loop {
            let slot = self.data_blocks.read_mut(sector_id, &mut self.dev).await?;
            let (dir_entries, _remainder) = slot.as_mut_slice().as_chunks_mut::<RAW_ENTRY_LEN>();

            let count = count.get_or_insert_with(|| {
                let file_dir_entry = FileDirEntry::from(&dir_entries[dir_entry_offset]);
                file_dir_entry.secondary_count as usize
            });

            let to = (from + *count).min(dir_entries.len());
            for dir_entry in &mut dir_entries[from..to] {
                Self::mark_dir_entry_free(dir_entry);
                *count -= 1;
            }

            if *count == 0 {
                break;
            } else {
                sector_id += 1;
                from = 0;
            }
        }

        touched.flush(self).await?;

        Ok(())
    }

    #[bisync]
    async fn find_empty_dir_entry_set(
        &mut self,
        directory: &mut DirectoryDetails,
        dir_entry_set_len: usize,
    ) -> ExFatResult<(Location, Option<Location>), D, SIZE> {
        let mut entries = DirectoryEntryChain::new(directory.cluster_id, &self.fs);
        let mut counter = 0;
        let mut start = None;
        let mut past_end = false;
        loop {
            let Some((entry, location)) = entries.next(self).await? else {
                let location = self.grow_directory(directory).await?;
                entries = DirectoryEntryChain::new_from_location(&location, &self.fs);
                continue;
            };
            past_end |= is_end_of_directory(entry);
            // All entry types with the in-use bit clear are available, including
            // deleted entries. Everything after the first end marker is free,
            // regardless of stale bytes left there by an earlier use of the card.
            if past_end || entry[0] & 0x80 == 0 {
                if start.is_none() {
                    start = Some(location)
                }
                counter += 1;

                if counter == dir_entry_set_len {
                    if let Some(location) = start {
                        let end_marker = if past_end {
                            entries.next(self).await?.map(|(_, location)| location)
                        } else {
                            None
                        };
                        return Ok((location, end_marker));
                    }
                }
            } else {
                // slot taken, reset search run
                counter = 0;
                start = None
            }
        }
    }

    #[bisync]
    async fn grow_directory(
        &mut self,
        directory: &mut DirectoryDetails,
    ) -> ExFatResult<Location, D, SIZE> {
        let mut touched = FileDirty::new();
        let first_cluster = directory.cluster_id;

        let last_cluster = match directory.file_details.as_ref() {
            Some(details) if details.flags.contains(GeneralSecondaryFlags::NoFatChain) => {
                let cluster_count = details
                    .data_length
                    .div_ceil(self.fs.cluster_length as u64)
                    .max(1) as u32;
                let last_cluster = first_cluster + cluster_count - 1;

                // Materialize the existing contiguous allocation in the FAT before
                // appending a cluster that may not be contiguous.
                for cluster_id in first_cluster..last_cluster {
                    self.fat
                        .set(&mut self.dev, &mut touched, cluster_id, cluster_id + 1)
                        .await?;
                }
                last_cluster
            }
            _ => self.last_cluster_in_fat_chain(first_cluster).await?,
        };

        let run = self.allocator.find_free_clusters(&mut self.dev, 1).await?;
        self.allocator
            .mark_allocated(&mut self.dev, &mut touched, &run, true)
            .await?;
        self.fat
            .set(&mut self.dev, &mut touched, last_cluster, run.first_cluster)
            .await?;
        self.fat
            .set(&mut self.dev, &mut touched, run.first_cluster, END_OF_CHAIN)
            .await?;
        self.zero_cluster(run.first_cluster).await?;

        if let Some(details) = directory.file_details.as_mut() {
            details.flags.set(GeneralSecondaryFlags::NoFatChain, false);
            details.data_length += self.fs.cluster_length as u64;
            details.valid_data_length += self.fs.cluster_length as u64;
            self.write_directory_details(details, &mut touched).await?;
        }

        touched.flush(self).await?;
        let sector_id = self.fs.get_heap_sector_id::<D, SIZE>(run.first_cluster)?;
        Ok(Location::new(sector_id, 0))
    }

    #[bisync]
    async fn last_cluster_in_fat_chain(&mut self, first_cluster: u32) -> ExFatResult<u32, D, SIZE> {
        let mut cluster_id = first_cluster;
        while let Some(next_cluster) = self
            .fat
            .next_cluster_in_fat_chain(cluster_id, &mut self.dev)
            .await?
        {
            cluster_id = next_cluster;
        }
        Ok(cluster_id)
    }

    #[bisync]
    async fn zero_cluster(&mut self, cluster_id: u32) -> ExFatResult<(), D, SIZE> {
        let first_sector = self.fs.get_heap_sector_id::<D, SIZE>(cluster_id)?;
        // Persist zeros before publishing directory entries. Direct batched
        // writes invalidate overlapping cache slots and need no dirty entries.
        self.data_blocks
            .zero_blocks(&mut self.dev, first_sector, self.fs.sectors_per_cluster)
            .await
    }

    #[bisync]
    async fn write_directory_details(
        &mut self,
        details: &FileDetails,
        touched: &mut impl Touched,
    ) -> ExFatResult<(), D, SIZE> {
        let mut chain = DirectoryEntryChain::new_from_location(&details.location, &self.fs);
        let mut dir_entries = heapless::Vec::<_, 19>::new();

        for _ in 0..=details.secondary_count {
            let Some((entry, _location)) = chain.next(self).await? else {
                return Err(ExFatError::Unexpected(
                    "directory entry set ended before its secondary count",
                ));
            };
            dir_entries
                .push(*entry)
                .map_err(|_| ExFatError::InvalidFileName {
                    reason: "too many directory entries",
                })?;
        }

        let mut stream_ext: StreamExtensionDirEntry = (&dir_entries[1]).into();
        stream_ext.general_secondary_flags = details.flags;
        stream_ext.valid_data_length = details.valid_data_length;
        stream_ext.data_length = details.data_length;
        dir_entries[1] = stream_ext.serialize();
        update_checksum(&mut dir_entries);
        self.write_dir_entries_to_disk(details.location, &dir_entries, touched)
            .await
    }

    #[bisync]
    pub(crate) async fn write_dir_entries_to_disk(
        &mut self,
        location: Location,
        dir_entries: &[RawDirEntry],
        touched: &mut impl Touched,
    ) -> ExFatResult<(), D, SIZE> {
        let mut sector_id = location.sector_id;
        touched.insert(TouchedSector::new(TouchedKind::Dir, sector_id));
        let mut offset = location.dir_entry_offset * RAW_ENTRY_LEN;

        for (index, dir_entry) in dir_entries.iter().enumerate() {
            let slot = self.data_blocks.read_mut(sector_id, &mut self.dev).await?;
            slot.as_mut_slice()[offset..offset + RAW_ENTRY_LEN].copy_from_slice(dir_entry);
            offset += RAW_ENTRY_LEN;

            // move to the next sector if required
            if offset >= SIZE {
                // if this is the last entry
                if index == dir_entries.len() - 1 {
                    break;
                }

                offset = 0;
                let relative = sector_id - self.fs.cluster_heap_offset;
                if (relative + 1) % self.fs.sectors_per_cluster == 0 {
                    let cluster = 2 + relative / self.fs.sectors_per_cluster;
                    let next = self
                        .fat
                        .next_cluster_in_fat_chain(cluster, &mut self.dev)
                        .await?
                        .ok_or(ExFatError::EndOfFatChain)?;
                    sector_id = self.fs.get_heap_sector_id::<D, SIZE>(next)?;
                } else {
                    sector_id += 1;
                }
                touched.insert(TouchedSector::new(TouchedKind::Dir, sector_id));
            }
        }

        Ok(())
    }
}

fn steps_to_last_cluster(cursor: u64, cluster_length: u32) -> u32 {
    debug_assert!(cursor > 0);
    ((cursor - 1) / u64::from(cluster_length)) as u32
}

#[cfg(test)]
mod tests {
    use super::steps_to_last_cluster;

    #[test]
    fn eof_cluster_steps_handle_exact_boundaries() {
        const CLUSTER_LENGTH: u32 = 131_072;

        assert_eq!(steps_to_last_cluster(1, CLUSTER_LENGTH), 0);
        assert_eq!(
            steps_to_last_cluster(u64::from(CLUSTER_LENGTH), CLUSTER_LENGTH),
            0
        );
        assert_eq!(
            steps_to_last_cluster(u64::from(CLUSTER_LENGTH) + 1, CLUSTER_LENGTH),
            1
        );
        assert_eq!(
            steps_to_last_cluster(u64::from(CLUSTER_LENGTH) * 2, CLUSTER_LENGTH),
            1
        );
    }

    #[test]
    fn fragmented_reopen_selects_true_last_cluster() {
        const CLUSTER_LENGTH: u32 = 131_072;
        let chain = [6u32, 139, 205];
        let cursor = u64::from(CLUSTER_LENGTH) * 2 + 93_849;
        let mut cluster = chain[0];

        for next in chain
            .iter()
            .skip(1)
            .take(steps_to_last_cluster(cursor, CLUSTER_LENGTH) as usize)
        {
            cluster = *next;
        }

        assert_eq!(cluster, 205);
    }
}

fn path_to_iter(path: &str) -> impl Iterator<Item = &str> {
    path.split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .map(|c| c.trim())
}

#[bisync]
async fn read_boot_sector<D, const SIZE: usize>(
    io: &mut D,
    sector_id: u32,
) -> ExFatResult<BootSector, D, SIZE>
where
    D: BlockDevice<SIZE>,
{
    let mut data = [Aligned([0u8; SIZE])];
    io.read(sector_id, &mut data)
        .await
        .map_err(ExFatError::Io)?;
    let boot_sector: BootSector = (&data[0]).try_into()?;
    // TODO: run checks
    Ok(boot_sector)
}

#[bisync]
pub(crate) async fn read_file_system_metadata<D, const SIZE: usize>(
    io: &mut D,
) -> ExFatResult<FileSystemMetadata<SIZE>, D, SIZE>
where
    D: BlockDevice<SIZE>,
{
    // the boot sector is always at sector_id 0 and everything is relative from there
    // you need to offset the sector_id in your block device if there is a master boot record before this
    let boot_sector = read_boot_sector(io, 0).await?;

    let details = FileSystemDetails::new(&boot_sector);

    let cluster_id = details.first_cluster_of_root_dir;
    let sector_id = details.get_heap_sector_id::<D, SIZE>(cluster_id)?;
    let mut data = [Aligned([0u8; SIZE])];
    io.read(sector_id, &mut data)
        .await
        .map_err(ExFatError::Io)?;

    let mut allocation_bitmap_dir_entry: Option<AllocationBitmapDirEntry> = None;
    let mut upcase_table_dir_entry: Option<UpcaseTableDirEntry> = None;

    let (chunks, _remainder) = data[0].as_chunks::<RAW_ENTRY_LEN>();

    for chunk in chunks {
        let entry_type_val = chunk[0];
        match EntryType::from(entry_type_val) {
            EntryType::AllocationBitmap => {
                let entry: AllocationBitmapDirEntry = chunk.into();
                allocation_bitmap_dir_entry = Some(entry);
            }
            EntryType::VolumeLabel => {
                // A label entry is optional, but validate it when present. A
                // character count of zero is the valid blank-label form.
                let _entry: VolumeLabelDirEntry = chunk.try_into()?;
            }
            EntryType::UpcaseTable => {
                let entry: UpcaseTableDirEntry = chunk.into();
                upcase_table_dir_entry = Some(entry);
            }
            EntryType::UnusedOrEndOfDirectory => {
                if is_end_of_directory(chunk) {
                    break;
                }
            }
            _entry_type => {} // ignore
        }

        if allocation_bitmap_dir_entry.is_some() && upcase_table_dir_entry.is_some() {
            break;
        }
    }

    let upcase_table_dir_entry = match upcase_table_dir_entry {
        Some(entry) => entry,
        None => {
            return Err(ExFatError::InvalidFileSystem {
                reason: "no upcase table found in root dir",
            });
        }
    };

    let allocation_bitmap_dir_entry = match allocation_bitmap_dir_entry {
        Some(entry) => entry,
        None => {
            return Err(ExFatError::InvalidFileSystem {
                reason: "no allocation bitmap found in root dir",
            });
        }
    };

    let mut upcase_table = UpcaseTable::default();
    upcase_table
        .load(&upcase_table_dir_entry, &details, io)
        .await?;

    let alloc_bitmap = AllocationBitmap::new(&allocation_bitmap_dir_entry);
    Ok(FileSystemMetadata {
        details,
        upcase_table,
        alloc_bitmap,
    })
}
