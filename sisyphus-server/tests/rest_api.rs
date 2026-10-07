//! REST 进程内集成（Spec B2a 测试缝）：经与二进制相同的 Router 组合根做
//! oneshot 请求——不起 socket、不 spawn 进程，背后挂真实 store + 临时库。
//! 只测外部行为：HTTP 状态码与 JSON 形态。业务端点用例经
//! `common::setup_and_login` 过认证（票 B2b-T1 起无鉴权窗口关闭）；认证面
//! 自身的行为（setup/login/logout/me、中间件 401）在 `auth_rest.rs`。

use axum::http::{StatusCode, header};
use axum::response::Response;
use sisyphus_model::pipeline::Pipeline;

mod common;

use common::{TestApp, body_json, cookie_of, get, post, req_with_cookie};

/// 业务端点用例的已认证装配：app + 会话 cookie。
async fn authed_app() -> (TestApp, String) {
    let app = common::test_app().await;
    let cookie = common::setup_and_login(&app).await;
    (app, cookie)
}

/// 已认证 GET（业务端点用例的便捷形态）。
async fn authed_get(app: &TestApp, cookie: &str, path: &str) -> Response {
    req_with_cookie(app, "GET", path, None, Some(cookie)).await
}

async fn authed_post(app: &TestApp, cookie: &str, path: &str, body: &str) -> Response {
    req_with_cookie(app, "POST", path, Some(body.into()), Some(cookie)).await
}

async fn authed_put(app: &TestApp, cookie: &str, path: &str, body: &str) -> Response {
    req_with_cookie(app, "PUT", path, Some(body.into()), Some(cookie)).await
}

async fn authed_patch(app: &TestApp, cookie: &str, path: &str, body: &str) -> Response {
    req_with_cookie(app, "PATCH", path, Some(body.into()), Some(cookie)).await
}

fn assert_json_content_type(resp: &Response) {
    assert!(
        resp.headers()
            .get(header::CONTENT_TYPE)
            .expect("带 Content-Type")
            .to_str()
            .expect("ASCII")
            .starts_with("application/json")
    );
}

