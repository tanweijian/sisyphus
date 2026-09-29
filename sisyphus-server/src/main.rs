//! sisyphus-server bin 薄壳（ADR-0009）：模块实现在库面（`sisyphus_server`），
//! 这里只做启动路径：解析 CLI → 合并配置（ADR-0010）→ 初始化 tracing
//! （ADR-0019）→ 存储底座开池+迁移（B2a-T2）→ 绑定双端口 →
//! REST（axum）与 gRPC（tonic）并行 serve。

use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser;

use sisyphus_persistence::SqlitePersistence;
use sisyphus_server::config::{Config, LogFormat, Overrides, resolve_data_dir};
use sisyphus_server::database_config::{DatabaseConfig, DatabaseOverrides};
use sisyphus_server::{api, grpc, sched};

/// sisyphus Server
#[derive(Parser, Debug)]
#[command(name = "sisyphus-server", version, about)]
struct Args {
    /// Relational backend (sqlite or postgresql).
    #[arg(long)]
    database_backend: Option<String>,
    /// PostgreSQL host.
    #[arg(long)]
    postgres_host: Option<String>,
    /// PostgreSQL port.
    #[arg(long)]
    postgres_port: Option<u16>,
    /// PostgreSQL database.
    #[arg(long)]
    postgres_database: Option<String>,
    /// PostgreSQL application account.
    #[arg(long)]
    postgres_username: Option<String>,
    /// PostgreSQL password.
    #[arg(long)]
    postgres_password: Option<String>,
    /// PostgreSQL TLS mode (verify-full or disable).
    #[arg(long)]
    postgres_tls: Option<String>,
    /// Trusted PostgreSQL CA file.
    #[arg(long)]
    postgres_ca_path: Option<String>,
    /// 单一数据落点（显式 CLI 优先于 SISYPHUS_DATA_DIR，默认 ./data）
    #[arg(long)]
    data_dir: Option<PathBuf>,
    /// REST API 监听地址（CLI 覆盖层，默认 0.0.0.0:8080）
    #[arg(long)]
    rest_addr: Option<String>,
    /// Agent gRPC 通道监听地址（CLI 覆盖层，默认 127.0.0.1:50051）
    #[arg(long)]
    grpc_addr: Option<String>,
    /// 日志级别（CLI 覆盖层，默认 info）
    #[arg(long)]
    log_level: Option<String>,
    /// 日志格式 json/pretty（CLI 覆盖层，默认 json）
    #[arg(long)]
    log_format: Option<String>,
    /// 用户自注册开关（CLI 覆盖层，默认 false：register 403，账号由全局
    /// 管理员建立）
    #[arg(long)]
    registration_enabled: Option<bool>,
    /// 主密钥文件路径（CLI 覆盖层，默认 <data-dir>/master.key：首启自动生成，
    /// 可改到独立卷；相对路径按相对数据目录解析）
    #[arg(long)]
    master_key_path: Option<String>,
    /// 日志/产物 per-build 保留期天数（CLI 覆盖层，默认 30，ADR-0013：每日
    /// 扫描清理过期构建数据，构建记录永久保留）
    #[arg(long)]
    retention_days: Option<i64>,
    /// 独立日志归档保留期（天，默认 30）
    #[arg(long)]
    log_retention_days: Option<i64>,
    /// /metrics 端点鉴权开关（CLI 覆盖层，默认开，ADR-0019：Prometheus
    /// 抓取可关，仅限可信内网）
    #[arg(long)]
    metrics_auth: Option<bool>,
    /// 构建产物与终态日志归档共同使用的后端 local/s3。
    #[arg(long)]
    build_data_backend: Option<String>,
    /// Deprecated log-only setting; accepted only when it agrees with artifacts.
    #[arg(long, hide = true)]
    log_archive_backend: Option<String>,
}

