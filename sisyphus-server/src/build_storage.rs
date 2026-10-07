//! Build storage settings: redaction, validation and immutable process snapshots.
use sisyphus_store::instance_settings::BuildStorageSettings;

/// Public S3 connection fields; credentials are represented only by state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct S3SettingsView {
    /// HTTP(S) endpoint.
    pub endpoint: String,
    /// Signing region.
    pub region: String,
    /// Bucket.
    pub bucket: String,
    /// Object prefix.
    pub prefix: String,
    /// Path-style addressing.
    pub path_style: bool,
    /// Extra TLS CA file.
    pub ca_path: Option<String>,
    /// Both required credentials have been saved.
    pub credentials_configured: bool,
}

/// Redacted values for one settings snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageView {
    /// Common artifact and log archive destination for new builds.
    pub build_data_backend: String,
    /// NULL explicitly means unconfigured.
    pub s3: Option<S3SettingsView>,
}

pub(crate) struct SettingsView {
    pub saved: StorageView,
    pub effective: StorageView,
    pub pending_restart: Vec<String>,
}

impl SettingsView {
    pub(crate) fn new(
        saved: &BuildStorageSettings,
        effective: &BuildStorageSettings,
        key: &crate::security::MasterKey,
    ) -> Result<Self, crate::identity::Error> {
        let saved_view = StorageView::from(saved);
        let effective_view = StorageView::from(effective);
        let mut pending_restart = Vec::new();
        if saved_view.build_data_backend != effective_view.build_data_backend {
            pending_restart.push("build_data_backend".into());
        }
        let plaintext = |ciphertext: &Option<Vec<u8>>| {
            ciphertext
                .as_deref()
                .map(|bytes| {
                    crate::security::decrypt(key, bytes)
                        .map_err(|_| crate::identity::Error::Encryption)
                })
                .transpose()
        };
        if saved_view.s3 != effective_view.s3
            || plaintext(&saved.s3_access_key_ciphertext)?
                != plaintext(&effective.s3_access_key_ciphertext)?
            || plaintext(&saved.s3_secret_key_ciphertext)?
                != plaintext(&effective.s3_secret_key_ciphertext)?
        {
            pending_restart.push("s3".into());
        }
        Ok(Self {
            saved: saved_view,
            effective: effective_view,
            pending_restart,
        })
    }
}

impl From<&BuildStorageSettings> for StorageView {
    fn from(row: &BuildStorageSettings) -> Self {
        Self {
            build_data_backend: row.build_data_backend.clone(),
            s3: row.s3_endpoint.as_ref().map(|endpoint| S3SettingsView {
                endpoint: endpoint.clone(),
                region: row.s3_region.clone().unwrap_or_default(),
                bucket: row.s3_bucket.clone().unwrap_or_default(),
                prefix: row.s3_prefix.clone(),
                path_style: row.s3_path_style,
                ca_path: row.s3_ca_path.clone(),
                credentials_configured: row.s3_access_key_ciphertext.is_some()
                    && row.s3_secret_key_ciphertext.is_some(),
            }),
        }
    }
}

/// Complete storage group update, independent of SMTP and other settings.
pub struct StorageInput {
    /// local or s3; default choice is always local.
    pub build_data_backend: String,
    /// NULL clears S3 only when no S3 build or object references remain.
    pub s3: Option<S3Input>,
}

/// S3 connection input. Omitted credential fields preserve saved credentials.
pub struct S3Input {
    /// HTTP(S) endpoint.
    pub endpoint: String,
    /// Signing region.
    pub region: String,
    /// Bucket.
    pub bucket: String,
    /// Object prefix.
    pub prefix: String,
    /// Path-style addressing.
    pub path_style: bool,
    /// Extra CA file; relative paths resolve from the data directory.
    pub ca_path: Option<String>,
    /// Replacement access key; omit to keep.
    pub access_key_id: Option<String>,
    /// Replacement secret key; omit to keep.
    pub secret_access_key: Option<String>,
}

pub(crate) fn default_storage() -> BuildStorageSettings {
    BuildStorageSettings::default()
}

fn invalid() -> crate::identity::Error {
    crate::identity::Error::Validation(
        crate::identity::ValidationKind::BuildStorage,
        vec![crate::identity::ValidationIssue {
            path: "s3".into(),
            message: "请提供完整有效的 S3 连接、凭据和 CA 配置；S3 后端必须配置连接".into(),
        }],
    )
}

