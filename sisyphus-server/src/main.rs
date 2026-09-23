//! sisyphus-server bin 薄壳（ADR-0009）：模块实现在库面（`sisyphus_server`），
//! 这里只做启动路径：解析 CLI → 合并配置（ADR-0010）→ 初始化 tracing
//! （ADR-0019）→ 存储底座开池+迁移（B2a-T2）→ 绑定双端口 →
//! REST（axum）与 gRPC（tonic）并行 serve。

use std::path::PathBuf;
use std::sync::Arc;

use clap::{Parser, Subcommand};

use sisyphus_server::config::{Config, LogFormat, Overrides};
use sisyphus_server::{api, grpc, sched, store};

/// sisyphus Server
#[derive(Parser, Debug)]
#[command(name = "sisyphus-server", version, about)]
struct Args {
    /// 单一数据落点（默认 ./data，内含数据库、artifacts/、backups/）
    #[arg(long, default_value = "./data")]
    data_dir: PathBuf,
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
    /// 新终态日志归档后端 local/s3（有 S3 时默认 s3）。
    #[arg(long)]
    log_archive_backend: Option<String>,
    /// 子命令（无子命令 = 默认 serve 行为，ADR-0010）。`admin create` 是
    /// headless 引导等价（票 B5-T8，setup wizard 的 CLI 形态）。
    #[command(subcommand)]
    command: Option<Command>,
}

/// 子命令（票 B5-T8，ADR-0010 headless 引导）。
#[derive(Subcommand, Debug)]
enum Command {
    /// 建立首个全局管理员（headless 引导，setup wizard 等价）。
    Admin(AdminArgs),
}

/// `admin` 子命令的参数（承载 `admin` 下的 sub-subcommand，当前仅 `create`）。
#[derive(Parser, Debug)]
struct AdminArgs {
    /// `admin` 下的子命令（当前仅 `create`：建首个全局管理员）。
    #[command(subcommand)]
    admin_command: AdminCommand,
}

/// `admin <子命令>` 的子命令集（当前仅 `create`）。
#[derive(Subcommand, Debug)]
enum AdminCommand {
    /// 建立首个全局管理员。实例已初始化则拒；密码经 stdin
    /// 读取（`--password-stdin` 或交互 prompt），不走 argv 明文。
    Create {
        /// 管理员用户名（1-64 位字母/数字/`_`/`.`/`-`）。
        username: String,
        /// 从 stdin 读密码（一行，不含换行）；不给则交互 prompt 输入。
        /// 密码永不经 argv（防 shell history / 进程列表泄露）。
        #[arg(long)]
        password_stdin: bool,
    },
}

impl From<&Args> for Overrides {
    fn from(args: &Args) -> Self {
        Overrides {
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
            log_archive_backend: args.log_archive_backend.clone(),
        }
    }
}

