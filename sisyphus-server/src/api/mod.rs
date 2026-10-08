//! REST HTTP adapter（ADR-0005/0010；票 B2a-T3/T4、B2b-T1/T2/T3/T4/T5）。
//!
//! - 业务端点全部挂 `/api/v1/` 前缀，统一 JSON 错误形态（[`error`]）。
//! - `/api/v1` 受保护段全局面挂两层中间件：认证（[`auth::require_auth`]，
//!   401，票 B2b-T1/T3：cookie 会话与 Bearer PAT 双通道）在外层先跑；
//!   CSRF 防护（[`csrf::csrf_protect`]，403，票 B2b-T2）在其内层——只拦
//!   「已认证且以 cookie 认证」的非安全方法请求（Bearer 天然免疫）。
//!   授权（403/404）不做全局中间件：角色是「项目 × 用户」函数，由各端点
//!   声明 [`policy`] 的 extractor 裁决（项目域票 B2b-T5；全局 admin 域票
//!   B2b-T4；矩阵本体在 [`crate::auth`]）。放行清单仅 login、register
//!   （开关限定，票 B2b-T4）、setup（healthz 与静态资源面不在 `/api/v1`
//!   下，天然不拦）。未匹配路由不走中间件，维持 JSON 404 兜底。
//! - handler 依赖经 [`AppState`] 注入；进程级能力由 [`crate::Server`] 组合根
//!   装配，测试与二进制共用同一装配；登录限流器为进程内状态，随 [`AppState`]
//!   存活（重启即清，票 B2b-T2）；注册开关从数据库加载启动快照并注入身份
//!   应用能力。管理页面保存后重启生效（#210）。
//! - `GET /healthz` 不鉴权、不查库，仅表进程存活（Docker HEALTHCHECK 探活，
//!   ADR-0010/0019）。
//! - Swagger UI 与 OpenAPI JSON 仅启用 dev-docs 的 debug 构建挂载。
//! - 非 `/api` 未命中路径走静态资源解析（web 模块：本地覆盖目录 → 内嵌
//!   sisyphus-web 产物 → SPA fallback 回 index.html，B2a-T5）。

pub mod agents;
pub mod artifact_repository;
pub mod artifact_transfer_settings;
pub mod artifacts;
pub mod audit;
pub mod auth;
pub mod builds;
pub mod consistency;
pub mod csrf;
pub mod deletions;
pub mod docs;
pub mod error;
pub mod favorites;
pub mod health;
pub mod instance_settings;
pub mod log_archives;
pub mod logs;
pub mod members;
pub mod metrics;
pub mod overview;
pub mod pipelines;
pub mod policy;
pub mod projects;
pub mod s3_config;
pub mod scm;
pub mod secrets;
pub mod smtp_config;
pub mod tokens;
pub mod triggers;
pub mod upgrade_packages;
pub mod users;

mod setup_isolation;
pub(crate) mod web;

use crate::agents::Application as AgentApplication;
use crate::api::error::ApiError;
pub use crate::config::ArtifactTransferLimits;
use crate::identity::Application as IdentityApplication;
use crate::management::{Application as ManagementApplication, Error as ManagementError};
use crate::pat::Application as PatApplication;
use crate::setup::Application as SetupApplication;
use axum::extract::State;
use axum::http::Uri;
use axum::middleware::{from_fn, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post, put};
use axum::{Extension, Router};
pub use docs::ApiDoc;
use std::path::PathBuf;

/// HTTP adapter capabilities assembled by the Server composition roots.
/// Database/runtime dependencies remain below these application interfaces.
#[derive(Clone)]
pub struct AppState {
    pub(crate) setup_app: SetupApplication,
    pub(crate) identity_app: IdentityApplication,
    pub(crate) management_app: ManagementApplication,
    pub(crate) agent_app: AgentApplication,
    pub(crate) pat_app: PatApplication,
    pub(crate) execution_app: crate::execution::Application,
    pub(crate) transfer_app: crate::transfer::Application,
    pub(crate) metrics_auth: bool,
}

/// 两种数据库后端共用的公开身份 handler。
pub(crate) fn identity_public_routes<S>(app: IdentityApplication) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/auth/login", post(auth::login))
        .route("/auth/register", post(auth::register))
        .with_state(app)
}

/// Agent registration routes shared by SQLite and PostgreSQL runtimes.
pub(crate) fn agent_public_routes<S>(app: AgentApplication) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/agent/register", post(agents::register))
        .layer(Extension(app))
}

