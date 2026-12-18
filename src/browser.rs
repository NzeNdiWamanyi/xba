//! Browser session lifecycle and control through isolated managed Chromium
//! processes (PRD sections 5 and 6).

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::persistence::{BrowserSessionRecord, BrowserSessionStatus, Db};
use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use chromiumoxide::browser::{Browser, BrowserConfig};
use chromiumoxide::Handler;
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::{oneshot, watch, Mutex, Semaphore};
use tokio::task::JoinHandle;
use tokio::time::timeout;

const BROWSER_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);

#[cfg(test)]
pub(crate) static BROWSER_TEST_LOCK: Mutex<()> = Mutex::const_new(());

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowserError {
    Launch(String),
    Handler(String),
    Shutdown(String),
}

impl std::fmt::Display for BrowserError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Launch(error) => write!(formatter, "Chromium launch failed: {error}"),
            Self::Handler(error) => write!(formatter, "Chromium handler failed: {error}"),
            Self::Shutdown(error) => write!(formatter, "Chromium shutdown failed: {error}"),
        }
    }
}

impl std::error::Error for BrowserError {}

/// Owns one Chromium process and the task that drives its CDP connection.
pub struct BrowserRuntime {
    browser: Browser,
    handler: JoinHandle<()>,
    termination: watch::Receiver<Option<Result<(), BrowserError>>>,
}

impl BrowserRuntime {
    pub async fn launch(profile_dir: &Path) -> Result<Self, BrowserError> {
        let config_builder = BrowserConfig::builder().user_data_dir(profile_dir);
        #[cfg(test)]
        let config_builder = match std::env::var("USER").as_deref() {
            Ok("root") => config_builder.no_sandbox(),
            _ => config_builder,
        };

        let config = config_builder
            .build()
            .map_err(|error| BrowserError::Launch(error.to_string()))?;
        let (browser, handler) = Browser::launch(config)
            .await
            .map_err(|error| BrowserError::Launch(error.to_string()))?;
        let (termination_sender, termination) = watch::channel(None);
        let handler = tokio::spawn(drive_handler(handler, termination_sender));

        Ok(Self {
            browser,
            handler,
            termination,
        })
    }

    pub async fn close(&mut self) -> Result<(), BrowserError> {
        self.close_with_timeout(BROWSER_SHUTDOWN_TIMEOUT).await
    }

    async fn close_with_timeout(&mut self, duration: Duration) -> Result<(), BrowserError> {
        let mut forced_termination = false;
        let close_result = timeout(duration, self.browser.close()).await;
        if !matches!(close_result, Ok(Ok(_))) {
            forced_termination = true;
            #[cfg(test)]
            eprintln!("Chromium Browser.close failed or timed out; forcing process termination");
            self.kill_browser().await?;
        }

        match timeout(duration, self.browser.wait()).await {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => return Err(BrowserError::Shutdown(error.to_string())),
            Err(_) => {
                forced_termination = true;
                #[cfg(test)]
                eprintln!("Chromium child wait timed out; forcing process termination");
                self.kill_browser().await?;
            }
        }

        if timeout(duration, &mut self.handler).await.is_err() {
            #[cfg(test)]
            eprintln!("Chromium CDP handler timed out after child shutdown");
            self.handler.abort();
            let _ = (&mut self.handler).await;
            return Err(BrowserError::Shutdown(
                "Chromium CDP handler did not stop before its deadline".to_owned(),
            ));
        }

        match self.termination.borrow().clone() {
            Some(Ok(())) => Ok(()),
            Some(Err(_)) if forced_termination => Ok(()),
            Some(Err(error)) => Err(error),
            None if forced_termination => Ok(()),
            None => Err(BrowserError::Handler(
                "Chromium CDP handler ended without a result".to_owned(),
            )),
        }
    }

    async fn kill_browser(&mut self) -> Result<(), BrowserError> {
        if let Some(child) = self.browser.get_mut_child() {
            if child
                .try_wait()
                .map_err(|error| BrowserError::Shutdown(error.to_string()))?
                .is_some()
            {
                return Ok(());
            }
        }
        match self.browser.kill().await {
            Some(Ok(())) | None => Ok(()),
            Some(Err(error)) => Err(BrowserError::Shutdown(error.to_string())),
        }
    }
}

#[derive(Debug)]
pub enum BrowserSessionError {
    NotFound,
    Conflict,
    CapacityReached,
    InvalidLimit,
    Database(rusqlite::Error),
    Browser(BrowserError),
    Filesystem(io::Error),
}

