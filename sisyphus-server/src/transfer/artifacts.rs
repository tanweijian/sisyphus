//! Artifact declaration, publication, recovery and download use cases.
const PRESIGN_SECS: i64 = 5 * 60;
use super::*;
use futures::TryStreamExt;
use sisyphus_model::validate::BuildSnapshot;
use sisyphus_store::artifacts::publication::ArtifactDownload;
use sisyphus_store::artifacts::{ArtifactBackend, ArtifactStore};
use sisyphus_store::object_store::ObjectStore;
use std::sync::atomic::{AtomicBool, Ordering};

pub(crate) struct SetEntryInput {
    pub path: String,
    pub kind: sisyphus_store::artifacts::repository::ArtifactEntryKind,
    pub size: u64,
    pub sha256: String,
    pub executable: bool,
}

#[derive(Debug)]
pub(crate) struct Issue {
    pub path: String,
    pub message: String,
}

#[derive(Debug)]
pub(crate) enum Error {
    Validation(&'static str, Vec<Issue>),
    NotFound(String),
    Conflict(String),
    Internal(&'static str, String),
    Store(StoreError),
    Publication(PublicationError),
}

impl Error {
    pub(super) fn validation(message: &'static str, issues: Vec<Issue>) -> Self {
        Self::Validation(message, issues)
    }
    pub(super) fn resource_not_found(message: impl Into<String>) -> Self {
        Self::NotFound(message.into())
    }
    pub(super) fn conflict(message: impl Into<String>) -> Self {
        Self::Conflict(message.into())
    }
    pub(super) fn internal(context: &'static str, error: &impl std::fmt::Display) -> Self {
        Self::Internal(context, error.to_string())
    }
}
impl From<StoreError> for Error {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}
impl From<PublicationError> for Error {
    fn from(error: PublicationError) -> Self {
        Self::Publication(error)
    }
}

pub(crate) fn valid_set_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 1024
        && !path.contains('\\')
        && path.split('/').all(|segment| {
            let base = segment.split('.').next().unwrap_or("").to_ascii_uppercase();
            !segment.is_empty()
                && segment != "."
                && segment != ".."
                && !segment.ends_with(['.', ' '])
                && !segment
                    .chars()
                    .any(|c| c.is_control() || ":*?\"<>|".contains(c))
                && !matches!(
                    base.as_str(),
                    "CON"
                        | "PRN"
                        | "AUX"
                        | "NUL"
                        | "COM1"
                        | "COM2"
                        | "COM3"
                        | "COM4"
                        | "COM5"
                        | "COM6"
                        | "COM7"
                        | "COM8"
                        | "COM9"
                        | "LPT1"
                        | "LPT2"
                        | "LPT3"
                        | "LPT4"
                        | "LPT5"
                        | "LPT6"
                        | "LPT7"
                        | "LPT8"
                        | "LPT9"
                )
        })
}

fn declared_uploads(job: &sisyphus_store::execution::JobRow) -> Vec<String> {
    let Some(spec) = job.spec_json.as_deref() else {
        return Vec::new();
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(spec) else {
        return Vec::new();
    };
    v.get("artifact_uploads")
        .and_then(|u| u.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    item.get("name")
                        .and_then(|n| n.as_str())
                        .map(ToOwned::to_owned)
                })
                .collect()
        })
        .unwrap_or_default()
}