/// Agent management, channel operations, and upgrade commands shared by both
/// database runtimes.
pub(crate) fn agent_protected_routes<S>(app: AgentApplication) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/agents/upgrade", post(agents::upgrade_all))
        .route("/agents", get(agents::list).post(agents::create))
        .route("/agents/{name}", get(agents::get_one).patch(agents::patch))
        .route("/agents/{name}/upgrade", post(agents::upgrade_one))
        .route(
            "/agents/{name}/workspace/list",
            post(agents::workspace_list),
        )
        .route(
            "/agents/{name}/workspace/clean",
            post(agents::workspace_clean),
        )
        .route("/agents/{name}/cache/list", post(agents::cache_list))
        .route("/agents/{name}/cache/delete", post(agents::cache_delete))
        .layer(Extension(app))
}

/// Upgrade package management routes shared by both database runtimes.
pub(crate) fn upgrade_package_protected_routes<S>(app: AgentApplication) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route(
            "/upgrade-packages",
            get(upgrade_packages::list).post(upgrade_packages::upload),
        )
        .route(
            "/upgrade-packages/{package_name}",
            delete(upgrade_packages::delete),
        )
        .layer(Extension(app))
}

/// Agent-token package download route shared by both database runtimes.
pub(crate) fn upgrade_package_agent_routes<S>(app: AgentApplication) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route(
            "/agent/upgrade-packages/{package_name}",
            get(upgrade_packages::download),
        )
        .layer(Extension(app))
}

/// 两种数据库后端共用的身份、用户、审计和全局配置 handler。
pub(crate) fn identity_protected_routes<S>(
    identity: IdentityApplication,
    pats: PatApplication,
) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    let routes = Router::new()
        .route("/auth/logout", post(auth::logout))
        .route("/auth/me", get(auth::me))
        .route("/auth/password", post(auth::change_password))
        .route("/users", get(users::list).post(users::create))
        .route("/users/directory", get(users::directory))
        .route("/users/{name}", patch(users::patch))
        .route("/users/{name}/password", put(users::reset_password))
        .route("/audit", get(audit::list))
        .route(
            "/config/instance",
            get(instance_settings::get).put(instance_settings::put),
        )
        .route("/config/smtp", get(smtp_config::get).put(smtp_config::put))
        .route(
            "/config/artifact-transfer",
            get(artifact_transfer_settings::get).put(artifact_transfer_settings::put),
        )
        .route("/config/s3", get(s3_config::get).put(s3_config::put))
        .route(
            "/config/s3/test-connection",
            post(s3_config::test_connection),
        )
        .with_state(identity);
    routes.merge(
        Router::new()
            .route("/auth/tokens", get(tokens::list).post(tokens::create))
            .route("/auth/tokens/{id}", delete(tokens::revoke))
            .with_state(pats),
    )
}

/// 两种数据库后端共用的项目管理、权限、收藏、机密、SCM 与删除 handler。
pub(crate) fn management_protected_routes<S>(management: ManagementApplication) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/user/pipeline-favorites", get(favorites::list))
        .route(
            "/user/pipeline-favorites/{name}/{pipeline}",
            put(favorites::add).delete(favorites::remove),
        )
        .route("/projects", get(projects::list).post(projects::create))
        .route("/projects/scm-probe", post(scm::scm_probe))
        .route("/projects/scm-branches", post(scm::scm_branches))
        .route("/project-deletions", get(deletions::list_projects))
        .route(
            "/project-deletions/{id}/retry",
            post(deletions::retry_project),
        )
        .route(
            "/projects/{name}",
            get(projects::get_one)
                .patch(projects::update)
                .delete(projects::remove),
        )
        .route(
            "/projects/{name}/test-connection",
            post(scm::test_connection),
        )
        .route(
            "/projects/{name}/scm-credential",
            put(scm::put_scm_credential),
        )
        .route(
            "/projects/{name}/members",
            get(members::list).put(members::replace),
        )
        .route("/projects/{name}/secrets", get(secrets::list_secrets))
        .route(
            "/projects/{name}/secrets/{secret}",
            put(secrets::put_secret).delete(secrets::delete_secret),
        )
        .with_state(management)
}