impl std::fmt::Display for BrowserSessionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => formatter.write_str("browser session not found"),
            Self::Conflict => formatter.write_str("browser session state conflict"),
            Self::CapacityReached => formatter.write_str("browser session capacity reached"),
            Self::InvalidLimit => formatter.write_str("invalid browser session limit"),
            Self::Database(error) => write!(formatter, "browser session database error: {error}"),
            Self::Browser(error) => error.fmt(formatter),
            Self::Filesystem(error) => {
                write!(formatter, "browser profile filesystem error: {error}")
            }
        }
    }
}

impl std::error::Error for BrowserSessionError {}

impl From<rusqlite::Error> for BrowserSessionError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Database(error)
    }
}

impl From<BrowserError> for BrowserSessionError {
    fn from(error: BrowserError) -> Self {
        Self::Browser(error)
    }
}

impl From<io::Error> for BrowserSessionError {
    fn from(error: io::Error) -> Self {
        Self::Filesystem(error)
    }
}

struct ManagedSession {
    user_id: i64,
    runtime: Arc<Mutex<BrowserRuntime>>,
    monitor: JoinHandle<()>,
}

/// Owns durable session operations and the live browser processes.
pub struct BrowserSessionManager {
    db: Arc<Db>,
    profile_root: PathBuf,
    capacity: Arc<Semaphore>,
    sessions: Mutex<HashMap<i64, ManagedSession>>,
}

impl BrowserSessionManager {
    pub fn new(
        db: Arc<Db>,
        profile_root: PathBuf,
        max_sessions: u32,
    ) -> Result<Self, BrowserSessionError> {
        let permits = max_sessions as usize;
        if permits == 0 || permits > Semaphore::MAX_PERMITS {
            return Err(BrowserSessionError::InvalidLimit);
        }

        Ok(Self {
            db,
            profile_root,
            capacity: Arc::new(Semaphore::new(permits)),
            sessions: Mutex::new(HashMap::new()),
        })
    }

    pub async fn create(
        &self,
        user_id: i64,
        display_name: &str,
    ) -> Result<BrowserSessionRecord, BrowserSessionError> {
        let display_name = display_name.trim();
        let display_name = if display_name.is_empty() {
            "Browser session"
        } else {
            display_name
        };
        self.db
            .create_browser_session(user_id, display_name)
            .map_err(Into::into)
    }

    pub async fn list(
        &self,
        user_id: i64,
    ) -> Result<Vec<BrowserSessionRecord>, BrowserSessionError> {
        self.db.list_browser_sessions(user_id).map_err(Into::into)
    }

    pub async fn get(
        &self,
        user_id: i64,
        id: i64,
    ) -> Result<BrowserSessionRecord, BrowserSessionError> {
        self.db
            .get_browser_session(id, user_id)?
            .ok_or(BrowserSessionError::NotFound)
    }

    pub async fn recover(&self) -> Result<usize, BrowserSessionError> {
        self.db.recover_browser_sessions().map_err(Into::into)
    }

    fn profile_reference(&self, user_id: i64, id: i64) -> String {
        format!("browser-profiles/{user_id}/{id}")
    }

    fn profile_path(&self, user_id: i64, id: i64) -> PathBuf {
        self.profile_root
            .join(user_id.to_string())
            .join(id.to_string())
    }

    async fn close_managed_session(&self, id: i64) -> Result<(), BrowserSessionError> {
        let Some(managed) = self.sessions.lock().await.remove(&id) else {
            return Ok(());
        };
        let close_result = managed.runtime.lock().await.close().await;
        if close_result.is_err() {
            self.sessions.lock().await.insert(id, managed);
            return close_result.map_err(Into::into);
        }
        managed.monitor.await.map_err(|error| {
            BrowserSessionError::Browser(BrowserError::Shutdown(error.to_string()))
        })?;
        Ok(())
    }