impl Application {
    pub(crate) fn validate_set_entries(
        &self,
        entries: &[SetEntryInput],
    ) -> Result<Vec<ArtifactSetEntry>, Error> {
        let mut paths = std::collections::HashSet::new();
        let mut total = 0_u64;
        let mut files = 0;
        for entry in entries {
            if !valid_set_path(&entry.path) || !paths.insert(entry.path.to_lowercase()) {
                return Err(Error::validation(
                    "产物集路径非法或跨平台冲突",
                    vec![Issue {
                        path: "entries.path".into(),
                        message: entry.path.clone(),
                    }],
                ));
            }
            if entry.kind == sisyphus_store::artifacts::repository::ArtifactEntryKind::File {
                files += 1;
                total = total.saturating_add(entry.size);
                if entry.size > self.artifact_transfer_limits.single_file_limit
                    || entry.size > i64::MAX as u64
                    || entry.sha256.len() != 64
                    || !entry.sha256.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return Err(Error::validation(
                        "产物集文件大小或摘要非法",
                        vec![Issue {
                            path: "entries".into(),
                            message: entry.path.clone(),
                        }],
                    ));
                }
            } else if entry.kind
                != sisyphus_store::artifacts::repository::ArtifactEntryKind::Directory
                || entry.size != 0
                || !entry.sha256.is_empty()
                || entry.executable
            {
                return Err(Error::validation(
                    "产物集目录条目非法",
                    vec![Issue {
                        path: "entries".into(),
                        message: entry.path.clone(),
                    }],
                ));
            }
        }
        if files > 10_000 || total > self.artifact_transfer_limits.task_limit {
            return Err(Error::validation(
                "产物集超出文件数或任务大小限额",
                vec![Issue {
                    path: "entries".into(),
                    message: format!("{files} files, {total} bytes"),
                }],
            ));
        }
        for entry in entries {
            let mut parent = entry.path.as_str();
            while let Some((prefix, _)) = parent.rsplit_once('/') {
                if entries.iter().any(|other| {
                    other.kind == sisyphus_store::artifacts::repository::ArtifactEntryKind::File
                        && other.path.to_lowercase() == prefix.to_lowercase()
                }) {
                    return Err(Error::validation(
                        "文件不能作为目录父级",
                        vec![Issue {
                            path: "entries.path".into(),
                            message: entry.path.clone(),
                        }],
                    ));
                }
                parent = prefix;
            }
        }
        let mut result = entries
            .iter()
            .map(|entry| ArtifactSetEntry {
                path: entry.path.clone(),
                kind: entry.kind,
                size: entry.size as i64,
                sha256: entry.sha256.to_ascii_lowercase(),
                executable: entry.executable,
                artifact_name: None,
            })
            .collect::<Vec<_>>();
        result.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(result)
    }

    pub(crate) async fn ensure_declared_upload(
        &self,
        job: &sisyphus_store::execution::JobRow,
        name: &str,
    ) -> Result<(), Error> {
        if name.starts_with(".set-") {
            if self
                .pending_set_file(job.build_id, job.id, job.attempt, name)
                .await?
                .is_some()
            {
                return Ok(());
            }
            return Err(Error::resource_not_found("产物集文件不存在"));
        }
        if declared_uploads(job).contains(&name.to_string()) {
            return Ok(());
        }
        let build = self
            .get_build(job.build_id)
            .await?
            .ok_or_else(|| Error::resource_not_found(format!("构建 {} 不存在", job.build_id)))?;
        let snapshot: BuildSnapshot = serde_json::from_str(&build.snapshot)
            .map_err(|e| Error::internal("解析构建快照", &e))?;
        let declared = snapshot
            .pipeline
            .stages
            .get(job.stage_index as usize)
            .and_then(|s| s.jobs.iter().find(|j| j.name == job.name))
            .map(|j| {
                j.artifact_uploads
                    .iter()
                    .map(|u| u.name.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if declared.iter().any(|n| n == name) {
            return Ok(());
        }
        Err(Error::validation(
            "产物名不在本任务上传声明内",
            vec![Issue {
                path: "name".into(),
                message: format!("任务 {} 未声明上传 {name}", job.name),
            }],
        ))
    }

    pub(crate) async fn ensure_no_set_collision(
        &self,
        job: &sisyphus_store::execution::JobRow,
        name: &str,
    ) -> Result<(), Error> {
        if !name.starts_with(".set-")
            && self.set_by_name(job.id, job.attempt, name).await?.is_some()
        {
            return Err(Error::conflict("同名产物已经作为目录清单创建"));
        }
        Ok(())
    }

    pub(crate) async fn ensure_declared_download(
        &self,
        job: &sisyphus_store::execution::JobRow,
        source_job: &str,
        name: &str,
    ) -> Result<(), Error> {
        let from_spec = job
            .spec_json
            .as_deref()
            .and_then(|json| serde_json::from_str::<serde_json::Value>(json).ok())
            .and_then(|value| {
                value
                    .get("artifact_downloads")
                    .and_then(|v| v.as_array())
                    .cloned()
            })
            .is_some_and(|items| {
                items.iter().any(|item| {
                    item.get("job").and_then(|v| v.as_str()) == Some(source_job)
                        && item.get("name").and_then(|v| v.as_str()) == Some(name)
                })
            });
        if from_spec {
            return Ok(());
        }
        let build = self
            .get_build(job.build_id)
            .await?
            .ok_or_else(|| Error::resource_not_found(format!("构建 {} 不存在", job.build_id)))?;
        let snapshot: BuildSnapshot = serde_json::from_str(&build.snapshot)
            .map_err(|e| Error::internal("解析构建快照", &e))?;
        let declared = snapshot
            .pipeline
            .stages
            .get(job.stage_index as usize)
            .and_then(|stage| {
                stage
                    .jobs
                    .iter()
                    .find(|candidate| candidate.name == job.name)
            })
            .is_some_and(|candidate| {
                candidate
                    .artifact_downloads
                    .iter()
                    .any(|download| download.job == source_job && download.name == name)
            });
        if declared {
            return Ok(());
        }
        Err(Error::resource_not_found("依赖产物不在本任务下载声明内"))
    }

    pub(crate) async fn ensure_set_file_content(
        &self,
        job: &sisyphus_store::execution::JobRow,
        name: &str,
        size: u64,
        sha256: Option<&str>,
    ) -> Result<(), Error> {
        if !name.starts_with(".set-") {
            return Ok(());
        }
        let entry = self
            .pending_set_file(job.build_id, job.id, job.attempt, name)
            .await?
            .ok_or_else(|| Error::resource_not_found("产物集文件不存在"))?;
        if size != entry.size as u64 || sha256.is_some_and(|sha| sha != entry.sha256) {
            return Err(Error::conflict("文件大小或摘要与不可变清单不一致"));
        }
        Ok(())
    }

    pub(crate) async fn enforce_transfer_limits(
        &self,
        job: &sisyphus_store::execution::JobRow,
        name: &str,
        size: u64,
    ) -> Result<(), Error> {
        let limits = self.artifact_transfer_limits;
        if size > limits.single_file_limit {
            return Err(Error::validation(
                "产物超过单文件限额",
                vec![Issue {
                    path: "size".into(),
                    message: format!("文件 {size} 字节，限额 {} 字节", limits.single_file_limit),
                }],
            ));
        }
        let existing = self
            .other_upload_bytes(job.id, job.attempt, name)
            .await
            .map_err(|e| Error::internal("计算任务产物大小", &e))?;
        let total = existing.saturating_add(size);
        if total > limits.task_limit {
            return Err(Error::validation(
                "产物超过单任务限额",
                vec![Issue {
                    path: "size".into(),
                    message: format!("任务合计 {total} 字节，限额 {} 字节", limits.task_limit),
                }],
            ));
        }
        Ok(())
    }
}

pub(crate) fn upload_target<'a>(
    job: &sisyphus_store::execution::JobRow,
    name: &'a str,
) -> UploadTarget<'a> {
    UploadTarget {
        build_id: job.build_id,
        job_id: job.id,
        attempt: job.attempt,
        name,
    }
}