impl From<&Args> for Overrides {
    fn from(args: &Args) -> Self {
        Overrides {
            database: DatabaseOverrides {
                backend: args.database_backend.clone(),
                host: args.postgres_host.clone(),
                port: args.postgres_port.map(|port| port.to_string()),
                database: args.postgres_database.clone(),
                username: args.postgres_username.clone(),
                password: args.postgres_password.clone(),
                tls: args.postgres_tls.clone(),
                ca_path: args.postgres_ca_path.clone(),
            },
            rest_addr: args.rest_addr.clone(),
            grpc_addr: args.grpc_addr.clone(),
            log_level: args.log_level.clone(),
            log_format: args.log_format.clone(),
            registration_enabled: args.registration_enabled.map(|b| b.to_string()),
            master_key_path: args.master_key_path.clone(),
            retention_days: args.retention_days.map(|n| n.to_string()),
            log_retention_days: args.log_retention_days.map(|n| n.to_string()),
            metrics_auth: args.metrics_auth.map(|b| b.to_string()),
            s3_endpoint: None,
            s3_region: None,
            s3_bucket: None,
            s3_prefix: None,
            s3_access_key_id: None,
            s3_secret_access_key: None,
            s3_path_style: None,
            s3_ca_path: None,
            build_data_backend: args.build_data_backend.clone(),
            log_archive_backend: args.log_archive_backend.clone(),
        }
    }
}

