//! Artifact publication across independent metadata and object backends.
//!
//! Pending metadata precedes object writes. Ready is committed only after final
//! content verification. Temporary bodies survive failed metadata commits, so
//! completion can be retried without another upload. Cleanup follows publication
//! and is best effort; expired multipart sessions retain their persisted retry work.

use super::repository::MultipartUploadRow;
use super::{
    ArtifactBackend, ArtifactMeta, ArtifactMetaRepo, ArtifactState, ArtifactStore, ByteStream,
    LocalDiskArtifactStore,
};
use crate::database::{StoreError, now_ms};
use crate::object_store::{
    MultipartObjectStore, ObjectClass, ObjectPhase, ObjectStore, PresignedObjectStore, S3Client,
    artifact_blob_name, object_key,
};

/// Stable ownership of an upload in a build's artifact space.
pub struct UploadTarget<'a> {
    /// Build identifier.
    pub build_id: i64,
    /// Uploading Job identifier.
    pub job_id: i64,
    /// Job execution attempt.
    pub attempt: i32,
    /// Public artifact name, including private manifest file names.
    pub name: &'a str,
}

impl UploadTarget<'_> {
    /// Historical temporary and final key layout; only temporary keys receive PUT grants.
    pub fn object_keys(&self, prefix: &str) -> (String, String) {
        let blob = artifact_blob_name(self.build_id, self.job_id, self.attempt, self.name);
        (
            object_key(
                prefix,
                ObjectClass::Artifacts,
                ObjectPhase::Temporary,
                &blob,
            ),
            object_key(prefix, ObjectClass::Artifacts, ObjectPhase::Final, &blob),
        )
    }

    fn meta(
        &self,
        backend: ArtifactBackend,
        state: ArtifactState,
        path: String,
        size: u64,
        sha256: String,
    ) -> ArtifactMeta {
        ArtifactMeta {
            build_id: self.build_id,
            job_id: Some(self.job_id),
            attempt: Some(self.attempt),
            backend,
            state,
            name: self.name.into(),
            path,
            size,
            sha256,
        }
    }
}

/// Transfer policy resolved by the Server, without configuration-source concerns.
#[derive(Clone, Copy)]
pub struct TransferPolicy {
    /// Multipart upload threshold.
    pub multipart_threshold: u64,
    /// Preferred multipart upload part size.
    pub multipart_part_size: u64,
    /// Single-copy size limit.
    pub copy_object_limit: u64,
    /// Preferred multipart copy part size.
    pub copy_part_size: u64,
}

/// Short-lived permission for one temporary object.
pub enum UploadGrant {
    /// One PUT URL.
    Single(String),
    /// Multipart session and per-part grants.
    Multipart {
        /// Persisted S3 upload identifier.
        upload_id: String,
        /// Size of each part except the final part.
        part_size: u64,
        /// Part number and its PUT URL.
        parts: Vec<(u32, String)>,
    },
}

/// Completion input; authorization and declaration checks remain in Server.
pub struct CompleteUpload<'a> {
    /// Declared byte length.
    pub size: u64,
    /// Expected lowercase SHA-256.
    pub sha256: &'a str,
    /// Multipart upload identifier, if used.
    pub upload_id: Option<&'a str>,
    /// Uploaded part numbers and ETags.
    pub parts: &'a [(u32, String)],
}

/// Publication errors distinguish rejected input from backend/metadata failure.
#[derive(Debug)]
pub enum PublicationError {
    /// Historical metadata points to an absent local body.
    Missing(String),
    /// Invalid content or upload manifest.
    Validation(String),
    /// Existing publication or permission conflicts with this request.
    Conflict(String),
    /// An object backend or metadata operation failed; pending work remains retryable.
    Backend(String),
}

impl std::fmt::Display for PublicationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing(m) | Self::Validation(m) | Self::Conflict(m) | Self::Backend(m) => {
                f.write_str(m)
            }
        }
    }
}
impl std::error::Error for PublicationError {}
impl From<StoreError> for PublicationError {
    fn from(error: StoreError) -> Self {
        Self::Backend(error.to_string())
    }
}