pub(crate) enum Dependency {
    Set(ArtifactSetRow, Vec<ArtifactSetEntry>),
    File(ArtifactMeta),
}

impl Application {
    pub(crate) async fn declare_artifact_set(
        &self,
        job: &JobRow,
        name: &str,
        input: &[SetEntryInput],
    ) -> Result<(ArtifactSetRow, Vec<ArtifactSetEntry>), Error> {
        let _guard = self.lock_artifact_upload(job.build_id).await?;
        if name.starts_with(".set-") {
            return Err(Error::conflict("内部文件名不能声明为产物集"));
        }
        self.ensure_declared_upload(job, name).await?;
        if self
            .find_including_pending_for_job(job.build_id, job.id, job.attempt, name)
            .await?
            .is_some()
        {
            return Err(Error::conflict("同名产物已经作为普通文件上传"));
        }
        let entries = self.validate_set_entries(input)?;
        let (set, entries) = self
            .create_set(job.build_id, job.id, job.attempt, name, &entries)
            .await
            .map_err(|e| {
                Error::validation(
                    "产物集清单冲突",
                    vec![Issue {
                        path: "entries".into(),
                        message: e.to_string(),
                    }],
                )
            })?;
        Ok((set, entries))
    }

    pub(crate) async fn publish_artifact_set(
        &self,
        job: &JobRow,
        set_id: i64,
    ) -> Result<bool, Error> {
        let _guard = self.lock_artifact_upload(job.build_id).await?;
        let set = self
            .set(set_id)
            .await?
            .filter(|s| s.job_id == job.id && s.attempt == job.attempt)
            .ok_or_else(|| Error::resource_not_found("产物集不存在"))?;
        if set.state == sisyphus_store::artifacts::repository::ArtifactSetState::Ready {
            return Ok(false);
        }
        self.publish_set(set_id)
            .await
            .map_err(|e| Error::conflict(e.to_string()))?;
        Ok(true)
    }