pub(crate) fn map_management_error(
    error: ManagementError,
    validation_summary: &'static str,
) -> ApiError {
    match error {
        ManagementError::Validation(issues) => ApiError::validation(
            validation_summary,
            issues
                .into_iter()
                .map(|issue| error::ValidationIssue {
                    path: issue.path,
                    message: issue.message,
                })
                .collect(),
        ),
        ManagementError::NotFound(message) => ApiError::resource_not_found(message),
        ManagementError::Forbidden(message) => ApiError::forbidden(message),
        ManagementError::Conflict(message) => ApiError::conflict(message),
        ManagementError::Storage => ApiError::internal("management application", &"持久化失败"),
        ManagementError::Encryption => {
            ApiError::internal("management application", &"安全材料处理失败")
        }
    }
}

/// Pipeline、Trigger、Build 与 Overview 共用同一组 handler 和认证层。
pub(crate) fn execution_routes<S>(application: crate::execution::Application) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/pipelines", get(pipelines::list))
        .route(
            "/projects/{name}/pipelines/{pipeline}",
            get(pipelines::get_definition).put(pipelines::put_definition),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/stats",
            get(pipelines::stats),
        )
        .route("/projects/{name}/builds", get(builds::list_project))
        .route(
            "/projects/{name}/pipelines/{pipeline}/builds",
            get(builds::list).post(builds::trigger),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/builds/{number}",
            get(builds::detail),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/builds/{number}/cancel",
            post(builds::cancel),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/builds/{number}/rerun",
            post(builds::rerun),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/triggers",
            get(triggers::list).post(triggers::create),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/triggers/{kind}",
            get(triggers::get_one).patch(triggers::patch),
        )
        .route("/overview", get(overview::get))
        .with_state(application)
}

/// Shared HTTP routes with business requests isolated until Setup completes.
pub(crate) fn setup_router(state: AppState, web_override_dir: PathBuf) -> Router {
    let setup = state.setup_app.clone();
    router(state, web_override_dir).layer(axum::middleware::from_fn_with_state(
        setup,
        setup_isolation::isolate,
    ))
}