/// Metadata operations required by publication, implemented with each SQL dialect.
#[allow(async_fn_in_trait)]
pub trait PublicationRepository: ArtifactMetaRepo {
    /// Record local pending/restoration state while keeping the prior publication lifetime.
    async fn local_transition(&self, meta: &ArtifactMeta) -> Result<(), StoreError>;
    /// Find one upload, including its pending state.
    async fn pending_upload(
        &self,
        target: &UploadTarget<'_>,
    ) -> Result<Option<ArtifactMeta>, StoreError>;
    /// Read a persisted multipart session.
    async fn multipart(
        &self,
        target: &UploadTarget<'_>,
    ) -> Result<Option<MultipartUploadRow>, StoreError>;
    /// Record a session before returning its grants.
    async fn save_multipart(&self, row: &MultipartUploadRow) -> Result<(), StoreError>;
    /// Persist successful multipart completion independently of artifact publication.
    async fn complete_multipart(&self, target: &UploadTarget<'_>) -> Result<(), StoreError>;
    /// Remove cleaned multipart work.
    async fn remove_multipart(&self, target: &UploadTarget<'_>) -> Result<(), StoreError>;
    /// List expired cleanup work.
    async fn expired_multipart(&self, now: i64) -> Result<Vec<MultipartUploadRow>, StoreError>;
    /// Remove an expired session only after successful object cleanup.
    async fn remove_expired_multipart(&self, row: &MultipartUploadRow) -> Result<(), StoreError>;
}

macro_rules! publication_repository {
    ($repo:ty) => {
        impl PublicationRepository for $repo {
            async fn local_transition(&self, meta: &ArtifactMeta) -> Result<(), StoreError> {
                self.record_local_transition(meta).await
            }
            async fn pending_upload(
                &self,
                t: &UploadTarget<'_>,
            ) -> Result<Option<ArtifactMeta>, StoreError> {
                self.find_including_pending_for_job(t.build_id, t.job_id, t.attempt, t.name)
                    .await
            }
            async fn multipart(
                &self,
                t: &UploadTarget<'_>,
            ) -> Result<Option<MultipartUploadRow>, StoreError> {
                self.find_multipart(t.build_id, t.job_id, t.attempt, t.name)
                    .await
            }
            async fn save_multipart(&self, row: &MultipartUploadRow) -> Result<(), StoreError> {
                self.record_multipart(row).await
            }
            async fn complete_multipart(&self, t: &UploadTarget<'_>) -> Result<(), StoreError> {
                self.mark_multipart_completed(t.build_id, t.job_id, t.attempt, t.name)
                    .await
            }
            async fn remove_multipart(&self, t: &UploadTarget<'_>) -> Result<(), StoreError> {
                self.delete_multipart(t.build_id, t.job_id, t.attempt, t.name)
                    .await
            }
            async fn expired_multipart(
                &self,
                now: i64,
            ) -> Result<Vec<MultipartUploadRow>, StoreError> {
                self.list_expired_multipart(now).await
            }
            async fn remove_expired_multipart(
                &self,
                row: &MultipartUploadRow,
            ) -> Result<(), StoreError> {
                self.cleanup_expired_multipart(row).await
            }
        }
    };
}
publication_repository!(super::ArtifactMetadataRepo);
publication_repository!(super::postgres::ArtifactMetadataRepo);

/// Coordinated artifact publication over one business repository and generic object APIs.
pub struct ArtifactPublication<'a, R> {
    repo: &'a R,
}
impl<'a, R: PublicationRepository> ArtifactPublication<'a, R> {
    /// Bind publication to the installation's metadata repository.
    pub fn new(repo: &'a R) -> Self {
        Self { repo }
    }