    pub(crate) async fn upload_job_artifact(
        &self,
        job: &JobRow,
        name: &str,
        stream: ByteStream,
    ) -> Result<ArtifactMeta, Error> {
        if self.build_data_backend(job.build_id).await? == crate::config::BuildDataBackend::S3 {
            return Err(Error::conflict(
                "本构建使用 S3：请经预签名临时对象直传后再 complete",
            ));
        }
        // Keep local upload bytes and SQLite cleanup's metadata snapshot serialized.
        let _guard = self.lock_artifact_upload(job.build_id).await?;

        let expected = if name.starts_with(".set-") {
            self.ensure_declared_upload(job, name).await?;
            if self
                .find_for_job(job.build_id, job.id, job.attempt, name)
                .await?
                .is_some()
            {
                return Err(Error::conflict("已校验的集合文件不能覆盖"));
            }
            self.pending_set_file(job.build_id, job.id, job.attempt, name)
                .await?
        } else {
            self.ensure_no_set_collision(job, name).await?;
            None
        };

        if let Some(expected) = &expected {
            self.enforce_transfer_limits(job, name, expected.size as u64)
                .await?;
        }
        let existing = self
            .other_upload_bytes(job.id, job.attempt, name)
            .await
            .map_err(|e| Error::internal("计算任务产物大小", &e))?;
        let max_size = self.artifact_transfer_limits.single_file_limit.min(
            self.artifact_transfer_limits
                .task_limit
                .saturating_sub(existing),
        );
        let exceeded = Arc::new(AtomicBool::new(false));
        let stream_exceeded = exceeded.clone();
        let limited: ByteStream = Box::pin(futures::stream::try_unfold(
            (stream, 0_u64),
            move |(mut stream, received)| {
                let exceeded = stream_exceeded.clone();
                async move {
                    let Some(chunk) = stream.try_next().await? else {
                        return Ok(None);
                    };
                    let total = received.saturating_add(chunk.len() as u64);
                    if total > max_size {
                        exceeded.store(true, Ordering::Relaxed);
                        return Err(std::io::Error::other("artifact upload exceeds quota"));
                    }
                    Ok(Some((chunk, (stream, total))))
                }
            },
        ));
        let meta = self
            .upload_local(
                &upload_target(job, name),
                limited,
                expected
                    .as_ref()
                    .map(|e| (e.size as u64, e.sha256.as_str())),
            )
            .await
            .map_err(|error| {
                if exceeded.load(Ordering::Relaxed) {
                    Error::validation(
                        "产物超过上传限额",
                        vec![Issue {
                            path: "size".into(),
                            message: format!("本次上传最多允许 {max_size} 字节"),
                        }],
                    )
                } else {
                    error.into()
                }
            })?;
        Ok(meta)
    }

