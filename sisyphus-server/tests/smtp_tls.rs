//! 真 lettre ring 后端的 implicit/STARTTLS 握手与生产发送器的拒绝路径。

#[path = "../../tests/support/tls_material.rs"]
mod tls;

use std::time::Duration;

use lettre::transport::smtp::client::{Certificate, Tls, TlsParameters};
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use sisyphus_server::notify::{MailMessage, MailSendError, MailSender, SmtpConnection, SmtpSender};
use sisyphus_server::security::MasterKey;
use sisyphus_store::smtp_config::SmtpTls;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

async fn mail_session<S: AsyncRead + AsyncWrite + Unpin>(stream: S, greeting: bool) -> bool {
    let mut io = BufReader::new(stream);
    if greeting {
        io.get_mut()
            .write_all(b"220 localhost test SMTP\r\n")
            .await
            .unwrap();
    }
    let mut delivered = false;
    loop {
        let mut line = String::new();
        if io.read_line(&mut line).await.unwrap() == 0 {
            return delivered;
        }
        let reply: &[u8] = if line.starts_with("EHLO") {
            b"250 localhost\r\n"
        } else if line.starts_with("MAIL FROM:") || line.starts_with("RCPT TO:") {
            b"250 OK\r\n"
        } else if line == "DATA\r\n" {
            io.get_mut()
                .write_all(b"354 End with dot\r\n")
                .await
                .unwrap();
            let mut body = String::new();
            loop {
                line.clear();
                assert_ne!(io.read_line(&mut line).await.unwrap(), 0);
                if line == ".\r\n" {
                    break;
                }
                body.push_str(&line);
            }
            assert!(body.contains("TLS test body"));
            delivered = true;
            b"250 accepted\r\n"
        } else if line == "QUIT\r\n" {
            io.get_mut().write_all(b"221 bye\r\n").await.unwrap();
            return delivered;
        } else {
            panic!("unexpected SMTP command: {line}");
        };
        io.get_mut().write_all(reply).await.unwrap();
    }
}

async fn smtp_server(mode: SmtpTls) -> (u16, tokio::task::JoinHandle<bool>) {
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = tcp.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        tokio::time::timeout(Duration::from_secs(10), async move {
            let (mut stream, _) = tcp.accept().await.unwrap();
            if mode == SmtpTls::None {
                return mail_session(stream, true).await;
            }
            if mode == SmtpTls::StartTls {
                stream
                    .write_all(b"220 localhost test SMTP\r\n")
                    .await
                    .unwrap();
                let mut io = BufReader::new(stream);
                let mut line = String::new();
                io.read_line(&mut line).await.unwrap();
                assert!(line.starts_with("EHLO"));
                io.get_mut()
                    .write_all(b"250-localhost\r\n250 STARTTLS\r\n")
                    .await
                    .unwrap();
                line.clear();
                io.read_line(&mut line).await.unwrap();
                assert_eq!(line, "STARTTLS\r\n");
                io.get_mut()
                    .write_all(b"220 Ready for TLS\r\n")
                    .await
                    .unwrap();
                stream = io.into_inner();
            }
            match tls::acceptor().accept(stream).await {
                Ok(stream) => mail_session(stream, mode == SmtpTls::Implicit).await,
                Err(_) => false, // 客户端拒绝不可信证书/主机名。
            }
        })
        .await
        .expect("SMTP test timeout")
    });
    (port, task)
}

#[tokio::test]
async fn lettre_ring_accepts_trusted_tls_and_rejects_certificates_and_names() {
    for mode in [SmtpTls::Implicit, SmtpTls::StartTls] {
        // 不依赖 HTTP 客户端先初始化 provider：lettre 自身选择 ring。
        for (domain, trusted) in [
            ("localhost", true),
            ("localhost", false),
            ("wrong.example", true),
        ] {
            let (port, server) = smtp_server(mode).await;
            let mut params = TlsParameters::builder(domain.into());
            if trusted {
                params = params.add_root_certificate(Certificate::from_pem(tls::CA).unwrap());
            }
            let params = params.build_rustls().unwrap();
            let tls_mode = if mode == SmtpTls::Implicit {
                Tls::Wrapper(params)
            } else {
                Tls::Required(params)
            };
            let transport = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous("127.0.0.1")
                .port(port)
                .tls(tls_mode)
                .timeout(Some(Duration::from_secs(5)))
                .build();
            let email = Message::builder()
                .from("ci@example.com".parse().unwrap())
                .to("dev@example.com".parse().unwrap())
                .subject("TLS test")
                .body("TLS test body".to_string())
                .unwrap();
            let result = transport.send(email).await;
            let expected = trusted && domain == "localhost";
            assert_eq!(
                result.is_ok(),
                expected,
                "mode={mode:?}, domain={domain}, trusted={trusted}: {result:?}"
            );
            assert_eq!(server.await.unwrap(), expected);
        }
    }
}

#[tokio::test]
async fn production_sender_rejects_untrusted_tls_and_supports_plain_relay() {
    let sender = SmtpSender::new(MasterKey::generate());
    for mode in [SmtpTls::Implicit, SmtpTls::StartTls, SmtpTls::None] {
        let (port, server) = smtp_server(mode).await;
        let result = sender
            .send(
                SmtpConnection {
                    host: "localhost".into(),
                    port: port.into(),
                    tls: mode,
                    username: None,
                    password_ciphertext: None,
                },
                MailMessage {
                    from: "ci@example.com".into(),
                    to: vec!["dev@example.com".into()],
                    subject: "TLS test".into(),
                    body: "TLS test body".into(),
                },
            )
            .await;
        if mode == SmtpTls::None {
            result.unwrap();
        } else {
            assert!(matches!(result, Err(MailSendError::Send(_))));
        }
        assert_eq!(server.await.unwrap(), mode == SmtpTls::None);
    }
}