    /// Stream and publish a local file, preserving historical keys and collision isolation.
    pub async fn upload_local(
        &self,
        local: &LocalDiskArtifactStore,
        target: &UploadTarget<'_>,
        content: ByteStream,
        expected: Option<(u64, &str)>,
    ) -> Result<ArtifactMeta, PublicationError> {
        let previous = self.repo.pending_upload(target).await?;
        let collision = expected.is_none()
            && self
                .repo
                .list_by_build(target.build_id)
                .await?
                .iter()
                .any(|m| {
                    m.name == target.name
                        && (m.job_id != Some(target.job_id) || m.attempt != Some(target.attempt))
                });
        let path = if collision {
            local.job_key(target.build_id, target.job_id, target.attempt, target.name)
        } else {
            format!("{}/{}", target.build_id, target.name)
        };
        self.repo
            .local_transition(&target.meta(
                ArtifactBackend::Local,
                ArtifactState::Pending,
                path,
                expected.map_or(0, |e| e.0),
                expected.map_or_else(String::new, |e| e.1.into()),
            ))
            .await?;
        let stored = match expected {
            Some((size, digest)) => {
                local
                    .store_verified(target.build_id, target.name, content, size, digest)
                    .await
            }
            None if collision => {
                local
                    .store_for_job(
                        target.build_id,
                        target.job_id,
                        target.attempt,
                        target.name,
                        content,
                    )
                    .await
            }
            None => local.store(target.build_id, target.name, content).await,
        };
        let mut meta = match stored {
            Ok(meta) => meta,
            Err(error) => {
                // The local adapter has not renamed a failed write. Restore the
                // prior publication so its intact body remains readable.
                if let Some(previous) = previous {
                    self.repo.local_transition(&previous).await?;
                }
                return Err(PublicationError::Conflict(error.to_string()));
            }
        };
        meta.job_id = Some(target.job_id);
        meta.attempt = Some(target.attempt);
        self.repo.record(&meta).await?;
        Ok(meta)
    }

    /// Create or reuse persisted multipart work and grant writes only to a temporary key.
    pub async fn grant<S: MultipartObjectStore + PresignedObjectStore>(
        &self,
        objects: &S,
        prefix: &str,
        target: &UploadTarget<'_>,
        size: u64,
        policy: TransferPolicy,
        expires: i64,
    ) -> Result<UploadGrant, PublicationError> {
        if self
            .repo
            .pending_upload(target)
            .await?
            .is_some_and(|m| m.state == ArtifactState::Ready)
        {
            return Err(PublicationError::Conflict(format!(
                "产物 {} 已 ready，重试请 complete 同一摘要",
                target.name
            )));
        }
        let (temp, final_key) = target.object_keys(prefix);
        self.repo
            .record(&target.meta(
                ArtifactBackend::S3,
                ArtifactState::Pending,
                final_key,
                size,
                String::new(),
            ))
            .await?;
        let prior = self.repo.multipart(target).await?;
        if size >= policy.multipart_threshold && size > 0 {
            let part_size = sisyphus_storage::object_store::s3::multipart_part_size(
                size,
                policy.multipart_part_size,
            );
            let now = now_ms();
            let id = match prior {
                Some(row)
                    if row.object_key == temp
                        && row.size == size
                        && row.part_size == part_size
                        && row.expires_at > now =>
                {
                    row.upload_id
                }
                prior => {
                    if let Some(row) = prior {
                        self.clean_session(objects, target, &row).await?;
                    }
                    let id = objects.create_multipart(&temp).await.map_err(backend)?;
                    let row = MultipartUploadRow {
                        build_id: target.build_id,
                        job_id: target.job_id,
                        attempt: target.attempt,
                        name: target.name.into(),
                        object_key: temp.clone(),
                        upload_id: id.clone(),
                        size,
                        part_size,
                        completed: false,
                        expires_at: now + 24 * 60 * 60 * 1000,
                    };
                    if let Err(error) = self.repo.save_multipart(&row).await {
                        // No database session exists yet; compensate the newly created upload.
                        let _ = objects.abort_multipart(&temp, &id).await;
                        return Err(error.into());
                    }
                    id
                }
            };
            let mut parts = Vec::new();
            for number in 1..=size.div_ceil(part_size) as u32 {
                // Keep the persisted session on grant failure so a retry can re-sign it.
                parts.push((
                    number,
                    objects
                        .presign_upload_part(&temp, &id, number, expires)
                        .map_err(backend)?,
                ));
            }
            Ok(UploadGrant::Multipart {
                upload_id: id,
                part_size,
                parts,
            })
        } else {
            if let Some(row) = prior {
                self.clean_session(objects, target, &row).await?;
            }
            Ok(UploadGrant::Single(
                objects.presign_put(&temp, expires).map_err(backend)?,
            ))
        }
    }