    pub(crate) async fn prepare_artifact_s3(
        &self,
        job: &JobRow,
        missing_message: &'static str,
    ) -> Result<UploadGuard, Error> {
        if self.build_data_backend(job.build_id).await? != BuildDataBackend::S3 {
            return Err(Error::conflict("本构建使用本地存储"));
        }
        self.s3
            .as_ref()
            .ok_or_else(|| Error::conflict(missing_message))?;
        self.cleanup_expired().await?;
        Ok(self.lock_artifact_upload(job.build_id).await?)
    }

    pub(crate) async fn grant_job_artifact(
        &self,
        job: &JobRow,
        name: &str,
        size: u64,
    ) -> Result<UploadGrant, Error> {
        self.ensure_set_file_content(job, name, size, None).await?;
        self.enforce_transfer_limits(job, name, size).await?;

        let grant = self
            .grant(
                &upload_target(job, name),
                size,
                self.artifact_transfer_limits.into(),
                PRESIGN_SECS,
            )
            .await?;
        Ok(grant)
    }

    pub(crate) async fn complete_job_artifact(
        &self,
        job: &JobRow,
        name: &str,
        input: CompleteUpload<'_>,
    ) -> Result<(ArtifactMeta, bool), Error> {
        let ready = self
            .find_including_pending_for_job(job.build_id, job.id, job.attempt, name)
            .await?
            .is_some_and(|meta| {
                meta.state == ArtifactState::Ready && meta.backend == ArtifactBackend::S3
            });
        if !ready {
            self.ensure_declared_upload(job, name).await?;
            self.ensure_set_file_content(job, name, input.size, Some(input.sha256))
                .await?;
            self.enforce_transfer_limits(job, name, input.size).await?;
        }
        let (meta, published) = self
            .complete(
                &upload_target(job, name),
                input,
                self.artifact_transfer_limits.into(),
            )
            .await?;
        Ok((meta, published))
    }