#[tokio::main]
async fn main() {
    let mut args = Args::parse();

    // 子命令分发（票 B5-T8，ADR-0010 headless 引导）：`admin create` 走建号
    // 路径后退出，不起 server；无子命令走既有 serve 路径。借 match 判分支，
    // take() 移出 admin 参数（避免 `args` 部分移动后 serve 路径仍需 `&args`）。
    if args.command.is_some() {
        let Some(Command::Admin(admin)) = args.command.take() else {
            unreachable!("已判 is_some");
        };
        run_admin_create(&args, admin).await;
        return;
    }

    let config = match Config::load(
        args.data_dir.clone(),
        Overrides::from(&args),
        Overrides::from_env(),
    ) {
        Ok(config) => config,
        Err(e) => {
            eprintln!("配置加载失败：{e}");
            std::process::exit(2);
        }
    };
    init_tracing(&config);

    // 存储底座（B2a-T2）：开池+PRAGMA，有待应用迁移时先备份再前向迁移。
    let pool = match store::bootstrap(&config.data_dir).await {
        Ok(pool) => pool,
        Err(e) => {
            tracing::error!("存储初始化失败：{e}");
            std::process::exit(2);
        }
    };
    // 主密钥文件（票 B2b-T6，ADR-0015）：首启自动生成、已有文件不重生成；
    // 路径经 config 可改到独立卷。机密加密链的唯一锚点，启动失败即退出
    // （不带病运行——静默换钥 = 全部机密不可解）。
    let master_key = match sisyphus_server::secrets::ensure_master_key(&config.master_key_path) {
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
    let state = match api::AppState::new(
        pool.clone(),
        config.data_dir.clone(),
        config.registration_enabled,
        master_key,
        config.poll_interval_minutes,
        config.retention_days,
        config.metrics_auth,
    )
    .await
    {
        Ok(state) => state.with_artifact_transfer_limits(config.artifact_transfer_limits),
        Err(e) => {
            tracing::error!(error = %e, "组合根装配失败（日志读池）");
            std::process::exit(2);
        }
    };
    let state = match sisyphus_server::storage::prepare_s3(&pool, config.s3.as_ref()).await {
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
                .with_log_archive_backend(config.log_archive_backend)
        }
        Err(e) => {
            tracing::error!(error = %e, "S3 后端启动校验失败");
            std::process::exit(2);
        }
    };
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
        pool.clone(),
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
    let trigger_engine = sisyphus_server::trigger::TriggerEngine::new(
        state.engine.clone(),
        pool.clone(),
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
    let cleanup_pool = pool.clone();
    let cleanup_artifacts = config.data_dir.join(sisyphus_server::config::ARTIFACTS_DIR);
    let cleanup_retention = config.retention_days;
    let cleanup_log_retention = config.log_retention_days;
    let cleanup_s3 = state.s3.clone();
    let cleanup_task = tokio::spawn(async move {
        sisyphus_server::store::cleanup::run_daily_cleanup_with_log_retention(
            cleanup_pool,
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

/// `admin create` 子命令（票 B5-T8，ADR-0010 headless 引导）：建首个全局
/// 管理员后退出，不起 server。bootstrap 路径与 serve 同（Config::load 建目录
/// 布局 → store::bootstrap 开池+迁移 → ensure_master_key），但只取 pool，不建
/// AppState/router/grpc/scheduler。建号逻辑收敛在
/// [`sisyphus_server::admin::create_admin`]（可测库函数，setup wizard 等价）。
///
/// 密码永不经 argv：`--password-stdin` 走 stdin 一行；否则交互 prompt 经 stdin
/// 读一行（v1 文本读，TTY 不回显留 follow-up——文档明示 `--password-stdin`
/// 优先）。失败按 [`AdminCreateError`] 人读消息 exit 1。
async fn run_admin_create(args: &Args, admin: AdminArgs) {
    let AdminCommand::Create {
        username,
        password_stdin,
    } = admin.admin_command;

    let config = match Config::load(
        args.data_dir.clone(),
        Overrides::default(),
        Overrides::from_env(),
    ) {
        Ok(config) => config,
        Err(e) => {
            eprintln!("配置加载失败：{e}");
            std::process::exit(2);
        }
    };
    init_tracing(&config);

    let pool = match store::bootstrap(&config.data_dir).await {
        Ok(pool) => pool,
        Err(e) => {
            tracing::error!("存储初始化失败：{e}");
            eprintln!("存储初始化失败：{e}");
            std::process::exit(2);
        }
    };
    // 主密钥文件（与 serve 同装配）：冷部署先物化密钥，server 后续首启不复换钥。
    if let Err(e) = sisyphus_server::secrets::ensure_master_key(&config.master_key_path) {
        tracing::error!(path = %config.master_key_path.display(), "主密钥初始化失败：{e}");
        eprintln!("主密钥初始化失败：{e}");
        std::process::exit(2);
    }

    // 密码经 stdin（不走 argv 明文）。
    let password = match read_password(password_stdin) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("读取密码失败：{e}");
            std::process::exit(2);
        }
    };

    match sisyphus_server::admin::create_admin(&pool, &username, &password).await {
        Ok(user) => {
            println!(
                "全局管理员 {} 已创建（is_admin={}）",
                user.username, user.is_admin
            );
            println!("引导完成：实例已初始化，web setup wizard 不再进入。");
            std::process::exit(0);
        }
        Err(e) => {
            eprintln!("admin create 失败：{e}");
            std::process::exit(1);
        }
    }
}

/// 读密码：`--password-stdin` 走 stdin 一行；否则交互 prompt（打印提示到
/// stderr，从 stdin 读一行）。两种都经 stdin 文本读——密码永不上 argv。
/// v1 不做 TTY 不回显（跨平台 noecho 需终端模式切换，留 follow-up；文档
/// 明示 `--password-stdin` 优先用于脚本/pipe）。
fn read_password(password_stdin: bool) -> Result<String, String> {
    use std::io::{BufRead, BufReader, Write};
    if password_stdin {
        let mut line = String::new();
        BufReader::new(std::io::stdin())
            .read_line(&mut line)
            .map_err(|e| format!("stdin 读失败：{e}"))?;
        Ok(line.trim_end_matches(['\r', '\n']).to_string())
    } else {
        eprint!("输入管理员密码（最小 8 位，不回显）：");
        let _ = std::io::stderr().flush();
        let mut line = String::new();
        BufReader::new(std::io::stdin())
            .read_line(&mut line)
            .map_err(|e| format!("stdin 读失败：{e}"))?;
        eprintln!();
        Ok(line.trim_end_matches(['\r', '\n']).to_string())
    }
}