    /// Verify temporary/final content and commit ready before cleaning upload objects.
    /// Returns the metadata and whether this request performed the publication.
    pub async fn complete<S: MultipartObjectStore>(
        &self,
        objects: &S,
        prefix: &str,
        target: &UploadTarget<'_>,
        request: CompleteUpload<'_>,
        policy: TransferPolicy,
    ) -> Result<(ArtifactMeta, bool), PublicationError> {
        let existing = self.repo.pending_upload(target).await?;
        if let Some(meta) = existing
            .as_ref()
            .filter(|m| m.state == ArtifactState::Ready && m.backend == ArtifactBackend::S3)
        {
            if meta.size != request.size || meta.sha256 != request.sha256 {
                return Err(PublicationError::Conflict(format!(
                    "产物 {} 已 ready，摘要不一致",
                    target.name
                )));
            }
            let (temp, _) = target.object_keys(prefix);
            self.clean_published(objects, target, &temp).await;
            return Ok((meta.clone(), false));
        }
        let pending = existing
            .filter(|m| {
                m.state == ArtifactState::Pending
                    && m.backend == ArtifactBackend::S3
                    && m.size == request.size
            })
            .ok_or_else(|| PublicationError::Validation("上传许可与完成请求不一致".into()))?;
        let (temp, final_key) = target.object_keys(prefix);
        if pending.path != final_key {
            return Err(PublicationError::Conflict(
                "上传许可的最终对象不一致".into(),
            ));
        }
        if let Some(id) = request.upload_id {
            if request.parts.is_empty() {
                return Err(PublicationError::Validation(
                    "multipart 完成清单为空".into(),
                ));
            }
            let session = self
                .repo
                .multipart(target)
                .await?
                .filter(|r| r.upload_id == id && r.object_key == temp && r.size == request.size)
                .ok_or_else(|| {
                    PublicationError::Validation("multipart 上传会话不存在或已过期".into())
                })?;
            if !session.completed {
                let mut parts = request.parts.to_vec();
                parts.sort_by_key(|(number, _)| *number);
                if let Err(error) = objects.complete_multipart(&temp, id, &parts).await
                    && objects.hash(&temp).await.ok() != Some((request.size, request.sha256.into()))
                {
                    return Err(backend(error));
                }
                self.repo.complete_multipart(target).await?;
            }
        } else if !request.parts.is_empty() {
            return Err(PublicationError::Validation(
                "multipart upload id 缺失".into(),
            ));
        }
        let (size, digest) = objects
            .hash(&temp)
            .await
            .map_err(|e| PublicationError::Validation(e.to_string()))?;
        if size != request.size || digest != request.sha256 {
            let _ = objects.delete(&temp).await;
            return Err(PublicationError::Validation("产物内容与声明不符".into()));
        }
        objects
            .copy_adaptive(
                &temp,
                &final_key,
                size,
                policy.copy_object_limit,
                policy.copy_part_size,
            )
            .await
            .map_err(backend)?;
        if objects.hash(&final_key).await.map_err(backend)? != (size, digest.clone()) {
            let _ = objects.delete(&final_key).await;
            return Err(PublicationError::Validation("最终对象校验失败".into()));
        }
        let meta = target.meta(
            ArtifactBackend::S3,
            ArtifactState::Ready,
            final_key,
            size,
            digest,
        );
        // These systems do not share a transaction. On commit failure, pending
        // metadata and the temporary body remain available for the same complete request.
        self.repo.record(&meta).await?;
        self.clean_published(objects, target, &temp).await;
        Ok((meta, true))
    }

