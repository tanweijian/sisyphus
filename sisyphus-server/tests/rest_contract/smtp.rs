//! SMTP management and delivery use the same contract on both databases.
use super::*;
use serde_json::{Value, json as value};

const SMTP: &str = "/api/v1/config/smtp";
const INSTANCE: &str = "/api/v1/config/instance";

async fn read(app: &ContractApp, admin: &str, path: &str) -> Value {
    let response = request(app, "GET", path, None, Some(admin)).await;
    assert_eq!(response.status(), StatusCode::OK);
    json(response).await
}

async fn save(app: &ContractApp, admin: &str, path: &str, body: &Value) -> Value {
    let response = request(app, "PUT", path, Some(&body.to_string()), Some(admin)).await;
    let status = response.status();
    let response = json(response).await;
    assert_eq!(status, StatusCode::OK, "{path}: {response}");
    response
}

pub(super) async fn run(app: &mut ContractApp, admin: &str, viewer: &str, agent: &str) {
    let mut input = value!({"host":"smtp.current.example", "port":587, "tls":"starttls", "username":"mailer", "from_address":"ci@example.com", "password":"smtp-new-secret"});
    let viewer_pat = json(
        request(
            app,
            "POST",
            "/api/v1/auth/tokens",
            Some(r#"{"name":"smtp-denied"}"#),
            Some(viewer),
        )
        .await,
    )
    .await;
    for method in ["GET", "PUT"] {
        for (cookie, expected) in [
            (None, StatusCode::UNAUTHORIZED),
            (Some(viewer), StatusCode::FORBIDDEN),
        ] {
            assert_eq!(
                request(app, method, SMTP, Some("{}"), cookie)
                    .await
                    .status(),
                expected
            );
        }
        for (token, expected) in [
            (agent, StatusCode::UNAUTHORIZED),
            (viewer_pat["token"].as_str().unwrap(), StatusCode::FORBIDDEN),
        ] {
            let response = app
                .router
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(SMTP)
                        .header(header::AUTHORIZATION, format!("Bearer {token}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from("{}"))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), expected);
        }
    }
    assert_eq!(
        request_with_same_origin(
            app,
            "PUT",
            SMTP,
            Some(&input.to_string()),
            Some(admin),
            false
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );

    let initial = read(app, admin, INSTANCE).await;
    let pending = save(
        app,
        admin,
        INSTANCE,
        &value!({"registration_enabled":true,"metrics_auth":false}),
    )
    .await;
    let configured = save(app, admin, SMTP, &input).await;
    assert_eq!(configured["config"]["password_set"], true);
    assert!(!configured.to_string().contains("smtp-new-secret"));
    assert_eq!(
        read(app, admin, INSTANCE).await,
        pending,
        "SMTP must preserve saved switches and restart differences"
    );

    input.as_object_mut().unwrap().remove("password");
    input["host"] = value!("smtp.latest.example");
    let retained = save(app, admin, SMTP, &input).await;
    assert_eq!(retained["config"]["password_set"], true);
    save(app, admin, INSTANCE, &initial["saved"]).await;
    assert_eq!(
        read(app, admin, SMTP).await,
        retained,
        "saving a restart-bound group must not restore an old SMTP snapshot"
    );
    assert_eq!(read(app, admin, INSTANCE).await["restart_required"], false);

    let before_audit = read(app, admin, "/api/v1/audit?event=smtp_config_changed").await;
    for invalid in [
        value!({"host":""}),
        value!({"port":0}),
        value!({"port":65536}),
        value!({"port":1.5}),
        value!({"tls":"invalid"}),
        value!({"from_address":""}),
        value!({"password":false}),
        value!({"extra":true}),
    ] {
        let mut body = input.clone();
        body.as_object_mut()
            .unwrap()
            .extend(invalid.as_object().unwrap().clone());
        assert_eq!(
            request(app, "PUT", SMTP, Some(&body.to_string()), Some(admin))
                .await
                .status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
    assert_eq!(read(app, admin, SMTP).await, retained);
    assert_eq!(
        read(app, admin, "/api/v1/audit?event=smtp_config_changed").await,
        before_audit
    );

    // Reject the audit in the same transaction: settings and success audit
    // must remain at the previous public state.
    app.reject_settings_audit(true).await;
    input["password"] = value!("failed-smtp-secret");
    input["host"] = value!("failed.example");
    assert_eq!(
        request(app, "PUT", SMTP, Some(&input.to_string()), Some(admin))
            .await
            .status(),
        StatusCode::INTERNAL_SERVER_ERROR
    );
    app.reject_settings_audit(false).await;
    assert_eq!(read(app, admin, SMTP).await, retained);
    assert_eq!(
        read(app, admin, "/api/v1/audit?event=smtp_config_changed").await,
        before_audit
    );

    input["host"] = value!("smtp.latest.example");
    input["password"] = Value::Null;
    assert_eq!(
        save(app, admin, SMTP, &input).await["config"]["password_set"],
        true
    );
    input["password"] = value!("replacement-smtp-secret");
    assert_eq!(
        save(app, admin, SMTP, &input).await["config"]["password_set"],
        true
    );
    input["password"] = value!("");
    let cleared = save(app, admin, SMTP, &input).await;
    assert_eq!(cleared["config"]["password_set"], false);
    assert_eq!(read(app, admin, INSTANCE).await["restart_required"], false);
    let audits = read(app, admin, "/api/v1/audit?event=smtp_config_changed").await;
    assert!(!audits.to_string().contains("smtp-secret"));
    assert_eq!(audits[0]["detail"]["password_changed"], true);
    assert_eq!(audits[2]["detail"]["password_changed"], false);
    assert!(audits[0]["detail"].get("password").is_none());
    assert!(audits[0]["detail"].get("password_ciphertext").is_none());

    let pat = json(
        request(
            app,
            "POST",
            "/api/v1/auth/tokens",
            Some(r#"{"name":"smtp-admin"}"#),
            Some(admin),
        )
        .await,
    )
    .await;
    let response = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(SMTP)
                .header(
                    header::AUTHORIZATION,
                    format!("Bearer {}", pat["token"].as_str().unwrap()),
                )
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(input.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "admin PAT is exempt from cookie CSRF"
    );
    let restarted = app.restarted_router().await;
    let response = restarted
        .oneshot(
            Request::builder()
                .uri(SMTP)
                .header(header::COOKIE, admin)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(json(response).await, cleared);
    delivery(app, admin).await;
}

/// A real loopback relay observes the production sender, including every save.
async fn relay(password: Option<&'static str>) -> (u16, tokio::task::JoinHandle<String>) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        tokio::time::timeout(std::time::Duration::from_secs(15), async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut io = BufReader::new(stream);
            io.get_mut()
                .write_all(b"220 localhost test relay\r\n")
                .await
                .unwrap();
            let mut data = String::new();
            let mut authenticated = false;
            loop {
                let mut line = String::new();
                assert_ne!(io.read_line(&mut line).await.unwrap(), 0);
                if line.starts_with("EHLO") && password.is_some() {
                    io.get_mut()
                        .write_all(b"250-localhost\r\n250 AUTH PLAIN\r\n")
                        .await
                        .unwrap();
                    continue;
                }
                if let Some(auth) = line.strip_prefix("AUTH PLAIN ") {
                    use base64ct::Encoding;
                    let auth = base64ct::Base64::decode_vec(auth.trim()).unwrap();
                    assert_eq!(auth, format!("\0mailer\0{}", password.unwrap()).as_bytes());
                    authenticated = true;
                    io.get_mut()
                        .write_all(b"235 authenticated\r\n")
                        .await
                        .unwrap();
                    continue;
                }
                if line == "DATA\r\n" {
                    assert_eq!(authenticated, password.is_some());
                    io.get_mut().write_all(b"354 send data\r\n").await.unwrap();
                    loop {
                        line.clear();
                        assert_ne!(io.read_line(&mut line).await.unwrap(), 0);
                        if line == ".\r\n" {
                            break;
                        }
                        data.push_str(&line);
                    }
                    io.get_mut().write_all(b"250 accepted\r\n").await.unwrap();
                    return data;
                }
                assert!(
                    line.starts_with("EHLO")
                        || line.starts_with("MAIL FROM:")
                        || line.starts_with("RCPT TO:")
                );
                io.get_mut().write_all(b"250 localhost\r\n").await.unwrap();
            }
        })
        .await
        .expect("mail delivery timeout")
    });
    (port, task)
}

async fn delivery(app: &mut ContractApp, admin: &str) {
    // Both databases compose the same production notifier and sender. Only
    // the loopback mail server and the task lifetime belong to the test.
    app.router = Router::new();
    let dir = match app.backend {
        Backend::Sqlite => &app._sqlite.as_ref().unwrap().state.data_dir,
        Backend::Postgres => app._postgres_dir.as_ref().unwrap().path(),
    };
    let config = Config::load(
        sisyphus_server::directories::Directories {
            config: dir.to_path_buf(),
            data: dir.to_path_buf(),
            config_source: sisyphus_server::config::ConfigSource::Default,
            data_source: sisyphus_server::config::ConfigSource::Default,
        },
        Overrides {
            database: sisyphus_server::database_config::DatabaseOverrides {
                backend: matches!(app.backend, Backend::Sqlite).then(|| "sqlite".into()),
                ..Default::default()
            },
            ..Default::default()
        },
        Overrides::default(),
    )
    .unwrap();
    let key = sisyphus_server::security::load_master_key(&config.master_key_path).unwrap();
    let (router, task) = postgres::test_router_with_mail_sender(
        config,
        sisyphus_server::notify::SmtpSender::new(key),
    )
    .await
    .unwrap();
    let _task = common::BackgroundTask(task);
    app.router = router.clone();
    let call = |method: &'static str, path: String, body: Value| {
        let router = router.clone();
        async move {
            let response = router
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(path)
                        .header(header::COOKIE, admin)
                        .header("sec-fetch-site", "same-origin")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(body.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert!(response.status().is_success(), "mail fixture request");
            json(response).await
        }
    };
    call(
        "POST",
        "/api/v1/projects".into(),
        value!({"name":"mail-project","scm_type":"git","scm_url":"https://example.com/mail.git"}),
    )
    .await;
    let pipeline = "/api/v1/projects/mail-project/pipelines/release";
    call("PUT", pipeline.into(), value!({"name":"release","notification":{"on_success":true,"recipients":["dev@example.com"]},"stages":[{"name":"build","jobs":[{"name":"compile","steps":[{"type":"shell","config":{"command":"true"}}]}]}]})).await;
    for (from, update, expected) in [
        (
            "first@example.com",
            Some("first-relay-password"),
            Some("first-relay-password"),
        ),
        ("retained@example.com", None, Some("first-relay-password")),
        (
            "replacement@example.com",
            Some("replacement-relay-password"),
            Some("replacement-relay-password"),
        ),
        ("cleared@example.com", Some(""), None),
    ] {
        let (port, mail) = relay(expected).await;
        let mut settings = value!({"host":"127.0.0.1","port":port,"tls":"none","username":expected.map(|_| "mailer"),"from_address":from});
        if let Some(password) = update {
            settings["password"] = value!(password);
        }
        call("PUT", SMTP.into(), settings).await;
        // Resaving another settings group must not restore an old SMTP snapshot.
        call(
            "PUT",
            INSTANCE.into(),
            value!({"registration_enabled":false,"metrics_auth":true}),
        )
        .await;
        let build = call("POST", format!("{pipeline}/builds"), value!({})).await;
        let number = build["number"].as_i64().unwrap();
        call(
            "POST",
            format!("{pipeline}/builds/{number}/cancel"),
            value!({}),
        )
        .await;
        let data = mail.await.unwrap();
        assert!(
            data.contains(&format!("From: {from}")),
            "latest sender address must reach the relay"
        );
        assert!(data.contains("dev@example.com"));
        assert!(data.contains("Subject:"));
    }
}
