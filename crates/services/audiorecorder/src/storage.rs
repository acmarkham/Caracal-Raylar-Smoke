use raylar_storage_service::{
    StorageBackend, StorageLayout, StorageService, StorageServiceError, StreamHandle, UtcClock,
};
use raylar_time_service::UtcTimestamp;

#[allow(async_fn_in_trait)]
pub trait RecordingStorage {
    type Error;
    type Handle: Copy;

    /// Reserve a conservative ten-second byte budget before emitting audio.
    async fn preallocate_audio(&mut self, _stream: Self::Handle, _bytes: u64) -> Result<(), Self::Error> { Ok(()) }

    /// Check a whole paired recording before creating either file. Implementations
    /// with protected reserves override this; raw StorageService checks free bytes.
    async fn admit_audio_bytes(&mut self, _bytes: u64) -> Result<(), Self::Error> {
        Ok(())
    }

    async fn begin_audio_stream(
        &mut self,
        layout: StorageLayout,
        started_utc: UtcTimestamp,
        suffix: &str,
    ) -> Result<Self::Handle, Self::Error>;
    async fn append_audio(&mut self, stream: Self::Handle, bytes: &[u8])
        -> Result<(), Self::Error>;
    async fn finish_audio(&mut self, stream: Self::Handle) -> Result<(), Self::Error>;
    /// Correct opaque container bytes before closing; unsupported rewrites must fail.
    async fn rewrite_audio(
        &mut self,
        stream: Self::Handle,
        offset: u64,
        bytes: &[u8],
    ) -> Result<(), Self::Error>;
}

impl<S: RecordingStorage + ?Sized> RecordingStorage for &mut S {
    type Error = S::Error;
    type Handle = S::Handle;
    async fn preallocate_audio(&mut self, stream: Self::Handle, bytes: u64) -> Result<(), Self::Error> {
        (**self).preallocate_audio(stream, bytes).await
    }
    async fn admit_audio_bytes(&mut self, bytes: u64) -> Result<(), Self::Error> {
        (**self).admit_audio_bytes(bytes).await
    }
    async fn begin_audio_stream(
        &mut self,
        layout: StorageLayout,
        utc: UtcTimestamp,
        suffix: &str,
    ) -> Result<Self::Handle, Self::Error> {
        (**self).begin_audio_stream(layout, utc, suffix).await
    }
    async fn append_audio(
        &mut self,
        stream: Self::Handle,
        bytes: &[u8],
    ) -> Result<(), Self::Error> {
        (**self).append_audio(stream, bytes).await
    }
    async fn finish_audio(&mut self, stream: Self::Handle) -> Result<(), Self::Error> {
        (**self).finish_audio(stream).await
    }
    async fn rewrite_audio(
        &mut self,
        stream: Self::Handle,
        offset: u64,
        bytes: &[u8],
    ) -> Result<(), Self::Error> {
        (**self).rewrite_audio(stream, offset, bytes).await
    }
}

impl<B, C, const BLOCK_SIZE: usize, const MAX_STREAMS: usize, const WRITE_BUFFER_BYTES: usize>
    RecordingStorage for StorageService<B, C, BLOCK_SIZE, MAX_STREAMS, WRITE_BUFFER_BYTES>
where
    B: StorageBackend<BLOCK_SIZE>,
    C: UtcClock,
{
    type Error = StorageServiceError<B::Error>;
    type Handle = StreamHandle;

    async fn preallocate_audio(&mut self, stream: StreamHandle, bytes: u64) -> Result<(), Self::Error> {
        StorageService::preallocate_audio(self, stream, bytes).await
    }

    async fn admit_audio_bytes(&mut self, bytes: u64) -> Result<(), Self::Error> {
        let (_, free, cluster) = self
            .space_info()
            .await?
            .ok_or(StorageServiceError::InvalidConfig)?;
        let cluster = u64::from(cluster.max(1));
        // Two files can each consume a partial final cluster.
        let need = bytes
            .saturating_add(cluster.saturating_mul(2))
            .saturating_add(self.pending_bytes());
        if free < need {
            return Err(StorageServiceError::OutOfSpace);
        }
        Ok(())
    }

    async fn begin_audio_stream(
        &mut self,
        layout: StorageLayout,
        started_utc: UtcTimestamp,
        suffix: &str,
    ) -> Result<StreamHandle, Self::Error> {
        self.begin_new_audio_with_suffix_at(layout, started_utc, suffix)
            .await
    }

    async fn append_audio(
        &mut self,
        stream: StreamHandle,
        bytes: &[u8],
    ) -> Result<(), Self::Error> {
        self.write(stream, bytes).await
    }

    async fn finish_audio(&mut self, stream: StreamHandle) -> Result<(), Self::Error> {
        self.finish(stream).await
    }

    async fn rewrite_audio(
        &mut self,
        stream: StreamHandle,
        offset: u64,
        bytes: &[u8],
    ) -> Result<(), Self::Error> {
        self.rewrite(stream, offset, bytes).await
    }
}