    pub(crate) async fn artifact_dependency(
        &self,
        job: &JobRow,
        source_job: &str,
        name: &str,
    ) -> Result<Dependency, Error> {
        let build_id = job.build_id;

        // 来源任务名校验（清晰报错定位：声明错名与产物未上传是两种失败）。
        let jobs = self.list_jobs(build_id).await?;
        if !jobs.iter().any(|j| j.name == source_job) {
            return Err(Error::resource_not_found(format!(
                "来源任务 {source_job} 在本次构建内不存在"
            )));
        }

        if let Some(set) = self
            .list_sets(build_id)
            .await?
            .into_iter()
            .filter(|s| {
                s.name == name
                    && jobs
                        .iter()
                        .any(|j| j.id == s.job_id && j.name == source_job)
            })
            .max_by_key(|s| s.attempt)
        {
            let entries = self.set_entries(set.id).await?;
            self.ensure_declared_download(job, source_job, name).await?;
            return Ok(Dependency::Set(set, entries));
        }

        let mut source_attempts: Vec<&sisyphus_store::execution::JobRow> = jobs
            .iter()
            .filter(|candidate| candidate.name == source_job)
            .collect();
        if source_attempts.is_empty() {
            return Err(Error::resource_not_found(format!(
                "来源任务 {source_job} 不存在"
            )));
        }
        source_attempts.sort_by_key(|candidate| std::cmp::Reverse(candidate.attempt));
        let mut meta = None;
        for source in source_attempts {
            if let Some(found) = self
                .find_for_job(build_id, source.id, source.attempt, name)
                .await?
                && found.state != ArtifactState::Pending
            {
                meta = Some(found);
                break;
            }
        }
        // 迁移前的本地历史产物没有任务归属，只能按构建/名称兼容读取；新上传
        // 一旦带有归属就不会走此回退，避免跨任务同名串读。
        if meta.is_none()
            && let Some(legacy) = self.find(build_id, name).await?
            && legacy.job_id.is_none()
        {
            meta = Some(legacy);
        }
        let meta = meta.ok_or_else(|| {
            // 「依赖产物尚不存在」的清晰报错（票 #74 AC）：Agent 侧据此
            // 任务失败，不静默空等。
            Error::resource_not_found(format!(
                "依赖产物尚不存在：任务 {source_job} 的产物 {name} 未上传"
            ))
        })?;
        if name.starts_with(".set-") {
            return Err(Error::resource_not_found("目录产物只能在整组 ready 后读取"));
        }
        Ok(Dependency::File(meta))
    }

    pub(crate) async fn visible_artifacts(
        &self,
        build: i64,
    ) -> Result<Vec<ArtifactMetaEntry>, Error> {
        let entries = self
            .list_with_created_at(build)
            .await
            .map_err(|e| Error::internal("产物列表查询", &e))?;
        let mut items = Vec::with_capacity(entries.len());
        for mut entry in entries {
            if entry.meta.name.starts_with(".set-") {
                continue;
            }
            if entry.meta.backend == ArtifactBackend::Local {
                let observed = self
                    .artifacts
                    .inspect_state(&entry.meta)
                    .await
                    .map_err(|e| Error::internal("产物状态检查", &e))?;
                if observed != entry.meta.state {
                    if let (Some(job_id), Some(attempt)) = (entry.meta.job_id, entry.meta.attempt) {
                    self
                        .set_state_for_job(
                            entry.meta.build_id,
                            job_id,
                            attempt,
                            &entry.meta.name,
                            observed,
                        )
                        .await
                } else {
                    self
                        .set_state(entry.meta.build_id, &entry.meta.name, observed)
                        .await
                }
                .map_err(|e| Error::internal("产物状态更新", &e))?;
                    entry.meta.state = observed;
                }
            }
            items.push(entry);
        }
        Ok(items)
    }