    pub async fn start(
        &self,
        user_id: i64,
        id: i64,
    ) -> Result<BrowserSessionRecord, BrowserSessionError> {
        let mut current = self.get(user_id, id).await?;
        loop {
            match current.status {
                BrowserSessionStatus::Running => return Ok(current),
                BrowserSessionStatus::Starting | BrowserSessionStatus::Stopping => {
                    return Err(BrowserSessionError::Conflict);
                }
                BrowserSessionStatus::Failed | BrowserSessionStatus::Crashed => {
                    self.stop(user_id, id).await?;
                    current = self.get(user_id, id).await?;
                }
                BrowserSessionStatus::Stopped => break,
            }
        }

        let permit = self
            .capacity
            .clone()
            .try_acquire_owned()
            .map_err(|_| BrowserSessionError::CapacityReached)?;
        let profile_reference = self.profile_reference(user_id, id);
        let Some(_) = self.db.transition_browser_session(
            id,
            user_id,
            &[BrowserSessionStatus::Stopped],
            BrowserSessionStatus::Starting,
            Some(&profile_reference),
        )?
        else {
            let current = self.get(user_id, id).await?;
            if current.status == BrowserSessionStatus::Running {
                return Ok(current);
            }
            return Err(BrowserSessionError::Conflict);
        };

        let profile_path = self.profile_path(user_id, id);
        if let Err(error) = create_private_profile_directory(&self.profile_root, &profile_path) {
            let _ = self.db.transition_browser_session(
                id,
                user_id,
                &[BrowserSessionStatus::Starting],
                BrowserSessionStatus::Failed,
                None,
            );
            drop(permit);
            return Err(BrowserSessionError::Filesystem(error));
        }

        let runtime = match BrowserRuntime::launch(&profile_path).await {
            Ok(runtime) => runtime,
            Err(error) => {
                let _ = self.db.transition_browser_session(
                    id,
                    user_id,
                    &[BrowserSessionStatus::Starting],
                    BrowserSessionStatus::Failed,
                    None,
                );
                drop(permit);
                return Err(BrowserSessionError::Browser(error));
            }
        };

        let runtime = Arc::new(Mutex::new(runtime));
        let monitor_runtime = runtime.clone();
        let termination = runtime.lock().await.termination.clone();
        let database = self.db.clone();
        let (monitor_ready, monitor_start) = oneshot::channel();
        let monitor = tokio::spawn(async move {
            if monitor_start.await.is_err() {
                return;
            }
            let mut termination = termination;
            loop {
                if termination.borrow().is_some() {
                    break;
                }
                if termination.changed().await.is_err() {
                    break;
                }
            }
            match database.get_browser_session(id, user_id) {
                Ok(Some(session)) if session.status == BrowserSessionStatus::Running => {
                    let stopping = database.transition_browser_session(
                        id,
                        user_id,
                        &[BrowserSessionStatus::Running],
                        BrowserSessionStatus::Stopping,
                        None,
                    );
                    match stopping {
                        Ok(Some(_)) => {}
                        Ok(None) => {
                            drop(permit);
                            return;
                        }
                        Err(error) => {
                            tracing::error!(session_id = id, error = %error, "browser crash state update failed");
                        }
                    }

                    let kill_result = monitor_runtime.lock().await.kill_browser().await;
                    let next_status = if kill_result.is_ok() {
                        BrowserSessionStatus::Crashed
                    } else {
                        if let Err(error) = kill_result {
                            tracing::error!(session_id = id, error = %error, "unexpected browser exit cleanup failed");
                        }
                        BrowserSessionStatus::Failed
                    };
                    if let Err(error) = database.transition_browser_session(
                        id,
                        user_id,
                        &[BrowserSessionStatus::Stopping],
                        next_status,
                        None,
                    ) {
                        tracing::error!(session_id = id, error = %error, "browser crash state update failed");
                    }
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::error!(session_id = id, error = %error, "browser crash status lookup failed");
                }
            }
            drop(permit);
        });

        {
            let mut sessions = self.sessions.lock().await;
            if sessions.contains_key(&id) {
                drop(sessions);
                drop(monitor_ready);
                let _ = runtime.lock().await.close().await;
                let _ = monitor.await;
                return Err(BrowserSessionError::Conflict);
            }
            sessions.insert(
                id,
                ManagedSession {
                    user_id,
                    runtime: runtime.clone(),
                    monitor,
                },
            );
        }

        let running = match self.db.transition_browser_session(
            id,
            user_id,
            &[BrowserSessionStatus::Starting],
            BrowserSessionStatus::Running,
            None,
        ) {
            Ok(Some(running)) => running,
            Ok(None) => {
                drop(monitor_ready);
                let _ = self.close_managed_session(id).await;
                return Err(BrowserSessionError::Conflict);
            }
            Err(error) => {
                let _ = self.db.transition_browser_session(
                    id,
                    user_id,
                    &[BrowserSessionStatus::Starting],
                    BrowserSessionStatus::Failed,
                    None,
                );
                drop(monitor_ready);
                let _ = self.close_managed_session(id).await;
                return Err(BrowserSessionError::Database(error));
            }
        };
        let _ = monitor_ready.send(());
        Ok(running)
    }

