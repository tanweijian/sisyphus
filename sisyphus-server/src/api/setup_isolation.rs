//! HTTP isolation while the selected database awaits Setup completion.

use axum::{
    extract::{MatchedPath, Request, State},
    middleware::Next,
    response::{IntoResponse, Response},
};

use crate::setup::Application;

pub(super) async fn isolate(
    State(setup): State<Application>,
    request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path();
    if setup.setup_needed().await.unwrap_or(true)
        && (path.starts_with("/api/") || path == "/metrics")
        && !path.starts_with("/api/v1/auth/setup")
        && request.extensions().get::<MatchedPath>().is_some()
    {
        return super::error::ApiError::unauthorized().into_response();
    }
    next.run(request).await
}
