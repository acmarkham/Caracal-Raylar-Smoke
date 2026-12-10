use raylar_drivers::storage::{
    FileHandle, StorageBlockDevice, StorageDeviceIdentity, StorageDriver, StorageError,
    StorageTimestamp,
};

/// Filesystem operations required by the storage service.
///
/// `StorageDriver` is the production implementation. The trait keeps policy
/// tests independent of SDMMC hardware while retaining one owner of filesystem
/// state in production.
#[allow(async_fn_in_trait)]
pub trait StorageBackend<const BLOCK_SIZE: usize> {
    type Error;

    /// Return false when this backend cannot reserve storage.
    async fn preallocate(&mut self, _handle: FileHandle, _bytes: u64) -> Result<bool, Self::Error> { Ok(false) }

    async fn space_info(&mut self) -> Result<Option<(u64, u64, u32)>, Self::Error> { Ok(None) }
    async fn create_new_at(&mut self, _path: &str, _timestamp: Option<StorageTimestamp>) -> Result<Option<FileHandle>, Self::Error> { Ok(None) }
    async fn rewrite(&mut self, _handle: FileHandle, _offset: u64, _bytes: &[u8]) -> Result<bool, Self::Error> { Ok(false) }

    fn device_identity(&self) -> Option<StorageDeviceIdentity> {
        None
    }

    async fn mount(&mut self) -> Result<(), Self::Error>;
    async fn create_directory(&mut self, path: &str) -> Result<(), Self::Error>;
    async fn create_directory_at(
        &mut self,
        path: &str,
        timestamp: Option<StorageTimestamp>,
    ) -> Result<(), Self::Error>;
    async fn open_for_append(&mut self, path: &str) -> Result<FileHandle, Self::Error>;
    async fn open_for_append_at(
        &mut self,
        path: &str,
        timestamp: Option<StorageTimestamp>,
    ) -> Result<FileHandle, Self::Error>;
    /// Append exactly `data.len()` bytes. Callers may use multi-block buffers.
    async fn append(&mut self, handle: FileHandle, data: &[u8]) -> Result<(), Self::Error>;
    async fn flush(&mut self, handle: FileHandle) -> Result<(), Self::Error>;
    async fn flush_at(
        &mut self,
        handle: FileHandle,
        timestamp: Option<StorageTimestamp>,
    ) -> Result<(), Self::Error>;
    async fn close(&mut self, handle: FileHandle) -> Result<(), Self::Error>;
    async fn close_at(
        &mut self,
        handle: FileHandle,
        timestamp: Option<StorageTimestamp>,
    ) -> Result<(), Self::Error>;
}

impl<D, const BLOCK_SIZE: usize, const CACHE: usize, const PATH_LEN: usize>
    StorageBackend<BLOCK_SIZE> for StorageDriver<D, BLOCK_SIZE, CACHE, PATH_LEN>
where
    D: StorageBlockDevice<BLOCK_SIZE>,
{
    type Error = StorageError<D::Error>;

    async fn preallocate(&mut self, handle: FileHandle, bytes: u64) -> Result<bool, Self::Error> {
        StorageDriver::preallocate(self, handle, bytes).await.map(|()| true)
    }

    async fn space_info(&mut self) -> Result<Option<(u64, u64, u32)>, Self::Error> { StorageDriver::space_info(self).await.map(Some) }
    async fn create_new_at(&mut self, path: &str, timestamp: Option<StorageTimestamp>) -> Result<Option<FileHandle>, Self::Error> { StorageDriver::create_new_at(self, path, timestamp).await.map(Some) }
    async fn rewrite(&mut self, handle: FileHandle, offset: u64, bytes: &[u8]) -> Result<bool, Self::Error> { StorageDriver::rewrite(self, handle, offset, bytes).await.map(|()| true) }

    fn device_identity(&self) -> Option<StorageDeviceIdentity> {
        StorageDriver::device_identity(self)
    }

    async fn mount(&mut self) -> Result<(), Self::Error> {
        StorageDriver::mount(self).await
    }

    async fn create_directory(&mut self, path: &str) -> Result<(), Self::Error> {
        StorageDriver::create_directory(self, path).await
    }

    async fn create_directory_at(
        &mut self,
        path: &str,
        timestamp: Option<StorageTimestamp>,
    ) -> Result<(), Self::Error> {
        StorageDriver::create_directory_at(self, path, timestamp).await
    }

    async fn open_for_append(&mut self, path: &str) -> Result<FileHandle, Self::Error> {
        StorageDriver::open_for_append(self, path).await
    }

    async fn open_for_append_at(
        &mut self,
        path: &str,
        timestamp: Option<StorageTimestamp>,
    ) -> Result<FileHandle, Self::Error> {
        StorageDriver::open_for_append_at(self, path, timestamp).await
    }

    async fn append(&mut self, handle: FileHandle, data: &[u8]) -> Result<(), Self::Error> {
        StorageDriver::append(self, handle, data).await
    }

    async fn flush(&mut self, handle: FileHandle) -> Result<(), Self::Error> {
        StorageDriver::flush(self, handle).await
    }

    async fn flush_at(
        &mut self,
        handle: FileHandle,
        timestamp: Option<StorageTimestamp>,
    ) -> Result<(), Self::Error> {
        StorageDriver::flush_at(self, handle, timestamp).await
    }

    async fn close(&mut self, handle: FileHandle) -> Result<(), Self::Error> {
        StorageDriver::close(self, handle).await
    }

    async fn close_at(
        &mut self,
        handle: FileHandle,
        timestamp: Option<StorageTimestamp>,
    ) -> Result<(), Self::Error> {
        StorageDriver::close_at(self, handle, timestamp).await
    }
}