    pub async fn stop(
        &self,
        user_id: i64,
        id: i64,
    ) -> Result<BrowserSessionRecord, BrowserSessionError> {
        loop {
            let current = self.get(user_id, id).await?;
            if current.status == BrowserSessionStatus::Stopped {
                return Ok(current);
            }
            if matches!(
                current.status,
                BrowserSessionStatus::Starting | BrowserSessionStatus::Stopping
            ) {
                return Err(BrowserSessionError::Conflict);
            }
            if self
                .db
                .transition_browser_session(
                    id,
                    user_id,
                    &[current.status],
                    BrowserSessionStatus::Stopping,
                    None,
                )?
                .is_some()
            {
                break;
            }
        }

        let managed = self.sessions.lock().await.remove(&id);
        if let Some(managed) = managed {
            if managed.user_id != user_id {
                self.sessions.lock().await.insert(id, managed);
                return Err(BrowserSessionError::NotFound);
            }
            let close_result = managed.runtime.lock().await.close().await;
            if let Err(error) = close_result {
                let _ = self.db.transition_browser_session(
                    id,
                    user_id,
                    &[BrowserSessionStatus::Stopping],
                    BrowserSessionStatus::Failed,
                    None,
                );
                self.sessions.lock().await.insert(id, managed);
                return Err(BrowserSessionError::Browser(error));
            }
            managed.monitor.await.map_err(|error| {
                BrowserSessionError::Browser(BrowserError::Shutdown(error.to_string()))
            })?;
        }

        self.db
            .transition_browser_session(
                id,
                user_id,
                &[BrowserSessionStatus::Stopping],
                BrowserSessionStatus::Stopped,
                None,
            )?
            .ok_or(BrowserSessionError::Conflict)
    }

    pub async fn delete(&self, user_id: i64, id: i64) -> Result<(), BrowserSessionError> {
        let session = self.get(user_id, id).await?;
        if session.status != BrowserSessionStatus::Stopped {
            self.stop(user_id, id).await?;
        }

        let profile_path = self.profile_path(user_id, id);
        if profile_path.exists() {
            let profile_root = self.profile_root.canonicalize()?;
            let canonical_path = profile_path.canonicalize()?;
            if !canonical_path.starts_with(&profile_root) {
                return Err(BrowserSessionError::Filesystem(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "browser profile path escapes its root",
                )));
            }
            std::fs::remove_dir_all(profile_path)?;
        }
        if self.db.delete_browser_session(id, user_id)? {
            Ok(())
        } else {
            Err(BrowserSessionError::NotFound)
        }
    }

    pub async fn shutdown(&self) -> Result<(), BrowserSessionError> {
        let sessions: Vec<(i64, i64)> = self
            .sessions
            .lock()
            .await
            .iter()
            .map(|(id, session)| (*id, session.user_id))
            .collect();
        let mut first_error = None;
        for (id, user_id) in sessions {
            if let Err(error) = self.stop(user_id, id).await {
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    #[cfg(test)]
    async fn kill_browser_for_test(
        &self,
        user_id: i64,
        id: i64,
    ) -> Result<(), BrowserSessionError> {
        let runtime = {
            let sessions = self.sessions.lock().await;
            let session = sessions.get(&id).ok_or(BrowserSessionError::NotFound)?;
            if session.user_id != user_id {
                return Err(BrowserSessionError::NotFound);
            }
            session.runtime.clone()
        };
        let result = runtime.lock().await.kill_browser().await;
        result.map_err(BrowserSessionError::Browser)
    }

    #[cfg(test)]
    async fn abort_handler_for_test(
        &self,
        user_id: i64,
        id: i64,
    ) -> Result<(), BrowserSessionError> {
        let runtime = {
            let sessions = self.sessions.lock().await;
            let session = sessions.get(&id).ok_or(BrowserSessionError::NotFound)?;
            if session.user_id != user_id {
                return Err(BrowserSessionError::NotFound);
            }
            session.runtime.clone()
        };
        runtime.lock().await.handler.abort();
        Ok(())
    }
}

fn create_private_profile_directory(root: &Path, profile: &Path) -> io::Result<()> {
    std::fs::create_dir_all(profile)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let user_directory = profile.parent().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "profile path has no user directory",
            )
        })?;
        let directories = [root, user_directory, profile];
        for directory in directories {
            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(())
}

#[derive(Deserialize)]
pub(crate) struct CreateSessionRequest {
    display_name: Option<String>,
}

#[derive(Serialize)]
struct SessionResponse {
    id: i64,
    display_name: String,
    status: BrowserSessionStatus,
    created_at: String,
    updated_at: String,
}

impl From<BrowserSessionRecord> for SessionResponse {
    fn from(session: BrowserSessionRecord) -> Self {
        Self {
            id: session.id,
            display_name: session.display_name,
            status: session.status,
            created_at: session.created_at,
            updated_at: session.updated_at,
        }
    }
}