#[tokio::main]
async fn main() {
    let args = Args::parse();
    let env = Overrides::from_env();
    let (data_dir, data_dir_source) = resolve_data_dir(
        args.data_dir.clone(),
        std::env::var("SISYPHUS_DATA_DIR").ok().as_deref(),
    );

    let config = match Config::load(data_dir, Overrides::from(&args), env) {
        Ok(mut config) => {
            config.data_dir_source = data_dir_source;
            config
        }
        Err(e) => {
            eprintln!("配置加载失败：{e}");
            std::process::exit(2);
        }
    };
    init_tracing(&config);
    let lock_path = config.data_dir.join("server.lock");
    let instance_lock = match std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
    {
        Ok(file) => file,
        Err(error) => {
            tracing::error!(%error, "无法打开实例锁文件");
            std::process::exit(2);
        }
    };
    if let Err(error) = instance_lock.try_lock() {
        tracing::error!(%error, "另一个 Server 已占用该数据目录");
        std::process::exit(2);
    }

    if !matches!(config.database, DatabaseConfig::Sqlite) {
        if let Err(error) = sisyphus_server::database_runtime::serve(config).await {
            tracing::error!(%error, "Setup / PostgreSQL 认证服务启动失败");
            std::process::exit(2);
        }
        return;
    }

    // 存储底座（B2a-T2）：开池+PRAGMA，有待应用迁移时先备份再前向迁移。
    let stores = match sisyphus_storage::database::SqliteDatabase::open(
        &config.data_dir,
        &sisyphus_persistence::SQLITE_MIGRATIONS,
    )
    .await
    {
        Ok(database) => SqlitePersistence::from_database(database),
        Err(e) => {
            tracing::error!("存储初始化失败：{e}");
            std::process::exit(2);
        }
    };
    if let Err(error) = stores.builds().pin_legacy_data_backends().await {
        tracing::error!(%error, "旧构建存储后端固定失败");
        std::process::exit(2);
    }
    // 主密钥文件（票 B2b-T6，ADR-0015）：首启自动生成、已有文件不重生成；
    // 路径经 config 可改到独立卷。机密加密链的唯一锚点，启动失败即退出
    // （不带病运行——静默换钥 = 全部机密不可解）。
    let master_key = match sisyphus_server::security::ensure_master_key(&config.master_key_path) {
        Ok(key) => key,
        Err(e) => {
            tracing::error!(
                path = %config.master_key_path.display(),
                "主密钥初始化失败：{e}",
            );
            std::process::exit(2);
        }
    };
    // REST 组合根（B2a-T4）：池注入 repo，端点面见 api::router；注册开关
    // 随配置注入（票 B2b-T4）、主密钥随配置注入（票 B2b-T6）。日志存储
    // 随组合根装配（票 #73：读路径独立连接，ADR-0004）。
    let state = match api::AppState::from_persistence(
        stores,
        config.data_dir.clone(),
        config.registration_enabled,
        master_key,
        config.poll_interval_minutes,
        config.retention_days,
        config.metrics_auth,
    )
    .await
    {
        Ok(state) => state
            .with_artifact_transfer_limits(config.artifact_transfer_limits)
            .with_setup_paths(&config),
        Err(e) => {
            tracing::error!(error = %e, "组合根装配失败（日志读池）");
            std::process::exit(2);
        }
    };
    let state = match state.persistence.prepare_s3(config.s3.as_ref()).await {
        Ok(s3) => {
            if let Some(client) = s3.as_ref() {
                let view = client.public_view();
                tracing::info!(
                    endpoint = %view.endpoint,
                    region = %view.region,
                    bucket = %view.bucket,
                    prefix = %view.prefix,
                    "S3 后端已启用"
                );
            }
            state
                .with_s3(s3)
                .with_log_archive_backend(config.build_data_backend)
        }
        Err(e) => {
            tracing::error!(error = %e, "S3 后端启动校验失败");
            std::process::exit(2);
        }
    };
    // Dedicated startup output: never pass this secret through tracing or an API response.
    if let Some(token) = state
        .setup_access
        .as_ref()
        .and_then(|access| access.take_startup_token())
    {
        eprintln!("\nSisyphus Setup Token (本次启动有效): {token}\n");
    }
    state.start_multipart_cleanup();
    let deletion_state = state.clone();
    let deletion_task = tokio::spawn(async move {
        sisyphus_server::deletion::run(deletion_state).await;
    });
    // 静态资源本地覆盖目录（B2a-T5）：数据目录 web/ 子目录，不存在即纯内嵌。
    let web_override_dir = config.data_dir.join(sisyphus_server::config::WEB_DIR);

    // 调度装配（票 B2c-T4，ADR-0008）：会话注册表（grpc 面 + REST 经通道查询
    // 共享，票 #76）→ 下发端口（真实通道）→ 调度循环（事件驱动，共享 engine
    // + 事件总线）。会话注册表随 AppState 单例（main 与 grpc::service 同源）；
    // 调度循环与 gRPC 服务同生命周期（server 进程即调度进程，单实例纪律）。
    let sessions = state.agent_sessions.clone();
    let dispatcher = Arc::new(grpc::GrpcDispatcher::new(sessions.clone()));
    let scheduler = sched::Scheduler::new(
        state.engine.clone(),
        &state.persistence,
        dispatcher,
        config.orphan_grace_minutes,
    );
    let scheduler_handle = scheduler.handle();
    let scheduler_state = state.clone();
    let sched_task = tokio::spawn(async move {
        // 启动从库重建（running/queued/unknown 任务、挂起取消与待补发升级指令
        // 补发）后进入事件驱动循环。
        if let Err(e) = scheduler.reconstruct().await {
            tracing::error!(error = %e, "调度状态重建失败");
        }
        scheduler.run(scheduler_state.bus.clone()).await;
    });
    // 构建终态通知（票 B5-T5，ADR-0006/0014/0015）：终态构建按 pipeline 级
    // notification 配置经全局 SMTP 配置发邮件（失败必发、成功按 on_success）。
    // SmtpSender 持主密钥解密 SMTP 密码；未配置 / 收件人空 → 跳过并 trace，
    // 发送失败不判败不重试。生产 lettre 发送器注入（测试缝 trait 在 notify 模块）。
    let _notifier = sisyphus_server::notify::spawn_notifier(
        state.bus.clone(),
        state.clone(),
        sisyphus_server::notify::SmtpSender::new(state.master_key),
    );

    // 触发器装配（票 B2c-T6，ADR-0016）：触发引擎共享 engine + 事件总线，
    // 后台周期扫表（cron 按表达式命中触发、poll 按节奏轮询）。探测经 scm
    // trait 缝隔离——B5-T3 换入 [`scm::SystemScmProbe`]（真实 `git ls-remote` /
    // `svn info`，凭据解密后经 ASKPASS/递送、缺二进制清晰报错、错误不回显
    // 凭据），cron 不经探测照常工作。与 server 进程同生命周期（单实例纪律）。
    let trigger_engine = sisyphus_server::trigger::TriggerEngine::from_persistence(
        state.engine.clone(),
        &state.persistence,
        Arc::new(sisyphus_server::scm::SystemScmProbe::new(
            state.scm_credentials.clone(),
            state.master_key,
            sisyphus_server::scm::ScmBins::default(),
        )) as Arc<dyn sisyphus_server::scm::ScmProbe>,
    );
    let trigger_task = tokio::spawn(async move {
        trigger_engine
            .run(sisyphus_server::trigger::TRIGGER_LOOP_INTERVAL)
            .await;
    });

    // 保留策略每日清理（票 #78，ADR-0013）：日志与产物共享 per-build 保留期
    // （config `[retention] retention_days`，默认 30 天），低频后台任务清理
    // 过期构建的日志 chunk 与产物文件 + 元数据（空目录回收）；构建记录永久
    // 保留。删产物不碰 backups/（与迁移备份协同，ADR-0010）。与 trigger/心跳
    // 扫描同生命周期（server 进程即清理进程，单实例纪律）。
    let cleanup_persistence = state.persistence.clone();
    let cleanup_artifacts = config.data_dir.join(sisyphus_server::config::ARTIFACTS_DIR);
    let cleanup_retention = config.retention_days;
    let cleanup_log_retention = config.log_retention_days;
    let cleanup_s3 = state.s3.clone();
    let cleanup_task = tokio::spawn(async move {
        cleanup_persistence
            .run_daily_cleanup(
                cleanup_artifacts,
                cleanup_retention,
                cleanup_log_retention,
                cleanup_s3,
            )
            .await;
    });

    // 双端口先绑定再 serve（ADR-0005 端口合并策略推迟，各自独立监听）：
    // 任一端口被占即启动失败，不带病运行半个服务。
    let rest_addr: std::net::SocketAddr = config.rest_addr.parse().expect("配置层已校验监听地址");
    let grpc_addr: std::net::SocketAddr = config.grpc_addr.parse().expect("配置层已校验监听地址");
    let rest_listener = tokio::net::TcpListener::bind(rest_addr)
        .await
        .unwrap_or_else(|e| panic!("绑定 REST 端口 {rest_addr} 失败：{e}"));
    let grpc_listener = tokio::net::TcpListener::bind(grpc_addr)
        .await
        .unwrap_or_else(|e| panic!("绑定 gRPC 端口 {grpc_addr} 失败：{e}"));

    tracing::info!(
        rest_addr = %rest_addr,
        grpc_addr = %grpc_addr,
        data_dir = %config.data_dir.display(),
        "sisyphus-server 启动：REST + agent channel 双服务"
    );

    // 并行 serve：expect 收在各自 async 块内——任一出错即 panic 带崩整个
    // 进程，不带病运行半个服务。REST 侧带连接信息（login 限流的 per-IP
    // 键取直连地址，票 B2b-T2）。状态克隆给 gRPC/扫描共用（同一组合根，
    // 共享同一池）。
    let grpc_state = state.clone();
    let sweep_state = state.clone();
    let grpc_sessions = sessions.clone();
    let grpc_scheduler = scheduler_handle.clone();
    let rest = async {
        axum::serve(
            rest_listener,
            api::router(state, web_override_dir)
                .into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .expect("REST serve");
    };
    let grpc = async {
        tonic::transport::Server::builder()
            .add_service(grpc::service(grpc_state, grpc_sessions, grpc_scheduler))
            .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(
                grpc_listener,
            ))
            .await
            .expect("gRPC serve");
    };
    // 心跳超时扫描（票 B2c-T3，ADR-0007/0008）：45s 无心跳判离线。与
    // gRPC 服务同生命周期（server 进程即扫描进程，单实例调度纪律）。
    let sweep = tokio::spawn(grpc::heartbeat_sweep(sweep_state));
    tokio::select! {
        _ = rest => {}
        _ = grpc => {}
    }
    sweep.abort();
    sched_task.abort();
    trigger_task.abort();
    cleanup_task.abort();
    deletion_task.abort();
}