    pub(crate) async fn open_artifact(
        &self,
        meta: &ArtifactMeta,
        seconds: i64,
    ) -> Result<ArtifactDownload, Error> {
        if meta.state == ArtifactState::Missing {
            return Err(Error::conflict(format!("产物 {} 的正文缺失", meta.name)));
        }
        match sisyphus_store::artifacts::publication::download(
            &self.artifacts,
            self.s3.as_deref(),
            meta,
            seconds,
        )
        .await
        {
            Ok(download) => Ok(download),
            Err(PublicationError::Missing(_)) => {
                if let (Some(job_id), Some(attempt)) = (meta.job_id, meta.attempt) {
                    self.set_state_for_job(
                        meta.build_id,
                        job_id,
                        attempt,
                        &meta.name,
                        ArtifactState::Missing,
                    )
                    .await
                } else {
                    self.set_state(meta.build_id, &meta.name, ArtifactState::Missing)
                        .await
                }
                .map_err(|e| Error::internal("产物状态更新", &e))?;
                Err(Error::conflict(format!("产物 {} 的正文缺失", meta.name)))
            }
            Err(e) => Err(e.into()),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Availability {
    Ready,
    Missing,
    Unavailable,
}
impl From<ArtifactState> for Availability {
    fn from(state: ArtifactState) -> Self {
        match state {
            ArtifactState::Ready | ArtifactState::Pending => Self::Ready,
            ArtifactState::Missing => Self::Missing,
        }
    }
}
impl Application {
    pub(crate) fn artifact_availability(&self, meta: &ArtifactMeta) -> Availability {
        if meta.backend == ArtifactBackend::S3 && self.s3.is_none() {
            Availability::Unavailable
        } else {
            meta.state.into()
        }
    }

    pub(crate) async fn check_artifact_preflight(
        &self,
        job: &JobRow,
        files: &[(String, u64)],
    ) -> Result<(), Error> {
        let mut seen = std::collections::HashSet::new();
        let mut total = 0_u64;
        for (name, size) in files {
            sisyphus_store::artifacts::validate_artifact_name(name).map_err(|e| {
                Error::validation(
                    "产物名非法",
                    vec![Issue {
                        path: "name".into(),
                        message: e.to_string(),
                    }],
                )
            })?;
            self.ensure_declared_upload(job, name).await?;
            self.ensure_no_set_collision(job, name).await?;
            if !seen.insert(name) {
                return Err(Error::validation(
                    "上传清单含重复产物名",
                    vec![Issue {
                        path: "files".into(),
                        message: format!("重复的产物名：{}", name),
                    }],
                ));
            }
            if *size > self.artifact_transfer_limits.single_file_limit {
                return Err(Error::validation(
                    "产物超过单文件限额",
                    vec![Issue {
                        path: "files".into(),
                        message: format!(
                            "{name} 为 {size} 字节，限额 {} 字节",
                            self.artifact_transfer_limits.single_file_limit
                        ),
                    }],
                ));
            }
            total = total.saturating_add(*size);
        }
        if total > self.artifact_transfer_limits.task_limit {
            return Err(Error::validation(
                "产物超过单任务限额",
                vec![Issue {
                    path: "files".into(),
                    message: format!(
                        "任务合计 {total} 字节，限额 {} 字节",
                        self.artifact_transfer_limits.task_limit
                    ),
                }],
            ));
        }
        Ok(())
    }

    pub(crate) async fn requires_artifact_preflight(&self, job: &JobRow) -> Result<bool, Error> {
        Ok(self.build_data_backend(job.build_id).await? != BuildDataBackend::Local)
    }

    pub(crate) async fn observe_artifact_set(
        &self,
        set: &ArtifactSetRow,
        entries: Vec<ArtifactSetEntry>,
    ) -> Result<(Vec<(ArtifactSetEntry, Availability)>, Availability), Error> {
        let mut items = Vec::with_capacity(entries.len());
        let mut availability = Availability::Ready;
        for entry in entries {
            let observed = if let Some(name) = entry.artifact_name.as_deref() {
                match self
                    .find_for_job(set.build_id, set.job_id, set.attempt, name)
                    .await?
                {
                    Some(meta) if meta.backend == ArtifactBackend::S3 => match &self.s3 {
                        None => Availability::Unavailable,
                        Some(s3) => match ObjectStore::head(s3.as_ref(), &meta.path).await {
                            Ok(info) if info.size == meta.size => Availability::Ready,
                            Ok(_) => Availability::Missing,
                            Err(sisyphus_store::object_store::ObjectError::MissingBucket(_)) => {
                                Availability::Missing
                            }
                            Err(sisyphus_store::object_store::ObjectError::NotFound(_)) => {
                                Availability::Missing
                            }
                            Err(_) => Availability::Unavailable,
                        },
                    },
                    Some(meta) => self.artifacts.inspect_state(&meta).await?.into(),
                    None => Availability::Missing,
                }
            } else {
                Availability::Ready
            };
            availability = match (availability, observed) {
                (Availability::Unavailable, _) | (_, Availability::Unavailable) => {
                    Availability::Unavailable
                }
                (Availability::Missing, _) | (_, Availability::Missing) => Availability::Missing,
                _ => Availability::Ready,
            };
            items.push((entry, observed));
        }
        Ok((items, availability))
    }

    pub(crate) async fn artifact_set_file(
        &self,
        build: i64,
        set_id: i64,
        path: &str,
    ) -> Result<ArtifactMeta, Error> {
        let set = self
            .set(set_id)
            .await?
            .filter(|s| {
                s.build_id == build
                    && s.state == sisyphus_store::artifacts::repository::ArtifactSetState::Ready
            })
            .ok_or_else(|| Error::resource_not_found("产物集不存在"))?;
        let entry = self
            .set_entries(set.id)
            .await?
            .into_iter()
            .find(|e| {
                e.path == path
                    && e.kind == sisyphus_store::artifacts::repository::ArtifactEntryKind::File
            })
            .ok_or_else(|| Error::resource_not_found("产物文件不存在"))?;
        let name = entry
            .artifact_name
            .ok_or_else(|| Error::resource_not_found("产物文件不存在"))?;
        let meta = self
            .find(build, &name)
            .await?
            .ok_or_else(|| Error::conflict("产物正文尚未就绪"))?;
        Ok(meta)
    }

    pub(crate) async fn agent_artifact_set_file(
        &self,
        job: &JobRow,
        set_id: i64,
        path: &str,
    ) -> Result<ArtifactMeta, Error> {
        let set = self
            .set(set_id)
            .await?
            .filter(|s| {
                s.build_id == job.build_id
                    && s.state == sisyphus_store::artifacts::repository::ArtifactSetState::Ready
            })
            .ok_or_else(|| Error::resource_not_found("产物集不存在"))?;
        let source = self
            .get_job(set.job_id)
            .await?
            .ok_or_else(|| Error::resource_not_found("来源任务不存在"))?;
        self.ensure_declared_download(job, &source.name, &set.name)
            .await?;
        let entry = self
            .set_entries(set.id)
            .await?
            .into_iter()
            .find(|e| {
                e.path == path
                    && e.kind == sisyphus_store::artifacts::repository::ArtifactEntryKind::File
            })
            .ok_or_else(|| Error::resource_not_found("清单文件不存在"))?;
        let meta = self
            .find_for_job(
                set.build_id,
                set.job_id,
                set.attempt,
                &entry.artifact_name.unwrap_or_default(),
            )
            .await?
            .ok_or_else(|| Error::conflict("产物正文缺失"))?;
        Ok(meta)
    }

    pub(crate) async fn delete_artifact_set(
        &self,
        project: i64,
        build: &BuildRow,
        number: i64,
        set_id: i64,
        actor: &str,
    ) -> Result<DeletionJob, Error> {
        if !build.status.is_terminal() {
            return Err(Error::conflict(format!(
                "构建 #{number} 运行中/排队中，不可删除产物集"
            )));
        }
        let job = self
            .enqueue_set(project, build.id, set_id, actor)
            .await
            .map_err(|error| match error {
                sisyphus_store::database::StoreError::NotFound(_) => {
                    Error::resource_not_found("产物集不存在")
                }
                other => Error::internal("产物集删除入队", &other),
            })?;
        Ok(job)
    }

    pub(crate) async fn artifact_by_name(
        &self,
        build: i64,
        artifact: &str,
    ) -> Result<ArtifactMeta, Error> {
        let matches: Vec<_> = self
            .list_by_build(build)
            .await?
            .into_iter()
            .filter(|meta| meta.name == artifact)
            .collect();
        let meta = match matches.as_slice() {
            [] => {
                return Err(Error::resource_not_found(format!("产物 {artifact} 不存在")));
            }
            [meta] => meta.clone(),
            _ => {
                return Err(Error::conflict(format!(
                    "产物 {artifact} 存在多个任务版本，请使用任务范围接口"
                )));
            }
        };
        Ok(meta)
    }
}