#[derive(Serialize)]
struct SessionErrorResponse {
    detail: &'static str,
}

fn session_error_response(error: BrowserSessionError) -> Response {
    let (status, detail) = match error {
        BrowserSessionError::NotFound => (StatusCode::NOT_FOUND, "browser session not found"),
        BrowserSessionError::Conflict => (StatusCode::CONFLICT, "browser session state conflict"),
        BrowserSessionError::CapacityReached => (
            StatusCode::TOO_MANY_REQUESTS,
            "browser session capacity reached",
        ),
        BrowserSessionError::InvalidLimit | BrowserSessionError::Database(_) => {
            tracing::error!("browser session database or configuration operation failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "browser session operation failed",
            )
        }
        BrowserSessionError::Browser(_) => {
            tracing::error!("managed browser operation failed");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "managed browser operation failed",
            )
        }
        BrowserSessionError::Filesystem(error) => {
            tracing::error!(kind = ?error.kind(), "browser profile filesystem operation failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "browser profile operation failed",
            )
        }
    };
    (status, Json(SessionErrorResponse { detail })).into_response()
}

pub(crate) async fn create_session(
    State(app): State<crate::auth::AppState>,
    user: crate::auth::AuthUser,
    Json(request): Json<CreateSessionRequest>,
) -> Response {
    let display_name = request.display_name.as_deref().unwrap_or_default();
    match app
        .browser_sessions
        .create(user.user_id, display_name)
        .await
    {
        Ok(session) => (StatusCode::CREATED, Json(SessionResponse::from(session))).into_response(),
        Err(error) => session_error_response(error),
    }
}

pub(crate) async fn list_sessions(
    State(app): State<crate::auth::AppState>,
    user: crate::auth::AuthUser,
) -> Response {
    match app.browser_sessions.list(user.user_id).await {
        Ok(sessions) => Json(
            sessions
                .into_iter()
                .map(SessionResponse::from)
                .collect::<Vec<_>>(),
        )
        .into_response(),
        Err(error) => session_error_response(error),
    }
}

pub(crate) async fn get_session(
    State(app): State<crate::auth::AppState>,
    user: crate::auth::AuthUser,
    AxumPath(id): AxumPath<i64>,
) -> Response {
    match app.browser_sessions.get(user.user_id, id).await {
        Ok(session) => Json(SessionResponse::from(session)).into_response(),
        Err(error) => session_error_response(error),
    }
}

pub(crate) async fn start_session(
    State(app): State<crate::auth::AppState>,
    user: crate::auth::AuthUser,
    AxumPath(id): AxumPath<i64>,
) -> Response {
    match app.browser_sessions.start(user.user_id, id).await {
        Ok(session) => Json(SessionResponse::from(session)).into_response(),
        Err(error) => session_error_response(error),
    }
}

pub(crate) async fn stop_session(
    State(app): State<crate::auth::AppState>,
    user: crate::auth::AuthUser,
    AxumPath(id): AxumPath<i64>,
) -> Response {
    match app.browser_sessions.stop(user.user_id, id).await {
        Ok(session) => Json(SessionResponse::from(session)).into_response(),
        Err(error) => session_error_response(error),
    }
}

pub(crate) async fn delete_session(
    State(app): State<crate::auth::AppState>,
    user: crate::auth::AuthUser,
    AxumPath(id): AxumPath<i64>,
) -> Response {
    match app.browser_sessions.delete(user.user_id, id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => session_error_response(error),
    }
}

