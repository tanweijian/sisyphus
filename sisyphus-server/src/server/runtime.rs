//! SQLite business activation, shared by normal startup and Setup completion.
//! The caller owns listeners and the instance lock; background tasks start once.
use crate::{Server, config::Config, grpc};
use std::sync::Arc;

struct BackgroundTasks(Vec<tokio::task::JoinHandle<()>>);

impl Drop for BackgroundTasks {
    fn drop(&mut self) {
        for task in &self.0 {
            task.abort();
        }
    }
}

pub(super) async fn run(
    server: Server,
    config: Arc<Config>,
    listener: tokio::net::TcpListener,
) -> Result<(), tonic::transport::Error> {
    server.start_multipart_cleanup();
    let worker = server.deletion_worker();
    let deletion = tokio::spawn(crate::deletion::run(worker));
    let sessions = server.agent_sessions();
    let scheduler = server.scheduler(
        Arc::new(grpc::GrpcDispatcher::new(sessions.clone())),
        server.runtime_policy().orphan_grace_minutes,
    );
    let handle = scheduler.handle();
    let bus = server.event_bus();
    let scheduling = tokio::spawn(async move {
        if let Err(error) = scheduler.reconstruct().await {
            tracing::error!(%error, "调度状态重建失败");
        }
        scheduler.run(bus).await;
    });
    let notifier =
        crate::notify::spawn_notifier(server.event_bus(), server.notifier(), server.smtp_sender());
    let trigger = server.trigger_engine();
    let triggering =
        tokio::spawn(async move { trigger.run(crate::trigger::TRIGGER_LOOP_INTERVAL).await });
    let cleanup = server.spawn_daily_cleanup(&config);
    let runtime = server.grpc_runtime();
    let sweep = tokio::spawn(grpc::heartbeat_sweep(runtime.clone()));
    let _tasks = BackgroundTasks(vec![
        deletion, scheduling, notifier, triggering, cleanup, sweep,
    ]);
    tonic::transport::Server::builder()
        .add_service(grpc::service(runtime, sessions, handle))
        .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(listener))
        .await
}