/// 最小合法 Pipeline 定义 JSON。
fn valid_definition() -> String {
    serde_json::json!({
        "name": "build",
        "stages": [{
            "name": "build",
            "jobs": [{
                "name": "compile",
                "steps": [{ "type": "shell", "config": { "command": "cargo build --release" } }]
            }]
        }]
    })
    .to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn healthz_returns_200_without_querying_store() {
    // healthz 不鉴权、不查库（ADR-0010/0019）：handler 无存储触碰，
    // 能答 200 即证进程存活语义（深度检查随可观测性批次接入）。
    let app = common::test_app().await;
    let resp = get(&app, "/healthz").await;

    assert_eq!(resp.status(), StatusCode::OK);
    assert_json_content_type(&resp);
    assert_eq!(body_json(resp).await, serde_json::json!({ "status": "ok" }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn api_unknown_path_returns_unified_json_404() {
    // /api 前缀未命中：统一 JSON 错误形态（错误码 + message），供客户端稳定
    // 解析；未匹配路由不经认证中间件，404 形态不因认证状态改变。
    let app = common::test_app().await;
    let resp = get(&app, "/api/v1/does-not-exist").await;

    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    assert_json_content_type(&resp);

    let body = body_json(resp).await;
    assert_eq!(body["code"], "NOT_FOUND");
    assert!(
        body["message"].as_str().is_some_and(|m| !m.is_empty()),
        "message 非空：{body}"
    );
}

/// Swagger UI 与 OpenAPI JSON 仅开发文档构建挂载（ADR-0005）。
#[cfg(all(debug_assertions, feature = "dev-docs"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn swagger_ui_browsable_and_openapi_json_fetchable() {
    use sisyphus_server::api::ApiDoc;
    use utoipa::OpenApi;

    let app = common::test_app().await;

    // UI：/swagger-ui 重定向到带斜杠的入口，入口本身 200 且是 HTML。
    let entry = get(&app, "/swagger-ui").await;
    assert!(
        entry.status().is_redirection() || entry.status() == StatusCode::OK,
        "swagger-ui 入口可达：{}",
        entry.status()
    );

    let page = get(&app, "/swagger-ui/").await;
    assert_eq!(page.status(), StatusCode::OK);
    assert!(
        page.headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("text/html")),
        "swagger-ui 返回 HTML"
    );

    // vendored JS 资产可读取，避免只有入口 HTML 而无法打开文档。
    let script = get(&app, "/swagger-ui/swagger-ui-bundle.js").await;
    assert_eq!(script.status(), StatusCode::OK);
    let script = common::body_text(script).await;
    assert!(script.contains("SwaggerUIBundle"), "返回 Swagger JS 资产");

    // OpenAPI JSON：可获取，且与组合根用的同一份 ApiDoc 完全一致。
    let resp = get(&app, "/api-docs/openapi.json").await;
    assert_eq!(resp.status(), StatusCode::OK);
    let served = body_json(resp).await;
    let expect: serde_json::Value =
        serde_json::from_str(&ApiDoc::openapi().to_json().expect("生成 OpenAPI JSON"))
            .expect("OpenAPI JSON");
    assert_eq!(served, expect, "HTTP 面与 ApiDoc 逐字一致");
}

/// 默认产品构建与 release 保持原 fallback，不暴露开发文档。
#[cfg(not(all(debug_assertions, feature = "dev-docs")))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn development_docs_are_not_served_in_product_build() {
    let app = common::test_app().await;
    std::fs::create_dir_all(&app.web).unwrap();
    let index = "<html>product-spa-entry</html>";
    std::fs::write(app.web.join("index.html"), index).unwrap();

    let spec = get(&app, "/api-docs/openapi.json").await;
    assert_eq!(spec.status(), StatusCode::NOT_FOUND);
    assert_json_content_type(&spec);
    assert_eq!(body_json(spec).await["code"], "NOT_FOUND");
    for path in [
        "/swagger-ui",
        "/swagger-ui/",
        "/swagger-ui/swagger-ui-bundle.js",
    ] {
        let response = get(&app, path).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_eq!(common::body_text(response).await, index, "{path}");
    }
}

/// tracer bullet 全链路（票 B2a-T4 AC + B2b-T1 实名操作人）：登录 →
/// 建项目 → PUT 非法定义 422 + 结构化校验错误清单 → PUT 合法定义
/// revision=1 → 再存 revision=2 → GET 读回与提交等价。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn definition_save_read_back_tracer_bullet() {
    let (app, cookie) = authed_app().await;

    // 1. 建项目。
    let resp = authed_post(
        &app,
        &cookie,
        "/api/v1/projects",
        r#"{ "name": "demo", "scm_type": "git", "scm_url": "https://example.com/repo", "default_branch": "main" }"#,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED, "建项目应 201");
    let project = body_json(resp).await;
    assert_eq!(project["name"], "demo");
    assert_eq!(project["scm_type"], "git");

    // 2. PUT 非法定义：多处违规整组透传（不短路）。
    let invalid = serde_json::json!({
        "name": "build",
        "parameters": [{
            "name": "target", "type": "string", "required": true, "default": null
        }],
        "stages": [{
            "name": "build",
            "when": "${SISY_WORKSPACE} == \"/x\"",
            "jobs": [{
                "name": "compile",
                "steps": [
                    { "type": "shell", "config": { "command": "   " } },
                    { "type": "shell", "config": { "command": "true", "when": "(a == \"b\"" } }
                ]
            }]
        }]
    })
    .to_string();
    let resp = authed_put(
        &app,
        &cookie,
        "/api/v1/projects/demo/pipelines/build",
        &invalid,
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::UNPROCESSABLE_ENTITY,
        "非法定义应 422"
    );
    assert_json_content_type(&resp);
    let body = body_json(resp).await;
    assert_eq!(body["code"], "VALIDATION_FAILED");
    let errors = body["detail"]["errors"]
        .as_array()
        .expect("detail.errors 应为数组");
    assert!(errors.len() >= 4, "四处违规应整组透传：{errors:?}");
    assert!(errors.iter().any(|e| {
        e["message"]
            .as_str()
            .is_some_and(|m| m.contains("必填参数必须带默认值"))
    }));
    assert!(errors.iter().any(|e| {
        e["path"]
            .as_str()
            .is_some_and(|p| p.starts_with("stages[0].jobs[0].steps["))
    }));
    // 每条错误都带 path + message（前端可定位渲染）。
    for e in errors {
        assert!(e["path"].as_str().is_some_and(|p| !p.is_empty()));
        assert!(e["message"].as_str().is_some_and(|m| !m.is_empty()));
    }

    // 3. PUT 合法定义：revision=1，操作人为登录用户实名（票 B2b-T1）。
    let resp = authed_put(
        &app,
        &cookie,
        "/api/v1/projects/demo/pipelines/build",
        &valid_definition(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "合法定义应 200");
    let saved = body_json(resp).await;
    assert_eq!(saved["revision"], 1, "首存 revision=1");
    assert_eq!(saved["operator"], "admin", "操作人为登录用户");
    assert!(saved["updated_at"].as_i64().is_some_and(|t| t > 0));

    // 4. 再存：revision=2。
    let resp = authed_put(
        &app,
        &cookie,
        "/api/v1/projects/demo/pipelines/build",
        &valid_definition(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_json(resp).await["revision"], 2, "续存 revision=2");

    // 5. GET：读回与提交等价（serde 反序列化成 model 类型比对）。
    let resp = authed_get(&app, &cookie, "/api/v1/projects/demo/pipelines/build").await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_json_content_type(&resp);
    let body = body_json(resp).await;
    assert_eq!(body["revision"], 2);
    assert_eq!(body["operator"], "admin");
    assert!(body["updated_at"].as_i64().is_some_and(|t| t > 0));
    let submitted: Pipeline =
        serde_json::from_str(&valid_definition()).expect("提交定义可反序列化");
    let read_back: Pipeline =
        serde_json::from_value(body["definition"].clone()).expect("读回定义应可反序列化");
    assert_eq!(read_back, submitted, "读回定义与提交等价");
    assert_eq!(read_back.stages.len(), 1);
    assert_eq!(read_back.stages[0].name, "build");
}

/// projects list / create / get 往返与错误面（票 B2a-T4 AC，已认证面）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn projects_round_trip() {
    let (app, cookie) = authed_app().await;

    let resp = authed_post(
        &app,
        &cookie,
        "/api/v1/projects",
        r#"{ "name": "alpha", "scm_type": "git", "scm_url": "https://example.com/a" }"#,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let alpha = body_json(resp).await;
    assert_eq!(alpha["name"], "alpha");
    assert_eq!(alpha["scm_type"], "git");
    assert!(alpha["default_branch"].is_null(), "git 默认分支可空");
    assert_eq!(alpha["pipeline_count"], 0, "新项目的流水线数量为零");
    assert!(alpha["id"].as_i64().is_some_and(|id| id > 0));

    let resp = authed_post(
        &app,
        &cookie,
        "/api/v1/projects",
        r#"{ "name": "beta", "scm_type": "svn", "scm_url": "https://svn.example.com/trunk" }"#,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);

    // list：全量、按名排序。
    let resp = authed_get(&app, &cookie, "/api/v1/projects").await;
    assert_eq!(resp.status(), StatusCode::OK);
    let list = body_json(resp).await;
    let names: Vec<&str> = list
        .as_array()
        .expect("清单应为数组")
        .iter()
        .map(|p| p["name"].as_str().expect("name"))
        .collect();
    assert_eq!(names, ["alpha", "beta"]);

    // get：字段等价读回；不存在 404 统一形态。
    let resp = authed_get(&app, &cookie, "/api/v1/projects/alpha").await;
    assert_eq!(resp.status(), StatusCode::OK);
    let mut detail = body_json(resp).await;
    assert_eq!(
        detail["effective_role"], "admin",
        "全局 admin 映射为项目 admin"
    );
    detail
        .as_object_mut()
        .expect("详情响应为对象")
        .remove("effective_role");
    assert_eq!(detail, alpha, "除详情专属角色外，项目字段与创建响应等价");

    let resp = authed_get(&app, &cookie, "/api/v1/projects/nope").await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    assert_eq!(body_json(resp).await["code"], "NOT_FOUND");

    // 重名 409。
    let resp = authed_post(
        &app,
        &cookie,
        "/api/v1/projects",
        r#"{ "name": "alpha", "scm_type": "git", "scm_url": "https://example.com/other" }"#,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CONFLICT);
    assert_eq!(body_json(resp).await["code"], "CONFLICT");

    // 输入校验 422：空名 + svn 带默认分支，错误清单整组。
    let resp = authed_post(
        &app,
        &cookie,
        "/api/v1/projects",
        r#"{ "name": "  ", "scm_type": "svn", "scm_url": "https://s.example/t", "default_branch": "trunk" }"#,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let body = body_json(resp).await;
    assert_eq!(body["code"], "VALIDATION_FAILED");
    let errors = body["detail"]["errors"].as_array().expect("错误清单");
    assert!(errors.len() >= 2, "空名与 svn 分支应都在：{errors:?}");

    // 请求体非法 JSON：同样落统一 422 形态。
    let resp = authed_post(&app, &cookie, "/api/v1/projects", "{ not json").await;
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body_json(resp).await["code"], "VALIDATION_FAILED");
}

/// 项目设置 PATCH：字段缺省保持不变，显式 null 清除默认分支；写入后
/// 返回真实项目行（含更新时间），并沿用 SCM/分支校验语义。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn project_patch_updates_metadata_with_patch_semantics() {
    let (app, cookie) = authed_app().await;

    let created = authed_post(
        &app,
        &cookie,
        "/api/v1/projects",
        r#"{ "name": "demo", "scm_type": "git", "scm_url": "https://example.com/old.git", "default_branch": "main" }"#,
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let before = body_json(created).await;

    // 缺省字段不动；URL 更新后返回的 updated_at 应不早于原值。
    let resp = authed_patch(
        &app,
        &cookie,
        "/api/v1/projects/demo",
        r#"{ "scm_url": "https://example.com/new.git" }"#,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let updated = body_json(resp).await;
    assert_eq!(updated["scm_url"], "https://example.com/new.git");
    assert_eq!(updated["default_branch"], "main");
    assert!(updated["updated_at"].as_i64() >= before["updated_at"].as_i64());

    // nullable 字段显式 null = 清除。
    let resp = authed_patch(
        &app,
        &cookie,
        "/api/v1/projects/demo",
        r#"{ "default_branch": null }"#,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let cleared = body_json(resp).await;
    assert_eq!(cleared["scm_url"], "https://example.com/new.git");
    assert!(cleared["default_branch"].is_null());

    // 与前端契约一致：空 URL、非 http(s) URL、svn 非空默认分支均 422。
    for (body, path) in [
        (r#"{ "scm_url": "   " }"#, "scm_url"),
        (r#"{ "scm_url": "ssh://example.com/repo" }"#, "scm_url"),
    ] {
        let resp = authed_patch(&app, &cookie, "/api/v1/projects/demo", body).await;
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let errors = body_json(resp).await["detail"]["errors"]
            .as_array()
            .cloned()
            .expect("校验错误清单");
        assert!(errors.iter().any(|e| e["path"] == path));
    }

    let svn = authed_post(
        &app,
        &cookie,
        "/api/v1/projects",
        r#"{ "name": "svn", "scm_type": "svn", "scm_url": "https://example.com/svn" }"#,
    )
    .await;
    assert_eq!(svn.status(), StatusCode::CREATED);
    let resp = authed_patch(
        &app,
        &cookie,
        "/api/v1/projects/svn",
        r#"{ "default_branch": "trunk" }"#,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body_json(resp).await["code"], "VALIDATION_FAILED");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn project_patch_permission_surface_is_stable() {
    let (app, admin_cookie) = authed_app().await;
    let created = authed_post(
        &app,
        &admin_cookie,
        "/api/v1/projects",
        r#"{ "name": "demo", "scm_type": "git", "scm_url": "https://example.com/repo", "default_branch": "main" }"#,
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);

    let user = authed_post(
        &app,
        &admin_cookie,
        "/api/v1/users",
        r#"{ "username": "member", "password": "member-password", "is_admin": false }"#,
    )
    .await;
    assert_eq!(user.status(), StatusCode::CREATED);
    let resp = authed_put(
        &app,
        &admin_cookie,
        "/api/v1/projects/demo/members",
        r#"[{ "username": "member", "role": "admin" }]"#,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let login = post(
        &app,
        "/api/v1/auth/login",
        r#"{ "username": "member", "password": "member-password" }"#,
    )
    .await;
    assert_eq!(login.status(), StatusCode::OK);
    let member_cookie = cookie_of(&login).expect("成员登录 cookie");

    let resp = authed_patch(
        &app,
        &member_cookie,
        "/api/v1/projects/demo",
        r#"{ "default_branch": "develop" }"#,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "项目 admin 可编辑");

    let resp = authed_patch(
        &app,
        &member_cookie,
        "/api/v1/projects/ghost",
        r#"{ "default_branch": "main" }"#,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND, "未知项目稳定 404");

    let user = authed_post(
        &app,
        &admin_cookie,
        "/api/v1/users",
        r#"{ "username": "viewer", "password": "viewer-password", "is_admin": false }"#,
    )
    .await;
    assert_eq!(user.status(), StatusCode::CREATED);
    let resp = authed_put(
        &app,
        &admin_cookie,
        "/api/v1/projects/demo/members",
        r#"[{ "username": "member", "role": "admin" }, { "username": "viewer", "role": "viewer" }]"#,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let login = post(
        &app,
        "/api/v1/auth/login",
        r#"{ "username": "viewer", "password": "viewer-password" }"#,
    )
    .await;
    let viewer_cookie = cookie_of(&login).expect("viewer 登录 cookie");
    let resp = authed_patch(
        &app,
        &viewer_cookie,
        "/api/v1/projects/demo",
        r#"{ "default_branch": "feature" }"#,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN, "普通成员稳定 403");

    let resp = get(&app, "/api/v1/projects/demo").await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "未认证稳定 401");
}

/// pipeline 定义端点的寻径错误面与非法 JSON（已认证面）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn definition_endpoint_error_surface() {
    let (app, cookie) = authed_app().await;

    // 项目不存在：PUT/GET 都 404。
    let resp = authed_put(
        &app,
        &cookie,
        "/api/v1/projects/nope/pipelines/build",
        &valid_definition(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    assert_eq!(body_json(resp).await["code"], "NOT_FOUND");

    let resp = authed_get(&app, &cookie, "/api/v1/projects/nope/pipelines/build").await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    // 项目在、pipeline 不在：GET 404。
    authed_post(
        &app,
        &cookie,
        "/api/v1/projects",
        r#"{ "name": "demo", "scm_type": "git", "scm_url": "https://example.com/repo" }"#,
    )
    .await;
    let resp = authed_get(&app, &cookie, "/api/v1/projects/demo/pipelines/ghost").await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    // 定义 JSON 不合 model 形态（字段类型错）：422 校验形态。
    let resp = authed_put(
        &app,
        &cookie,
        "/api/v1/projects/demo/pipelines/build",
        r#"{ "name": 123, "stages": [] }"#,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body_json(resp).await["code"], "VALIDATION_FAILED");

    // 完全非 JSON：422 统一形态（不走 axum 默认纯文本拒绝）。
    let resp = authed_put(
        &app,
        &cookie,
        "/api/v1/projects/demo/pipelines/build",
        "not json",
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_json_content_type(&resp);
    assert_eq!(body_json(resp).await["code"], "VALIDATION_FAILED");
}

/// 跨项目流水线总览：服务端返回可见范围内的稳定排序清单与总数；空项目
/// 不制造虚假条目，未认证请求仍由保护路由统一返回 401。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pipeline_list_returns_sorted_items_and_explicit_empty_shape() {
    let (app, cookie) = authed_app().await;

    for project in ["zeta", "alpha", "empty"] {
        let resp = authed_post(
            &app,
            &cookie,
            "/api/v1/projects",
            &format!(
                r#"{{ "name": "{project}", "scm_type": "git", "scm_url": "https://example.com/{project}" }}"#
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CREATED, "创建项目 {project}");
    }

    for (project, pipeline) in [("zeta", "release"), ("alpha", "main"), ("alpha", "build")] {
        let resp = authed_put(
            &app,
            &cookie,
            &format!("/api/v1/projects/{project}/pipelines/{pipeline}"),
            &valid_definition(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK, "保存 {project}/{pipeline}");
    }

    let resp = authed_get(&app, &cookie, "/api/v1/pipelines").await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(body["total"], 3);
    let items = body["items"].as_array().expect("items 数组");
    let keys: Vec<String> = items
        .iter()
        .map(|item| {
            format!(
                "{}/{}",
                item["project"].as_str().expect("project"),
                item["pipeline"].as_str().expect("pipeline")
            )
        })
        .collect();
    assert_eq!(keys, ["alpha/build", "alpha/main", "zeta/release"]);
    assert!(
        items
            .iter()
            .all(|item| item["updated_at"].as_i64().unwrap_or_default() > 0)
    );

    // 普通 viewer 只得到有显式成员角色的项目；同一用户对不可见项目的
    // pipeline 不得借总览端点探测出来。
    let resp = authed_post(
        &app,
        &cookie,
        "/api/v1/users",
        r#"{ "username": "viewer", "password": "viewer-password", "is_admin": false }"#,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let resp = authed_put(
        &app,
        &cookie,
        "/api/v1/projects/alpha/members",
        r#"[{ "username": "viewer", "role": "viewer" }]"#,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let login = post(
        &app,
        "/api/v1/auth/login",
        r#"{ "username": "viewer", "password": "viewer-password" }"#,
    )
    .await;
    assert_eq!(login.status(), StatusCode::OK);
    let viewer_cookie = cookie_of(&login).expect("viewer 登录 cookie");
    let resp = authed_get(&app, &viewer_cookie, "/api/v1/pipelines").await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(body["total"], 2);
    assert_eq!(
        body["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["project"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["alpha", "alpha"]
    );

    // 空项目不返回占位 pipeline；有认证但没有任何可见定义时仍是稳定空对象。
    let (empty_app, empty_cookie) = authed_app().await;
    let resp = authed_post(
        &empty_app,
        &empty_cookie,
        "/api/v1/projects",
        r#"{ "name": "empty-project", "scm_type": "none", "scm_url": "" }"#,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let resp = authed_get(&empty_app, &empty_cookie, "/api/v1/pipelines").await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        body_json(resp).await,
        serde_json::json!({ "items": [], "total": 0 })
    );

    let unauthenticated = get(&empty_app, "/api/v1/pipelines").await;
    assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);
}

/// A database created before the Setup marker retains project management data
/// and permissions when the current Server mounts it through persistence.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prior_schema_project_management_survives_upgrade() {
    let target = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
    let dir = common::test_tempdir::tempdir_in(target).expect("data dir");
    let app = common::test_app_at(dir.path()).await;
    let admin = common::setup_and_login(&app).await;

    let create = authed_post(
        &app,
        &admin,
        "/api/v1/projects",
        r#"{"name":"legacy","scm_type":"git","scm_url":"https://example.com/old"}"#,
    )
    .await;
    assert_eq!(create.status(), StatusCode::CREATED);
    let save = authed_put(
        &app,
        &admin,
        "/api/v1/projects/legacy/pipelines/build",
        &valid_definition(),
    )
    .await;
    assert_eq!(save.status(), StatusCode::OK);
    assert_eq!(body_json(save).await["revision"], 1);

    let user = req_with_cookie(
        &app,
        "POST",
        "/api/v1/users",
        Some(r#"{"username":"viewer","password":"viewer-password-1"}"#.into()),
        Some(&admin),
    )
    .await;
    assert_eq!(user.status(), StatusCode::CREATED);
    let members = req_with_cookie(
        &app,
        "PUT",
        "/api/v1/projects/legacy/members",
        Some(r#"[{"username":"viewer","role":"viewer"}]"#.into()),
        Some(&admin),
    )
    .await;
    assert_eq!(members.status(), StatusCode::OK);

    let smtp = authed_put(
        &app,
        &admin,
        "/api/v1/config/smtp",
        r#"{"host":"smtp.example.com","port":465,"tls":"implicit","from_address":"ci@example.com","password":"opaque-value"}"#,
    )
    .await;
    assert_eq!(smtp.status(), StatusCode::OK);
    let original_smtp_ciphertext: Vec<u8> =
        sqlx::query_scalar("SELECT smtp_password_ciphertext FROM instance_settings WHERE id = 1")
            .fetch_one(&app.pool)
            .await
            .expect("stored SMTP password");

    // Restore the old migration boundary while retaining the business rows.
    sqlx::query("DROP TABLE instance_setup")
        .execute(&app.pool)
        .await
        .expect("old schema");
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version = 32")
        .execute(&app.pool)
        .await
        .expect("old version");
    drop(app);

    let upgraded = common::test_app_at(dir.path()).await;
    let project = authed_get(&upgraded, &admin, "/api/v1/projects/legacy").await;
    assert_eq!(project.status(), StatusCode::OK);
    assert_eq!(
        body_json(project).await["scm_url"],
        "https://example.com/old"
    );

    let definition = authed_get(&upgraded, &admin, "/api/v1/projects/legacy/pipelines/build").await;
    assert_eq!(definition.status(), StatusCode::OK);
    assert_eq!(body_json(definition).await["revision"], 1);
    let members = authed_get(&upgraded, &admin, "/api/v1/projects/legacy/members").await;
    assert_eq!(members.status(), StatusCode::OK);
    assert_eq!(body_json(members).await[0]["role"], "viewer");
    let smtp = authed_get(&upgraded, &admin, "/api/v1/config/smtp").await;
    assert_eq!(smtp.status(), StatusCode::OK);
    let smtp = body_json(smtp).await;
    assert_eq!(smtp["config"]["host"], "smtp.example.com");
    assert_eq!(smtp["config"]["password_set"], true);
    let smtp_update = authed_put(
        &upgraded,
        &admin,
        "/api/v1/config/smtp",
        r#"{"host":"smtp2.example.com","port":587,"tls":"starttls","from_address":"build@example.com","password":"replacement-value"}"#,
    )
    .await;
    assert_eq!(smtp_update.status(), StatusCode::OK);
    assert_eq!(
        body_json(smtp_update).await["config"]["host"],
        "smtp2.example.com"
    );
    let smtp_after = authed_get(&upgraded, &admin, "/api/v1/config/smtp").await;
    assert_eq!(smtp_after.status(), StatusCode::OK);
    let smtp_after = body_json(smtp_after).await;
    assert_eq!(smtp_after["config"]["tls"], "starttls");
    assert_eq!(smtp_after["config"]["password_set"], true);
    let updated_smtp_ciphertext: Vec<u8> =
        sqlx::query_scalar("SELECT smtp_password_ciphertext FROM instance_settings WHERE id = 1")
            .fetch_one(&upgraded.pool)
            .await
            .expect("updated SMTP password");
    assert_ne!(updated_smtp_ciphertext, original_smtp_ciphertext);

    let patch = authed_patch(
        &upgraded,
        &admin,
        "/api/v1/projects/legacy",
        r#"{"scm_url":"https://example.com/new"}"#,
    )
    .await;
    assert_eq!(patch.status(), StatusCode::OK);
    assert_eq!(body_json(patch).await["scm_url"], "https://example.com/new");
    let save = authed_put(
        &upgraded,
        &admin,
        "/api/v1/projects/legacy/pipelines/build",
        &valid_definition(),
    )
    .await;
    assert_eq!(save.status(), StatusCode::OK);
    assert_eq!(body_json(save).await["revision"], 2);

    let login = post(
        &upgraded,
        "/api/v1/auth/login",
        r#"{"username":"viewer","password":"viewer-password-1"}"#,
    )
    .await;
    assert_eq!(login.status(), StatusCode::OK);
    let viewer = cookie_of(&login).expect("viewer cookie");
    assert_eq!(
        authed_get(&upgraded, &viewer, "/api/v1/projects/legacy")
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        authed_put(
            &upgraded,
            &viewer,
            "/api/v1/projects/legacy/pipelines/build",
            &valid_definition(),
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    let members_update = authed_put(
        &upgraded,
        &admin,
        "/api/v1/projects/legacy/members",
        r#"[{"username":"viewer","role":"admin"}]"#,
    )
    .await;
    assert_eq!(members_update.status(), StatusCode::OK);
    assert_eq!(body_json(members_update).await[0]["role"], "admin");
    let viewer_save = authed_put(
        &upgraded,
        &viewer,
        "/api/v1/projects/legacy/pipelines/build",
        &valid_definition(),
    )
    .await;
    assert_eq!(viewer_save.status(), StatusCode::OK);
    assert_eq!(body_json(viewer_save).await["revision"], 3);
}
