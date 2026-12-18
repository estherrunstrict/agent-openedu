use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use enclave::{EnclaveKeys, KeyRing, SessionStore};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinHandle;
use zeroize::Zeroizing;

use crate::api::{self, EnclaveState, WebSessions};

const SWEEP_INTERVAL: Duration = Duration::from_secs(30);
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(10);
const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CONNECTIONS: usize = 256;

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn spawn_sweep(
    sessions: Arc<SessionStore>,
    web_sessions: Arc<WebSessions>,
    period: Duration,
) -> AbortOnDrop {
    AbortOnDrop(tokio::spawn(async move {
        let mut interval = tokio::time::interval(period);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        interval.tick().await;
        loop {
            interval.tick().await;
            let _ = sessions.evict_expired();
            web_sessions.evict_expired(enclave::UnixSeconds::now());
        }
    }))
}

pub enum KeySource {
    Ephemeral,
    File(String),
}

pub fn load_keys(source: &KeySource) -> Result<KeyRing, &'static str> {
    match source {
        KeySource::Ephemeral => Ok(KeyRing::single(EnclaveKeys::ephemeral())),
        KeySource::File(path) => {
            let bytes = Zeroizing::new(std::fs::read(path).map_err(|_| "key_file_unreadable")?);
            let keys = EnclaveKeys::from_json_bytes(&bytes).map_err(|_| "key_file_invalid")?;
            Ok(KeyRing::single(keys))
        }
    }
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let ctrl_c = tokio::signal::ctrl_c();
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = ctrl_c => {}
                    _ = term.recv() => {}
                }
            }
            Err(_) => {
                let _ = ctrl_c.await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

pub async fn serve(listen: SocketAddr, state: Arc<EnclaveState>) -> Result<(), &'static str> {
    let listener = TcpListener::bind(listen).await.map_err(|_| "bind_failed")?;
    let bound = listener.local_addr().map_err(|_| "bind_failed")?;
    println!("tutor-enclave: listening on http://{bound}");
    let _sweep = spawn_sweep(
        Arc::clone(&state.sessions),
        Arc::clone(&state.web_sessions),
        SWEEP_INTERVAL,
    );

    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let conn_limit = Arc::new(Semaphore::new(MAX_CONNECTIONS));

    loop {
        let permit = tokio::select! {
            _ = &mut shutdown => break,
            permit = Arc::clone(&conn_limit).acquire_owned() => match permit {
                Ok(permit) => permit,
                Err(_) => break,
            },
        };
        let accepted = tokio::select! {
            _ = &mut shutdown => {
                drop(permit);
                break;
            }
            accepted = listener.accept() => accepted,
        };
        let Ok((stream, _)) = accepted else {
            continue;
        };
        let _ = stream.set_nodelay(true);
        let io = TokioIo::new(stream);
        let state = Arc::clone(&state);
        let mut conn_shutdown = shutdown_rx.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let service = service_fn(move |req| api::route(Arc::clone(&state), req));
            let conn = http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(HEADER_READ_TIMEOUT)
                .keep_alive(true)
                .serve_connection(io, service);
            tokio::pin!(conn);
            tokio::select! {
                _ = conn.as_mut() => {}
                _ = conn_shutdown.changed() => {
                    conn.as_mut().graceful_shutdown();
                    let _ = tokio::time::timeout(SHUTDOWN_DRAIN_TIMEOUT, conn).await;
                }
            }
        });
    }

    let _ = shutdown_tx.send(true);
    let _ = tokio::time::timeout(
        SHUTDOWN_DRAIN_TIMEOUT,
        conn_limit.acquire_many(MAX_CONNECTIONS as u32),
    )
    .await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicI64, Ordering};

    use enclave::{Clock, FakeProvider, RoomId, SessionSpec, Side, UnixSeconds, VerificationLevel};

    use super::*;

    struct TestClock(AtomicI64);

    impl Clock for TestClock {
        fn now(&self) -> UnixSeconds {
            UnixSeconds(self.0.load(Ordering::SeqCst))
        }
    }

    #[tokio::test]
    async fn sweep_task_evicts_expired_sessions_and_aborts_on_drop() {
        let clock = Arc::new(TestClock(AtomicI64::new(1_797_331_200)));
        let sessions = Arc::new(SessionStore::with_clock(
            Arc::new(FakeProvider::new()),
            SessionStore::DEFAULT_LIMITS,
            clock.clone(),
        ));

        let (_, expires_at) = sessions
            .create(SessionSpec {
                room_id: RoomId::generate(),
                side: Side::Seeker,
                level: VerificationLevel::all_checks(),
                room_expires_at: UnixSeconds(1_797_331_200 + 86_400),
            })
            .unwrap();
        assert_eq!(sessions.active_count(), 1);

        let sweep = spawn_sweep(
            Arc::clone(&sessions),
            Arc::new(WebSessions::new()),
            Duration::from_millis(20),
        );

        clock.0.store(expires_at.0, Ordering::SeqCst);
        for _ in 0..50 {
            if sessions.active_count() == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(sessions.active_count(), 0);

        let (_, next_expires_at) = sessions
            .create(SessionSpec {
                room_id: RoomId::generate(),
                side: Side::Tutor,
                level: VerificationLevel::all_checks(),
                room_expires_at: UnixSeconds(expires_at.0 + 86_400),
            })
            .unwrap();
        drop(sweep);

        clock.0.store(next_expires_at.0, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(sessions.active_count(), 1);
    }
}
