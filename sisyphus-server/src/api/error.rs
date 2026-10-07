//! REST 统一 JSON 错误形态：错误码 + message + detail（ADR-0005，Spec B2a §4）。
//!
//! 后续端点一律经 [`ApiError`] 落错误响应；schema 注册在
//! [`crate::api::docs`] 的 OpenAPI 契约里，前端按 `code` 分支、按 `detail`
//! 渲染（如 model 校验错误整组清单）。store 层错误经 [`From`] 映射进来，
//! handler 用 `?` 即落统一形态。

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use utoipa::ToSchema;

use sisyphus_store::database::StoreError;

/// 统一错误响应体。
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ErrorBody {
    /// 机器可读错误码（大写蛇形，如 `NOT_FOUND`、`VALIDATION_FAILED`）。
    pub code: String,
    /// 人读错误信息，可直接展示。
    pub message: String,
    /// 结构化补充（如校验错误清单）；无补充时缺省不输出。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<serde_json::Value>,
}

/// 校验错误条目：字段定位路径 + 人读信息（与 sisyphus-model 的
/// `ValidationError` 同形态，模型侧类型不透出 API 层）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ValidationIssue {
    /// 字段定位路径（如 `stages[0].jobs[1].steps[0].command`）。
    pub path: String,
    /// 人读错误描述。
    pub message: String,
}

/// 带 HTTP 状态的 API 错误：端点返回它即落统一 JSON 形态。
#[derive(Debug, Clone)]
pub struct ApiError {
    status: StatusCode,
    body: ErrorBody,
}

impl ApiError {
    /// 通用构造。
    pub fn new(
        status: StatusCode,
        code: impl Into<String>,
        message: impl Into<String>,
        detail: Option<serde_json::Value>,
    ) -> Self {
        Self {
            status,
            body: ErrorBody {
                code: code.into(),
                message: message.into(),
                detail,
            },
        }
    }

    /// 404：端点不存在（`/api` 前缀未命中的统一兜底）。
    pub fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "NOT_FOUND", "端点不存在", None)
    }

    /// 404：资源存在性（项目、pipeline 等）。
    pub fn resource_not_found(what: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, "NOT_FOUND", what, None)
    }

    /// 401：未认证或会话失效（认证中间件全局面统一形态，票 B2b-T1）。
    pub fn unauthorized() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "UNAUTHORIZED",
            "未认证或会话已过期",
            None,
        )
    }

    /// 403：已认证但权限不足（授权 extractor 档位判定、全局资源 admin 专属，
    /// 票 B2b-T5）；message 由调用侧给足语境（哪类操作、需要什么档）。
    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, "FORBIDDEN", message, None)
    }

    /// 422：输入校验失败，错误清单整组透传（Spec B2a §4）。
    pub fn validation(message: impl Into<String>, issues: Vec<ValidationIssue>) -> Self {
        Self::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "VALIDATION_FAILED",
            message,
            Some(serde_json::json!({ "errors": issues })),
        )
    }

    /// 403：CSRF 拒绝（cookie 认证的非安全方法请求跨源/缺同源凭证，
    /// 票 B2b-T2，ADR-0014）。
    pub fn csrf_rejected() -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            "CSRF_REJECTED",
            "跨站请求被拒绝（CSRF 防护：需同源 Origin 或 Sec-Fetch-Site）",
            None,
        )
    }

    /// 429：登录限流冷却中（票 B2b-T2，ADR-0014）；detail 携带剩余毫秒，
    /// 调用侧再补 `Retry-After` 头。
    pub fn too_many_requests(retry_after_ms: i64) -> Self {
        Self::new(
            StatusCode::TOO_MANY_REQUESTS,
            "RATE_LIMITED",
            "登录尝试过于频繁，请稍后再试",
            Some(serde_json::json!({ "retry_after_ms": retry_after_ms })),
        )
    }

    /// 409：状态冲突（唯一键、并发写等）。
    pub fn conflict(what: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, "CONFLICT", what, None)
    }

    /// 412：条件创建发现资源已存在；调用方应保留草稿并改名或打开已有资源。
    pub fn precondition_failed(what: impl Into<String>) -> Self {
        Self::new(
            StatusCode::PRECONDITION_FAILED,
            "PRECONDITION_FAILED",
            what,
            None,
        )
    }

    /// 504：上游（Agent 经通道查询）超时——Agent 在线但未在窗口内回响应帧
    /// （票 #76，ADR-0011/0012 列表经通道往返）。
    pub fn gateway_timeout(what: impl Into<String>) -> Self {
        Self::new(StatusCode::GATEWAY_TIMEOUT, "GATEWAY_TIMEOUT", what, None)
    }

    /// 500：内部错误（细节只进日志，不外泄）。
    pub fn internal(context: &str, err: &dyn std::fmt::Display) -> Self {
        tracing::error!(context, error = %err, "API 内部错误");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "INTERNAL",
            "服务内部错误，请稍后重试或查看服务端日志",
            None,
        )
    }

    /// HTTP 状态码（测试断言用）。
    pub fn status_code(&self) -> StatusCode {
        self.status
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(self.body)).into_response()
    }
}