async fn drive_handler(
    mut handler: Handler,
    termination_sender: watch::Sender<Option<Result<(), BrowserError>>>,
) {
    let result = loop {
        match handler.next().await {
            Some(Ok(_)) => {}
            Some(Err(error)) => break Err(BrowserError::Handler(error.to_string())),
            None => break Ok(()),
        }
    };
    let _ = termination_sender.send(Some(result));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::persistence::{BrowserSessionStatus, Db};
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    fn temporary_profile(tag: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("xba-browser-{}-{nonce}-{tag}", std::process::id(),));
        let _ = std::fs::remove_dir_all(&path);
        path
    }

    #[tokio::test]
    async fn runtime_launches_and_closes_chromium_with_its_profile() {
        let _guard = BROWSER_TEST_LOCK.lock().await;
        let profile = temporary_profile("runtime");
        let launch_started = Instant::now();

        let mut runtime = BrowserRuntime::launch(&profile).await.unwrap();
        let launch_time = launch_started.elapsed();
        assert!(profile.is_dir());

        #[cfg(target_os = "linux")]
        if let Some(pid) = runtime
            .browser
            .get_mut_child()
            .and_then(|child| child.as_mut_inner().id())
        {
            let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
            let rss = status
                .lines()
                .find(|line| line.starts_with("VmRSS:"))
                .unwrap_or("VmRSS: unavailable");
            println!("Chromium main pid={pid} {rss}");
        }

        let close_started = Instant::now();
        runtime.close().await.unwrap();
        let close_time = close_started.elapsed();

        assert!(launch_time < Duration::from_secs(45));
        assert!(close_time < Duration::from_secs(20));
        println!("Chromium launch={launch_time:?} close={close_time:?}");
        let _ = std::fs::remove_dir_all(profile);
    }

    #[tokio::test]
    async fn runtime_profiles_isolate_and_persist_cookies() {
        let _guard = BROWSER_TEST_LOCK.lock().await;
        use chromiumoxide::cdp::browser_protocol::network::{CookieParam, TimeSinceEpoch};

        let profile_a = temporary_profile("profile-a");
        let profile_b = temporary_profile("profile-b");
        let expires = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs_f64()
            + 3600.0;
        let cookie = CookieParam::builder()
            .url("https://example.test/")
            .name("xba_profile_test")
            .value("private-test-value")
            .expires(TimeSinceEpoch::new(expires))
            .build()
            .unwrap();

        let mut first = BrowserRuntime::launch(&profile_a).await.unwrap();
        first.browser.set_cookies(vec![cookie]).await.unwrap();
        first.close().await.unwrap();

        let second = BrowserRuntime::launch(&profile_b).await.unwrap();
        let second_cookies = second.browser.get_cookies().await.unwrap();
        assert!(!second_cookies
            .iter()
            .any(|candidate| candidate.name == "xba_profile_test"));
        let mut second = second;
        second.close().await.unwrap();

        let mut restarted = BrowserRuntime::launch(&profile_a).await.unwrap();
        let persisted_cookies = restarted.browser.get_cookies().await.unwrap();
        assert!(persisted_cookies
            .iter()
            .any(|candidate| candidate.name == "xba_profile_test"));
        restarted.close().await.unwrap();

        let _ = std::fs::remove_dir_all(profile_a);
        let _ = std::fs::remove_dir_all(profile_b);
    }

    #[tokio::test]
    async fn runtime_close_timeout_kills_and_reaps_chromium() {
        let _guard = BROWSER_TEST_LOCK.lock().await;
        let profile = temporary_profile("timeout");
        let mut runtime = BrowserRuntime::launch(&profile).await.unwrap();

        runtime.close_with_timeout(Duration::ZERO).await.unwrap();
        assert!(runtime.browser.try_wait().unwrap().is_some());

        let _ = std::fs::remove_dir_all(profile);
    }

    fn browser_test_db() -> Arc<Db> {
        let db = Arc::new(Db::open_in_memory().unwrap());
        db.migrate().unwrap();
        db
    }

    fn file_backed_browser_test_db(path: &Path) -> Arc<Db> {
        let db = Arc::new(Db::open(path).unwrap());
        db.migrate().unwrap();
        db
    }

    fn insert_browser_user(db: &Db, telegram_id: i64, username: &str) -> i64 {
        crate::auth::upsert_telegram_user(db, telegram_id, username).unwrap()
    }

    async fn manager_with_capacity(max_sessions: u32) -> (BrowserSessionManager, Arc<Db>) {
        let db = browser_test_db();
        let profile_root = temporary_profile("manager").join("browser-profiles");
        let manager = BrowserSessionManager::new(db.clone(), profile_root, max_sessions).unwrap();
        (manager, db)
    }

    #[tokio::test]
    async fn start_stop_reuses_the_same_persistent_profile() {
        let _guard = BROWSER_TEST_LOCK.lock().await;
        let (manager, db) = manager_with_capacity(1).await;
        let user_id = insert_browser_user(&db, 201, "alice");
        let created = manager.create(user_id, "Research").await.unwrap();
        let profile_path = manager.profile_path(user_id, created.id);

        let running = manager.start(user_id, created.id).await.unwrap();
        assert_eq!(running.status, BrowserSessionStatus::Running);
        let expected_reference = manager.profile_reference(user_id, created.id);
        assert_eq!(
            running.profile_storage_reference.as_deref(),
            Some(expected_reference.as_str())
        );
        let stopped = manager.stop(user_id, created.id).await.unwrap();
        assert_eq!(stopped.status, BrowserSessionStatus::Stopped);

        let restarted = manager.start(user_id, created.id).await.unwrap();
        assert_eq!(restarted.status, BrowserSessionStatus::Running);
        manager.stop(user_id, created.id).await.unwrap();
        manager.delete(user_id, created.id).await.unwrap();
        assert!(!profile_path.exists());
        assert!(manager.get(user_id, created.id).await.is_err());
    }

    #[tokio::test]
    async fn capacity_limit_allows_only_one_competing_session_start() {
        let _guard = BROWSER_TEST_LOCK.lock().await;
        let (manager, db) = manager_with_capacity(1).await;
        let alice = insert_browser_user(&db, 202, "alice");
        let bob = insert_browser_user(&db, 206, "bob");
        let first = manager.create(alice, "First").await.unwrap();
        let second = manager.create(bob, "Second").await.unwrap();
        assert_ne!(
            manager.profile_path(alice, first.id),
            manager.profile_path(bob, second.id)
        );

        let (first_result, second_result) = tokio::join!(
            manager.start(alice, first.id),
            manager.start(bob, second.id)
        );
        let (running_user, running_id) = match (first_result, second_result) {
            (Ok(_), Err(BrowserSessionError::CapacityReached)) => (alice, first.id),
            (Err(BrowserSessionError::CapacityReached), Ok(_)) => (bob, second.id),
            results => panic!("expected one running session and one capacity error: {results:?}"),
        };
        assert_eq!(manager.sessions.lock().await.len(), 1);
        manager.stop(running_user, running_id).await.unwrap();
        manager.delete(alice, first.id).await.unwrap();
        manager.delete(bob, second.id).await.unwrap();
    }

    #[tokio::test]
    async fn concurrent_start_requests_do_not_launch_duplicate_browsers() {
        let _guard = BROWSER_TEST_LOCK.lock().await;
        let (manager, db) = manager_with_capacity(2).await;
        let user_id = insert_browser_user(&db, 203, "alice");
        let session = manager.create(user_id, "Research").await.unwrap();

        let (first, second) = tokio::join!(
            manager.start(user_id, session.id),
            manager.start(user_id, session.id)
        );
        assert!(first.is_ok() || second.is_ok());
        assert_eq!(manager.sessions.lock().await.len(), 1);
        manager.stop(user_id, session.id).await.unwrap();
        manager.delete(user_id, session.id).await.unwrap();
    }

    #[tokio::test]
    async fn unexpected_browser_exit_marks_crashed_and_releases_capacity() {
        let _guard = BROWSER_TEST_LOCK.lock().await;
        let (manager, db) = manager_with_capacity(1).await;
        let user_id = insert_browser_user(&db, 204, "alice");
        let crashed = manager.create(user_id, "Crash").await.unwrap();
        let next = manager.create(user_id, "Next").await.unwrap();
        manager.start(user_id, crashed.id).await.unwrap();

        manager
            .kill_browser_for_test(user_id, crashed.id)
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if manager.get(user_id, crashed.id).await.unwrap().status
                    == BrowserSessionStatus::Crashed
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();

        assert_eq!(
            manager.start(user_id, next.id).await.unwrap().status,
            BrowserSessionStatus::Running
        );
        manager.stop(user_id, next.id).await.unwrap();
        manager.stop(user_id, crashed.id).await.unwrap();
        manager.delete(user_id, crashed.id).await.unwrap();
        manager.delete(user_id, next.id).await.unwrap();
    }

    #[tokio::test]
    async fn unexpected_handler_exit_kills_browser_and_releases_capacity() {
        let _guard = BROWSER_TEST_LOCK.lock().await;
        let (manager, db) = manager_with_capacity(1).await;
        let user_id = insert_browser_user(&db, 207, "alice");
        let crashed = manager.create(user_id, "Handler crash").await.unwrap();
        let next = manager.create(user_id, "Next").await.unwrap();
        manager.start(user_id, crashed.id).await.unwrap();

        manager
            .abort_handler_for_test(user_id, crashed.id)
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if manager.get(user_id, crashed.id).await.unwrap().status
                    == BrowserSessionStatus::Crashed
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();

        let runtime = manager
            .sessions
            .lock()
            .await
            .get(&crashed.id)
            .unwrap()
            .runtime
            .clone();
        let child_exited = runtime.lock().await.browser.try_wait().unwrap().is_some();

        assert_eq!(
            manager.start(user_id, next.id).await.unwrap().status,
            BrowserSessionStatus::Running
        );
        manager.stop(user_id, next.id).await.unwrap();
        manager.stop(user_id, crashed.id).await.unwrap();
        manager.delete(user_id, crashed.id).await.unwrap();
        manager.delete(user_id, next.id).await.unwrap();
        assert!(child_exited, "handler termination must not orphan Chromium");
    }

    #[tokio::test]
    async fn profile_creation_failure_sets_failed_and_releases_capacity() {
        let _guard = BROWSER_TEST_LOCK.lock().await;
        let (manager, db) = manager_with_capacity(1).await;
        let user_id = insert_browser_user(&db, 205, "alice");
        let failed = manager.create(user_id, "Bad profile").await.unwrap();
        let failing_path = manager.profile_path(user_id, failed.id);
        std::fs::create_dir_all(failing_path.parent().unwrap()).unwrap();
        std::fs::write(&failing_path, b"not a directory").unwrap();

        assert!(matches!(
            manager.start(user_id, failed.id).await,
            Err(BrowserSessionError::Filesystem(_))
        ));
        assert_eq!(
            manager.get(user_id, failed.id).await.unwrap().status,
            BrowserSessionStatus::Failed
        );

        let next = manager.create(user_id, "Good profile").await.unwrap();
        assert_eq!(
            manager.start(user_id, next.id).await.unwrap().status,
            BrowserSessionStatus::Running
        );
        manager.stop(user_id, next.id).await.unwrap();
        manager.delete(user_id, next.id).await.unwrap();
        std::fs::remove_file(failing_path).unwrap();
        manager.delete(user_id, failed.id).await.unwrap();
    }

    #[tokio::test]
    async fn manager_recover_marks_stale_states_and_normalizes_legacy_ready() {
        let root = temporary_profile("recover");
        let db = file_backed_browser_test_db(&root.join("xba.db"));
        let user_id = insert_browser_user(&db, 208, "alice");

        for (index, status) in [
            BrowserSessionStatus::Running,
            BrowserSessionStatus::Starting,
            BrowserSessionStatus::Stopping,
        ]
        .into_iter()
        .enumerate()
        {
            let session = db
                .create_browser_session(user_id, &format!("Active {index}"))
                .unwrap();
            db.transition_browser_session(
                session.id,
                user_id,
                &[BrowserSessionStatus::Stopped],
                status,
                None,
            )
            .unwrap()
            .unwrap();
        }

        let legacy = db.create_browser_session(user_id, "Legacy ready").unwrap();
        db.with_connection(|connection| {
            connection.execute(
                "UPDATE browser_sessions SET status = 'ready' WHERE id = ?1",
                [legacy.id],
            )?;
            Ok(())
        })
        .unwrap();

        let manager =
            BrowserSessionManager::new(db.clone(), root.join("browser-profiles"), 2).unwrap();
        assert_eq!(manager.recover().await.unwrap(), 4);
        assert_eq!(
            manager.get(user_id, legacy.id).await.unwrap().status,
            BrowserSessionStatus::Stopped
        );
        assert_eq!(
            db.list_browser_sessions(user_id)
                .unwrap()
                .into_iter()
                .filter(|session| session.status == BrowserSessionStatus::Failed)
                .count(),
            3
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn manager_restart_reuses_the_persistent_profile() {
        let _guard = BROWSER_TEST_LOCK.lock().await;
        let root = temporary_profile("restart");
        let database_path = root.join("xba.db");
        let profile_root = root.join("browser-profiles");
        let db = file_backed_browser_test_db(&database_path);
        let user_id = insert_browser_user(&db, 209, "alice");
        let first_manager =
            BrowserSessionManager::new(db.clone(), profile_root.clone(), 1).unwrap();
        let session = first_manager.create(user_id, "Restart").await.unwrap();
        let profile_path = first_manager.profile_path(user_id, session.id);
        let started = first_manager.start(user_id, session.id).await.unwrap();
        let profile_reference = started.profile_storage_reference.clone();

        first_manager.shutdown().await.unwrap();
        assert!(profile_path.is_dir());
        drop(first_manager);
        drop(db);

        let reopened_db = file_backed_browser_test_db(&database_path);
        let second_manager =
            BrowserSessionManager::new(reopened_db.clone(), profile_root, 1).unwrap();
        second_manager.recover().await.unwrap();
        let recovered = second_manager.get(user_id, session.id).await.unwrap();
        assert_eq!(recovered.status, BrowserSessionStatus::Stopped);
        assert_eq!(recovered.profile_storage_reference, profile_reference);
        assert_eq!(
            second_manager
                .start(user_id, session.id)
                .await
                .unwrap()
                .status,
            BrowserSessionStatus::Running
        );
        second_manager.stop(user_id, session.id).await.unwrap();
        second_manager.delete(user_id, session.id).await.unwrap();
        drop(second_manager);
        drop(reopened_db);
        let _ = std::fs::remove_dir_all(root);
    }
}