/// tracing 基础初始化（ADR-0019）：RUST_LOG 整体胜出，否则用配置级别
/// （附带 `sqlx=warn`，防逐条 SQL 刷屏）；Server 默认 stdout JSON，可切 pretty。
fn init_tracing(config: &Config) {
    use tracing_subscriber::EnvFilter;

    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new(format!("{},sqlx=warn", config.log_level)));
    match config.log_format {
        LogFormat::Json => {
            tracing_subscriber::fmt()
                .json()
                .with_env_filter(filter)
                .init();
        }
        LogFormat::Pretty => {
            tracing_subscriber::fmt()
                .pretty()
                .with_env_filter(filter)
                .init();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn omitted_cli_data_dir_leaves_environment_eligible() {
        let omitted = Args::try_parse_from(["sisyphus-server"]).expect("default arguments");
        assert_eq!(omitted.data_dir, None);
        let explicit = Args::try_parse_from(["sisyphus-server", "--data-dir", "/custom"])
            .expect("explicit data dir");
        assert_eq!(explicit.data_dir, Some(PathBuf::from("/custom")));
    }

    #[test]
    fn sqlite_instance_lock_rejects_a_second_server_handle() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/.test-temp");
        std::fs::create_dir_all(&root).expect("test root");
        let dir = tempfile::tempdir_in(root).expect("lock directory");
        let path = dir.path().join("server.lock");
        let first = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .expect("first lock handle");
        first.try_lock().expect("first server owns lock");

        let second = std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .expect("second lock handle");
        assert!(second.try_lock().is_err(), "second server must be rejected");

        drop(first);
        second
            .try_lock()
            .expect("lock is released after server exit");
    }
}