impl From<StoreError> for ApiError {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::InvalidDefinition(errors) => ApiError::validation(
                "Pipeline 定义校验失败",
                errors
                    .into_iter()
                    .map(|e| ValidationIssue {
                        path: e.path,
                        message: e.message,
                    })
                    .collect(),
            ),
            StoreError::NotFound(what) => ApiError::resource_not_found(what),
            StoreError::PreconditionFailed(what) => ApiError::precondition_failed(what),
            StoreError::Unique(what) | StoreError::Conflict(what) => ApiError::conflict(what),
            other => ApiError::internal("store", &other),
        }
    }
}

impl From<crate::execution::Error> for ApiError {
    fn from(error: crate::execution::Error) -> Self {
        use crate::execution::Error;
        match error {
            Error::Definition(errors) => Self::validation(
                "Pipeline 定义校验失败",
                errors
                    .into_iter()
                    .map(|e| ValidationIssue {
                        path: e.path,
                        message: e.message,
                    })
                    .collect(),
            ),
            Error::NotFound(message) => Self::resource_not_found(message),
            Error::Conflict(message) => Self::conflict(message),
            Error::Precondition(message) => Self::precondition_failed(message),
            Error::Unavailable => Self::unauthorized(),
            Error::Storage => Self::internal("execution application", &"持久化失败"),
            Error::MissingCronSpec => Self::validation(
                "触发器 spec 缺失",
                vec![ValidationIssue {
                    path: "cron".into(),
                    message: "cron 触发器需提供 cron spec".into(),
                }],
            ),
            Error::NoScmPoll => Self::validation(
                "触发器输入校验失败",
                vec![ValidationIssue {
                    path: "kind".into(),
                    message: "无 SCM 项目不支持 poll 触发器".into(),
                }],
            ),
            Error::TriggerSpec(error) => {
                use crate::trigger::SpecError;
                let (path, message) = match error {
                    SpecError::Json(message) => ("spec", message),
                    SpecError::Cron(message) => ("spec.expr", message),
                    SpecError::Interval(message) => ("spec.interval_minutes", message),
                };
                Self::validation(
                    "触发器 spec 非法",
                    vec![ValidationIssue {
                        path: path.into(),
                        message,
                    }],
                )
            }
        }
    }
}

impl From<sisyphus_store::artifacts::publication::PublicationError> for ApiError {
    fn from(error: sisyphus_store::artifacts::publication::PublicationError) -> Self {
        use sisyphus_store::artifacts::publication::PublicationError;
        match error {
            PublicationError::Validation(message) => Self::validation(message, vec![]),
            PublicationError::Conflict(message) | PublicationError::Missing(message) => {
                Self::conflict(message)
            }
            PublicationError::Backend(message) => Self::internal("产物发布", &message),
        }
    }
}

impl From<crate::transfer::Error> for ApiError {
    fn from(error: crate::transfer::Error) -> Self {
        use crate::transfer::Error;
        match error {
            Error::Validation(message, issues) => Self::validation(
                message,
                issues
                    .into_iter()
                    .map(|issue| ValidationIssue {
                        path: issue.path,
                        message: issue.message,
                    })
                    .collect(),
            ),
            Error::NotFound(message) => Self::resource_not_found(message),
            Error::Conflict(message) => Self::conflict(message),
            Error::Internal(context, message) => Self::internal(context, &message),
            Error::Store(error) => error.into(),
            Error::Publication(error) => error.into(),
        }
    }
}

/// 解析 JSON 请求体：语法/形态错误统一落 422 校验形态（不经 axum 默认的
/// 纯文本拒绝，`/api` 面错误形态全程可被客户端稳定解析）。
pub(crate) fn parse_body<T: DeserializeOwned>(body: &[u8]) -> Result<T, ApiError> {
    serde_json::from_slice(body).map_err(|e| {
        ApiError::validation(
            "请求体不是合法 JSON 或形态不符",
            vec![ValidationIssue {
                path: "$".into(),
                message: e.to_string(),
            }],
        )
    })
}

/// Credential-bearing requests must not repeat values or unknown keys from
/// serde's diagnostics, which can contain pasted secrets.
pub(crate) fn parse_secret_body<T: DeserializeOwned>(body: &[u8]) -> Result<T, ApiError> {
    serde_json::from_slice(body).map_err(|_| {
        ApiError::validation(
            "请求体不是合法 JSON 或形态不符",
            vec![ValidationIssue {
                path: "$".into(),
                message: "请检查字段名称和输入类型".into(),
            }],
        )
    })
}