    async fn clean_session<S: MultipartObjectStore>(
        &self,
        objects: &S,
        target: &UploadTarget<'_>,
        row: &MultipartUploadRow,
    ) -> Result<(), PublicationError> {
        if !row.completed {
            objects
                .abort_multipart(&row.object_key, &row.upload_id)
                .await
                .map_err(backend)?;
        }
        objects.delete(&row.object_key).await.map_err(backend)?;
        self.repo.remove_multipart(target).await?;
        Ok(())
    }

    async fn clean_published<S: ObjectStore>(
        &self,
        objects: &S,
        target: &UploadTarget<'_>,
        temp: &str,
    ) {
        if objects.delete(temp).await.is_ok() {
            // A cleanup failure must not turn a committed publication into failure.
            if let Err(error) = self.repo.remove_multipart(target).await {
                tracing::warn!(%error, "artifact upload cleanup will retry");
            }
        }
    }

    /// Abort and delete expired work; failed cleanup remains persisted for the next pass.
    pub async fn cleanup_expired<S: MultipartObjectStore>(
        &self,
        objects: &S,
    ) -> Result<(), PublicationError> {
        for row in self.repo.expired_multipart(now_ms()).await? {
            self.cleanup_expired_row(objects, &row).await?;
        }
        Ok(())
    }

    async fn cleanup_expired_row<S: MultipartObjectStore>(
        &self,
        objects: &S,
        row: &MultipartUploadRow,
    ) -> Result<(), StoreError> {
        if !row.completed
            && let Err(error) = objects
                .abort_multipart(&row.object_key, &row.upload_id)
                .await
        {
            tracing::warn!(%error, "expired multipart abort will retry");
            return Ok(());
        }
        if let Err(error) = objects.delete(&row.object_key).await {
            tracing::warn!(%error, "expired multipart object deletion will retry");
            return Ok(());
        }
        self.repo.remove_expired_multipart(row).await
    }
}

impl ArtifactPublication<'_, super::postgres::ArtifactMetadataRepo> {
    /// PostgreSQL cleanup rechecks each session under the same build lock as
    /// publication and retention, protecting replacement grants from stale scans.
    pub async fn cleanup_expired_postgres<S: MultipartObjectStore>(
        &self,
        objects: &S,
    ) -> Result<(), StoreError> {
        let now = now_ms();
        for row in self.repo.list_expired_multipart(now).await? {
            let Ok(_guard) = self.repo.lock_build_writes(row.build_id).await else {
                continue;
            };
            let Some(current) = self
                .repo
                .find_multipart(row.build_id, row.job_id, row.attempt, &row.name)
                .await?
            else {
                continue;
            };
            if current.upload_id != row.upload_id || current.expires_at > now {
                continue;
            }
            self.cleanup_expired_row(objects, &current).await?;
        }
        Ok(())
    }
}

fn backend(error: impl std::fmt::Display) -> PublicationError {
    PublicationError::Backend(error.to_string())
}

/// An artifact's authorized download, after the persistence layer resolves its backend.
pub enum ArtifactDownload {
    /// Local streaming body.
    Local(ByteStream),
    /// Short-lived S3 GET URL for the exact persisted historical key.
    Redirect(String),
}

/// Read historical local paths or sign persisted S3 keys without recomputing a key.
pub async fn download(
    local: &LocalDiskArtifactStore,
    s3: Option<&S3Client>,
    meta: &ArtifactMeta,
    expires: i64,
) -> Result<ArtifactDownload, PublicationError> {
    if meta.state != ArtifactState::Ready {
        return Err(PublicationError::Conflict("产物正文不可用".into()));
    }
    match meta.backend {
        ArtifactBackend::Local => local
            .open_meta(meta)
            .await
            .map(ArtifactDownload::Local)
            .map_err(|e| match e {
                StoreError::NotFound(message) => PublicationError::Missing(message),
                other => backend(other),
            }),
        ArtifactBackend::S3 => s3
            .ok_or_else(|| PublicationError::Conflict("产物存储后端未配置".into()))?
            .presign_get(&meta.path, expires)
            .map(ArtifactDownload::Redirect)
            .map_err(backend),
    }
}