pub(crate) fn decode(
    row: &BuildStorageSettings,
    key: &crate::security::MasterKey,
) -> Result<Option<crate::config::S3Config>, crate::identity::Error> {
    let Some(endpoint) = &row.s3_endpoint else {
        return Ok(None);
    };
    let decrypt = |ciphertext: &Option<Vec<u8>>| {
        let bytes = crate::security::decrypt(
            key,
            ciphertext
                .as_deref()
                .ok_or(crate::identity::Error::Encryption)?,
        )
        .map_err(|_| crate::identity::Error::Encryption)?;
        String::from_utf8(bytes).map_err(|_| crate::identity::Error::Encryption)
    };
    Ok(Some(crate::config::S3Config {
        endpoint: endpoint.clone(),
        region: row.s3_region.clone().ok_or_else(invalid)?,
        bucket: row.s3_bucket.clone().ok_or_else(invalid)?,
        prefix: row.s3_prefix.clone(),
        path_style: row.s3_path_style,
        ca_path: row.s3_ca_path.as_ref().map(Into::into),
        access_key_id: decrypt(&row.s3_access_key_ciphertext)?,
        secret_access_key: decrypt(&row.s3_secret_key_ciphertext)?,
    }))
}

pub(crate) async fn validate(
    input: StorageInput,
    previous: &BuildStorageSettings,
    key: &crate::security::MasterKey,
    data_dir: &std::path::Path,
) -> Result<BuildStorageSettings, crate::identity::Error> {
    if !matches!(input.build_data_backend.as_str(), "local" | "s3") {
        return Err(invalid());
    }
    let Some(s3) = input.s3 else {
        if input.build_data_backend == "s3" {
            return Err(invalid());
        }
        return Ok(default_storage());
    };
    let endpoint = url::Url::parse(s3.endpoint.trim()).map_err(|_| invalid())?;
    if !matches!(endpoint.scheme(), "http" | "https")
        || endpoint.host_str().is_none()
        || !endpoint.username().is_empty()
        || endpoint.password().is_some()
        || endpoint.query().is_some()
        || endpoint.fragment().is_some()
    {
        return Err(invalid());
    }
    let region = s3.region.trim().to_owned();
    let bucket = s3.bucket.trim().to_owned();
    let prefix = s3.prefix.trim().trim_matches('/').to_owned();
    if region.is_empty()
        || region.len() > 256
        || bucket.is_empty()
        || bucket.len() > 255
        || bucket.contains(['/', '\\', ' '])
        || bucket.contains("..")
        || prefix.contains('\\')
        || prefix.contains("..")
        || prefix.len() > 512
    {
        return Err(invalid());
    }
    let credential = |submitted: Option<String>,
                      existing: &Option<Vec<u8>>|
     -> Result<Vec<u8>, crate::identity::Error> {
        match submitted {
            Some(value)
                if !value.is_empty() && value.len() <= 4096 && !value.contains(['\r', '\n']) =>
            {
                if let Some(ciphertext) = existing {
                    let plaintext = crate::security::decrypt(key, ciphertext)
                        .map_err(|_| crate::identity::Error::Encryption)?;
                    if plaintext == value.as_bytes() {
                        return Ok(ciphertext.clone());
                    }
                }
                crate::security::encrypt(key, value.as_bytes())
                    .map_err(|_| crate::identity::Error::Encryption)
            }
            Some(_) => Err(invalid()),
            None => existing.clone().ok_or_else(invalid),
        }
    };
    let ca_path = s3
        .ca_path
        .filter(|path| !path.trim().is_empty())
        .map(|path| {
            let path = std::path::PathBuf::from(path.trim());
            if path.is_absolute() {
                path
            } else {
                data_dir.join(path)
            }
        });
    let row = BuildStorageSettings {
        build_data_backend: input.build_data_backend,
        s3_endpoint: Some(endpoint.as_str().trim_end_matches('/').into()),
        s3_region: Some(region),
        s3_bucket: Some(bucket),
        s3_prefix: prefix,
        s3_path_style: s3.path_style,
        s3_ca_path: ca_path.map(|p| p.display().to_string()),
        s3_access_key_ciphertext: Some(credential(
            s3.access_key_id,
            &previous.s3_access_key_ciphertext,
        )?),
        s3_secret_key_ciphertext: Some(credential(
            s3.secret_access_key,
            &previous.s3_secret_key_ciphertext,
        )?),
    };
    let config = decode(&row, key)?.ok_or_else(invalid)?;
    let client = sisyphus_store::object_store::S3Client::new(&config).map_err(|_| invalid())?;
    client.head_bucket().await.map_err(|_| {
        crate::identity::Error::Validation(
            crate::identity::ValidationKind::BuildStorage,
            vec![crate::identity::ValidationIssue {
                path: "s3".into(),
                message: "S3 后端不可用，请检查连接、凭据和 bucket".into(),
            }],
        )
    })?;
    Ok(row)
}

pub(crate) async fn load(
    config: &mut crate::config::Config,
    repo: &sisyphus_store::instance_settings::InstanceSettingsRepo,
) -> Result<BuildStorageSettings, String> {
    let row = repo
        .get_build_storage()
        .await
        .map_err(|_| "存储设置读取失败")?;
    let key = crate::security::ensure_master_key(&config.master_key_path)
        .map_err(|_| "主密钥读取失败")?;
    config.s3 = decode(&row, &key).map_err(|_| "S3 凭据解密失败")?;
    config.build_data_backend = crate::config::BuildDataBackend::parse(&row.build_data_backend)
        .map_err(|_| "构建后端字段非法")?;
    Ok(row)
}