/// REST Router 组合根：与二进制 main 相同的装配，测试经
/// `tower::ServiceExt::oneshot` 进程内驱动（Spec B2a：不起 socket、
/// 不 spawn 进程）。`web_override_dir` 是静态资源本地覆盖目录
/// （数据目录 `web/` 子目录，B2a-T5），不存在即纯内嵌。
pub fn router(state: AppState, web_override_dir: PathBuf) -> Router {
    // Public credentials (including one-shot Setup and Agent registration) do
    // not pass through user authentication or cookie CSRF middleware.
    let v1_public = auth::setup_routes(state.setup_app.clone())
        .merge(identity_public_routes::<()>(state.identity_app.clone()))
        .merge(agent_public_routes::<()>(state.agent_app.clone()));

    let v1_agent_artifacts = Router::new()
        .route(
            "/agent/log-archives/{job_id}/{attempt}",
            post(logs::agent_archive_upload),
        )
        .route(
            "/agent/log-archives/{job_id}/{attempt}/upload-url",
            post(logs::agent_archive_grant),
        )
        .route(
            "/agent/log-archives/{job_id}/{attempt}/complete",
            post(logs::agent_archive_complete),
        )
        .route(
            "/agent/artifacts/{job_id}/sets",
            post(artifacts::agent_create_set),
        )
        .route(
            "/agent/artifacts/{job_id}/sets/{set_id}/publish",
            post(artifacts::agent_publish_set),
        )
        .route(
            "/agent/artifacts/{job_id}/sets/{set_id}/file",
            get(artifacts::agent_set_file),
        )
        .route(
            "/agent/artifacts/{job_id}/preflight",
            post(artifacts::agent_preflight),
        )
        .route(
            "/agent/artifacts/{job_id}/{name}",
            post(artifacts::agent_upload),
        )
        .route(
            "/agent/artifacts/{job_id}/{name}/upload-url",
            post(artifacts::agent_upload_url),
        )
        .route(
            "/agent/artifacts/{job_id}/{name}/complete",
            post(artifacts::agent_complete),
        )
        .route(
            "/agent/artifacts/{job_id}/downloads/{source_job}/{name}",
            get(artifacts::agent_download),
        )
        .route_layer(from_fn_with_state(
            state.transfer_app.clone(),
            artifacts::require_agent_auth,
        ))
        .with_state(state.transfer_app.clone());

    let v1_protected = Router::new()
        .route(
            "/projects/{name}/artifact-deletions",
            get(deletions::list),
        )
        .route(
            "/projects/{name}/artifact-deletions/{id}/retry",
            post(deletions::retry),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/builds/{number}",
            delete(builds::remove),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/builds/{number}/jobs/{job}/attempts/{attempt}/logs",
            get(logs::download),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/builds/{number}/jobs/{job}/attempts/{attempt}/logs/stream",
            get(logs::stream),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/builds/{number}/artifacts",
            get(artifacts::list),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/builds/{number}/artifact-sets",
            get(artifacts::list_sets),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/builds/{number}/artifact-sets/{set_id}",
            delete(artifacts::delete_set),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/builds/{number}/artifact-sets/{set_id}/file",
            get(artifacts::download_set_file),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/builds/{number}/artifacts/{artifact}",
            get(artifacts::download),
        )
        .route(
            "/artifact-repository/artifacts",
            get(artifact_repository::list),
        )
        .route("/artifact-repository", get(artifact_repository::status))
        .route("/storage/consistency", get(consistency::get))
        .merge(upgrade_package_protected_routes::<crate::transfer::Application>(
            state.agent_app.clone(),
        ))
        // 全量升级（静态段置于 /agents/{name} 前，免被动态段捕获）。
        .merge(agent_protected_routes::<crate::transfer::Application>(state.agent_app.clone()))
        // 日志归档状态与维护端点由各 handler 的授权 extractor 裁决。
        .route("/log-archives", get(log_archives::backlog))
        .route("/log-archives/{job_id}/{attempt}/lost", post(log_archives::mark_lost))
        .route("/projects/{name}/pipelines/{pipeline}/builds/{number}/jobs/{job}/attempts/{attempt}/logs/status", get(log_archives::status))
        .with_state(state.transfer_app.clone());
    // All user routes share one ordering: authentication outside cookie CSRF,
    // then per-endpoint authorization. route_layer leaves unknown paths at 404.
    let v1_protected = v1_protected
        .merge(identity_protected_routes::<()>(
            state.identity_app.clone(),
            state.pat_app,
        ))
        .merge(management_protected_routes::<()>(state.management_app))
        .merge(execution_routes::<()>(state.execution_app))
        .route_layer(from_fn(csrf::csrf_protect))
        .route_layer(from_fn_with_state(
            state.identity_app.clone(),
            auth::require_auth,
        ));
    let metrics_auth = state.metrics_auth;
    let metrics_state = state.identity_app;
    let v1 = v1_public
        .merge(v1_agent_artifacts)
        .merge(upgrade_package_agent_routes::<()>(state.agent_app))
        .merge(v1_protected)
        .fallback(api_not_found);

    // /metrics（票 B5-T7，ADR-0019）：Prometheus 文本端点，挂根路由（非
    // /api/v1 下——Prometheus 抓取惯例路径）。鉴权按数据库启动快照：默认开
    // （Bearer PAT 任意登录角色，复用业务认证中间件）；关闭则公开，仅限
    // 可信内网。管理员保存后重启生效。不单开端口——与业务同端口
    // 8080，路由层合并进同一 app。
    let metrics_router = if metrics_auth {
        Router::new()
            .route("/metrics", get(metrics::get))
            .route_layer(from_fn_with_state(metrics_state, auth::require_auth))
    } else {
        Router::new().route("/metrics", get(metrics::get))
    };

    let app = Router::new()
        .route("/healthz", get(health::healthz))
        .merge(metrics_router)
        .nest("/api/v1", v1)
        .fallback_service(
            Router::new()
                .fallback(fallback)
                .with_state(web_override_dir),
        );

    // 开发期文档路由（Spec B2a §3：Swagger UI 挂载仅开发期；ADR-0005 只定
    // 「挂进路由」，显式启用 dev-docs 的 debug 构建暴露、release 不暴露）。
    #[cfg(all(debug_assertions, feature = "dev-docs"))]
    let app = {
        use utoipa::OpenApi as _;
        app.merge(
            utoipa_swagger_ui::SwaggerUi::new("/swagger-ui")
                .url("/api-docs/openapi.json", ApiDoc::openapi()),
        )
    };

    app
}

/// 根层未命中兜底：`/api` 前缀回统一 JSON 404（客户端可稳定解析错误形态，
/// 不落 SPA fallback）；其余走静态资源解析（B2a-T5：覆盖目录 → 内嵌 →
/// index.html fallback）。
async fn fallback(State(web_override_dir): State<PathBuf>, uri: Uri) -> Response {
    if uri.path().starts_with("/api") {
        api_not_found().await
    } else {
        web::serve(&web_override_dir, uri.path())
    }
}

/// `/api/v1` 层内未命中：统一 JSON 404。
async fn api_not_found() -> Response {
    ApiError::not_found().into_response()
}
