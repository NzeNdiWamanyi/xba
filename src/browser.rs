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
use tokio::sync::{oneshot, watch, Mutex, OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinHandle;
use tokio::time::timeout;

const BROWSER_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);
const BROWSER_LAUNCH_TIMEOUT: Duration = Duration::from_secs(30);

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
        let config = Self::build_config(profile_dir)?;
        let (_cancellation_sender, cancellation) = oneshot::channel();
        Self::launch_with_config_cancellable(config, BROWSER_LAUNCH_TIMEOUT, cancellation).await
    }

    async fn launch_cancellable(
        profile_dir: PathBuf,
        cancellation: oneshot::Receiver<()>,
    ) -> Result<Self, BrowserError> {
        let config = Self::build_config(&profile_dir)?;
        Self::launch_with_config_cancellable(config, BROWSER_LAUNCH_TIMEOUT, cancellation).await
    }

    fn build_config(profile_dir: &Path) -> Result<BrowserConfig, BrowserError> {
        let config_builder = BrowserConfig::builder().user_data_dir(profile_dir);
        #[cfg(test)]
        let config_builder = match std::env::var("USER").as_deref() {
            Ok("root") => config_builder.no_sandbox(),
            _ => config_builder,
        };

        let config = config_builder
            .build()
            .map_err(|error| BrowserError::Launch(error.to_string()))?;
        Ok(config)
    }

    #[cfg(test)]
    async fn launch_with_config(
        config: BrowserConfig,
        duration: Duration,
    ) -> Result<Self, BrowserError> {
        let (_cancellation_sender, cancellation) = oneshot::channel();
        Self::launch_with_config_cancellable(config, duration, cancellation).await
    }

    async fn launch_with_config_cancellable(
        config: BrowserConfig,
        duration: Duration,
        mut cancellation: oneshot::Receiver<()>,
    ) -> Result<Self, BrowserError> {
        let mut launch = tokio::spawn(async move { Browser::launch(config).await });
        let launched = tokio::select! {
            result = timeout(duration, &mut launch) => match result {
                Ok(result) => result.map_err(|error| {
                    BrowserError::Launch(format!("Chromium launch task failed: {error}"))
                })?,
                Err(_) => {
                    launch.abort();
                    let _ = launch.await;
                    return Err(BrowserError::Launch(
                        "Chromium launch exceeded its deadline".to_owned(),
                    ));
                }
            },
            _ = &mut cancellation => {
                launch.abort();
                let _ = launch.await;
                return Err(BrowserError::Launch(
                    "Chromium launch was canceled".to_owned(),
                ));
            }
        };
        let (browser, handler) =
            launched.map_err(|error| BrowserError::Launch(error.to_string()))?;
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
    permit: Arc<Mutex<Option<OwnedSemaphorePermit>>>,
}

/// Owns durable session operations and the live browser processes.
pub struct BrowserSessionManager {
    db: Arc<Db>,
    profile_root: PathBuf,
    capacity: Arc<Semaphore>,
    sessions: Arc<Mutex<HashMap<i64, ManagedSession>>>,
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

        let profile_root = canonical_profile_root(&profile_root)?;
        Ok(Self {
            db,
            profile_root,
            capacity: Arc::new(Semaphore::new(permits)),
            sessions: Arc::new(Mutex::new(HashMap::new())),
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
        managed.permit.lock().await.take();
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

        let (launch_cancel_sender, launch_cancel_receiver) = oneshot::channel();
        let (runtime_sender, runtime_receiver) = oneshot::channel();
        let (start_committed_sender, start_committed_receiver) = oneshot::channel();
        let database = self.db.clone();
        let sessions = self.sessions.clone();
        tokio::spawn(async move {
            let runtime = match BrowserRuntime::launch_cancellable(
                profile_path,
                launch_cancel_receiver,
            )
            .await
            {
                Ok(runtime) => runtime,
                Err(error) => {
                    if let Err(state_error) = database.transition_browser_session(
                        id,
                        user_id,
                        &[BrowserSessionStatus::Starting],
                        BrowserSessionStatus::Failed,
                        None,
                    ) {
                        tracing::error!(
                            session_id = id,
                            error = %state_error,
                            "cancelled browser start state update failed"
                        );
                    }
                    drop(permit);
                    let _ = runtime_sender.send(Err(BrowserSessionError::Browser(error)));
                    return;
                }
            };
            let runtime = Arc::new(Mutex::new(runtime));
            let permit = Arc::new(Mutex::new(Some(permit)));
            if runtime_sender
                .send(Ok((runtime.clone(), permit.clone())))
                .is_err()
            {
                cleanup_cancelled_start(database, sessions, id, user_id, runtime, permit).await;
                return;
            }
            if start_committed_receiver.await.is_err() {
                cleanup_cancelled_start(database, sessions, id, user_id, runtime, permit).await;
            }
        });

        let (runtime, permit) = match runtime_receiver.await {
            Ok(Ok(started)) => started,
            Ok(Err(error)) => return Err(error),
            Err(_) => {
                let _ = self.db.transition_browser_session(
                    id,
                    user_id,
                    &[BrowserSessionStatus::Starting],
                    BrowserSessionStatus::Failed,
                    None,
                );
                return Err(BrowserSessionError::Browser(BrowserError::Launch(
                    "browser startup task ended unexpectedly".to_owned(),
                )));
            }
        };
        drop(launch_cancel_sender);

        let start_result = async {
            let monitor_runtime = runtime.clone();
            let monitor_permit = permit.clone();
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
                            Ok(Some(_)) => {
                                let expected = [BrowserSessionStatus::Stopping];
                                let kill_result =
                                    monitor_runtime.lock().await.kill_browser().await;
                                if let Err(error) = &kill_result {
                                    tracing::error!(session_id = id, error = %error, "unexpected browser exit cleanup failed");
                                }
                                if let Err(error) = finish_unexpected_exit(
                                    &database,
                                    id,
                                    user_id,
                                    &expected,
                                    &monitor_permit,
                                    kill_result,
                                )
                                .await
                                {
                                    tracing::error!(session_id = id, error = %error, "browser crash state update failed");
                                }
                            }
                            Ok(None) => {}
                            Err(error) => {
                                tracing::error!(session_id = id, error = %error, "browser crash state update failed");
                                let expected = [
                                    BrowserSessionStatus::Running,
                                    BrowserSessionStatus::Stopping,
                                ];
                                let kill_result =
                                    monitor_runtime.lock().await.kill_browser().await;
                                if let Err(error) = &kill_result {
                                    tracing::error!(session_id = id, error = %error, "unexpected browser exit cleanup failed");
                                }
                                if let Err(error) = finish_unexpected_exit(
                                    &database,
                                    id,
                                    user_id,
                                    &expected,
                                    &monitor_permit,
                                    kill_result,
                                )
                                .await
                                {
                                    tracing::error!(session_id = id, error = %error, "browser crash state update failed");
                                }
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(error) => {
                        tracing::error!(session_id = id, error = %error, "browser crash status lookup failed");
                    }
                }
            });

            {
                let mut sessions = self.sessions.lock().await;
                if sessions.contains_key(&id) {
                    drop(sessions);
                    drop(monitor_ready);
                    let _ = runtime.lock().await.close().await;
                    let _ = monitor.await;
                    permit.lock().await.take();
                    return Err(BrowserSessionError::Conflict);
                }
                sessions.insert(
                    id,
                    ManagedSession {
                        user_id,
                        runtime: runtime.clone(),
                        monitor,
                        permit: permit.clone(),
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
        .await;
        let _ = start_committed_sender.send(());
        start_result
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
            managed.permit.lock().await.take();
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

    async fn reserve_delete(
        &self,
        user_id: i64,
        id: i64,
    ) -> Result<BrowserSessionRecord, BrowserSessionError> {
        loop {
            let current = self.get(user_id, id).await?;
            if matches!(
                current.status,
                BrowserSessionStatus::Starting | BrowserSessionStatus::Stopping
            ) {
                return Err(BrowserSessionError::Conflict);
            }
            if let Some(reserved) = self.db.transition_browser_session(
                id,
                user_id,
                &[current.status],
                BrowserSessionStatus::Stopping,
                None,
            )? {
                return Ok(reserved);
            }
        }
    }

    pub async fn delete(&self, user_id: i64, id: i64) -> Result<(), BrowserSessionError> {
        self.reserve_delete(user_id, id).await?;
        if let Err(error) = self.close_managed_session(id).await {
            let _ = self.db.transition_browser_session(
                id,
                user_id,
                &[BrowserSessionStatus::Stopping],
                BrowserSessionStatus::Failed,
                None,
            );
            return Err(error);
        }

        let profile_path = self.profile_path(user_id, id);
        let cleanup_result = (|| match std::fs::symlink_metadata(&profile_path) {
            Ok(metadata) if metadata.file_type().is_symlink() => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "browser profile path is a symlink",
            )),
            Ok(_) => {
                let profile_root = self.profile_root.canonicalize()?;
                let canonical_path = profile_path.canonicalize()?;
                if !canonical_path.starts_with(&profile_root) {
                    Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "browser profile path escapes its root",
                    ))
                } else {
                    std::fs::remove_dir_all(&profile_path)
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        })();
        if let Err(error) = cleanup_result {
            let _ = self.db.transition_browser_session(
                id,
                user_id,
                &[BrowserSessionStatus::Stopping],
                BrowserSessionStatus::Stopped,
                None,
            );
            return Err(BrowserSessionError::Filesystem(error));
        }
        if self.db.delete_browser_session(id, user_id)? {
            Ok(())
        } else {
            let _ = self.db.transition_browser_session(
                id,
                user_id,
                &[BrowserSessionStatus::Stopping],
                BrowserSessionStatus::Stopped,
                None,
            );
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

async fn cleanup_cancelled_start(
    database: Arc<Db>,
    sessions: Arc<Mutex<HashMap<i64, ManagedSession>>>,
    id: i64,
    user_id: i64,
    runtime: Arc<Mutex<BrowserRuntime>>,
    permit: Arc<Mutex<Option<OwnedSemaphorePermit>>>,
) {
    let managed = sessions.lock().await.remove(&id);
    let close_result = runtime.lock().await.close().await;
    if let Err(error) = &close_result {
        tracing::error!(session_id = id, error = %error, "cancelled browser start cleanup failed");
    }

    if close_result.is_ok() {
        permit.lock().await.take();
        if let Some(managed) = managed {
            if let Err(error) = managed.monitor.await {
                tracing::error!(
                    session_id = id,
                    error = %error,
                    "cancelled browser start monitor shutdown failed"
                );
            }
        }
    } else {
        let monitor = managed
            .map(|managed| managed.monitor)
            .unwrap_or_else(|| tokio::spawn(async {}));
        sessions.lock().await.insert(
            id,
            ManagedSession {
                user_id,
                runtime,
                monitor,
                permit,
            },
        );
    }

    if let Err(error) = database.transition_browser_session(
        id,
        user_id,
        &[BrowserSessionStatus::Starting],
        BrowserSessionStatus::Failed,
        None,
    ) {
        tracing::error!(
            session_id = id,
            error = %error,
            "cancelled browser start state update failed"
        );
    }
}

fn create_private_profile_directory(root: &Path, profile: &Path) -> io::Result<()> {
    let relative = profile.strip_prefix(root).map_err(|_| {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            "browser profile path is outside its root",
        )
    })?;
    if relative.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "browser profile path must be below its root",
        ));
    }

    let mut current = root.to_path_buf();
    ensure_private_directory(&current)?;
    for component in relative.components() {
        let std::path::Component::Normal(component) = component else {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "browser profile path contains an invalid component",
            ));
        };
        current.push(component);
        ensure_private_directory(&current)?;
    }
    Ok(())
}

fn ensure_private_directory(path: &Path) -> io::Result<()> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            create_private_directory(path)?;
            std::fs::symlink_metadata(path)?
        }
        Err(error) => return Err(error),
    };
    if metadata.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "symlink in browser profile path",
        ));
    }
    if !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            "non-directory in browser profile path",
        ));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn create_private_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = std::fs::DirBuilder::new();
        builder.mode(0o700);
        builder.create(path)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir(path)
    }
}

fn canonical_profile_root(profile_root: &Path) -> io::Result<PathBuf> {
    let name = profile_root.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "browser profile root must have a directory name",
        )
    })?;
    let parent = profile_root
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .canonicalize()?;
    let canonical_root = parent.join(name);

    match std::fs::symlink_metadata(&canonical_root) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "browser profile root cannot be a symlink",
        )),
        Ok(metadata) if !metadata.is_dir() => Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            "browser profile root must be a directory",
        )),
        Ok(_) => Ok(canonical_root),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(canonical_root),
        Err(error) => Err(error),
    }
}

async fn finish_unexpected_exit(
    database: &Db,
    id: i64,
    user_id: i64,
    expected: &[BrowserSessionStatus],
    permit: &Arc<Mutex<Option<OwnedSemaphorePermit>>>,
    kill_result: Result<(), BrowserError>,
) -> Result<(), BrowserSessionError> {
    let next_status = if kill_result.is_ok() {
        BrowserSessionStatus::Crashed
    } else {
        BrowserSessionStatus::Failed
    };
    let transition_result =
        database.transition_browser_session(id, user_id, expected, next_status, None);
    if kill_result.is_ok() {
        permit.lock().await.take();
    }
    transition_result.map(|_| ()).map_err(Into::into)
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
    use std::sync::atomic::{AtomicBool, Ordering};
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

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn launch_timeout_kills_child_when_websocket_connect_stalls() {
        use std::os::unix::fs::PermissionsExt;

        let _guard = BROWSER_TEST_LOCK.lock().await;
        let root = temporary_profile("stalled-connect");
        std::fs::create_dir_all(&root).unwrap();
        let executable = root.join("fake-chrome");
        let pid_file = root.join("child.pid");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepted = Arc::new(AtomicBool::new(false));
        let accepted_by_server = accepted.clone();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            accepted_by_server.store(true, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_secs(5)).await;
            drop(stream);
        });
        let script = format!(
            "#!/bin/sh\nprintf '%s' \"$$\" > \"{}\"\nprintf '%s\\n' 'DevTools listening on ws://127.0.0.1:{port}/devtools/browser/fake' >&2\nexec sleep 60\n",
            pid_file.display()
        );
        std::fs::write(&executable, script).unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut config = BrowserConfig::with_executable(&executable);
        config.user_data_dir = Some(root.join("profile"));

        let launch_started = Instant::now();
        let launch_result =
            BrowserRuntime::launch_with_config(config, Duration::from_millis(500)).await;
        let launch_time = launch_started.elapsed();
        let websocket_was_reached = accepted.load(Ordering::SeqCst);
        let pid = std::fs::read_to_string(&pid_file)
            .ok()
            .and_then(|pid| pid.parse::<u32>().ok());
        let process_reaped = if let Some(pid) = pid {
            tokio::time::timeout(Duration::from_secs(3), async {
                while Path::new(&format!("/proc/{pid}")).exists() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .is_ok()
        } else {
            false
        };

        server.abort();
        let _ = server.await;
        if !process_reaped {
            if let Some(pid) = pid {
                let _ = std::process::Command::new("kill")
                    .args(["-KILL", &pid.to_string()])
                    .status();
            }
        }
        let _ = std::fs::remove_dir_all(root);

        assert!(matches!(launch_result, Err(BrowserError::Launch(_))));
        assert!(
            launch_time < Duration::from_secs(3),
            "stalled WebSocket launch exceeded the outer deadline: {launch_time:?}"
        );
        assert!(
            websocket_was_reached,
            "test server did not accept a CDP WebSocket"
        );
        assert!(
            process_reaped,
            "timed out launch left its browser child alive"
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn launch_cancellation_kills_and_reaps_chromium_child() {
        use std::os::unix::fs::PermissionsExt;

        let _guard = BROWSER_TEST_LOCK.lock().await;
        let root = temporary_profile("cancelled-connect");
        std::fs::create_dir_all(&root).unwrap();
        let executable = root.join("fake-chrome");
        let pid_file = root.join("child.pid");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepted = Arc::new(AtomicBool::new(false));
        let accepted_by_server = accepted.clone();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            accepted_by_server.store(true, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_secs(5)).await;
            drop(stream);
        });
        let script = format!(
            "#!/bin/sh\nprintf '%s' \"$$\" > \"{}\"\nprintf '%s\\n' 'DevTools listening on ws://127.0.0.1:{port}/devtools/browser/fake' >&2\nexec sleep 60\n",
            pid_file.display()
        );
        std::fs::write(&executable, script).unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut config = BrowserConfig::with_executable(&executable);
        config.user_data_dir = Some(root.join("profile"));
        let (cancel_sender, cancel_receiver) = oneshot::channel();
        let launch = tokio::spawn(async move {
            BrowserRuntime::launch_with_config_cancellable(
                config,
                Duration::from_secs(10),
                cancel_receiver,
            )
            .await
        });

        tokio::time::timeout(Duration::from_secs(3), async {
            while !accepted.load(Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        cancel_sender.send(()).unwrap();
        let launch_result = launch.await.unwrap();
        let pid = std::fs::read_to_string(&pid_file)
            .ok()
            .and_then(|pid| pid.parse::<u32>().ok());
        let process_reaped = if let Some(pid) = pid {
            tokio::time::timeout(Duration::from_secs(3), async {
                while Path::new(&format!("/proc/{pid}")).exists() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .is_ok()
        } else {
            false
        };

        server.abort();
        let _ = server.await;
        if !process_reaped {
            if let Some(pid) = pid {
                let _ = std::process::Command::new("kill")
                    .args(["-KILL", &pid.to_string()])
                    .status();
            }
        }
        let _ = std::fs::remove_dir_all(root);

        assert!(matches!(launch_result, Err(BrowserError::Launch(_))));
        assert!(
            process_reaped,
            "cancelled launch left its browser child alive"
        );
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
        let data_root = temporary_profile("manager");
        std::fs::create_dir_all(&data_root).unwrap();
        let profile_root = data_root.join("browser-profiles");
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
        manager.delete(user_id, created.id).await.unwrap();
        assert!(!profile_path.exists());
        assert!(manager.get(user_id, created.id).await.is_err());
    }

    #[tokio::test]
    async fn delete_reservation_blocks_a_new_start_before_cleanup() {
        let (manager, db) = manager_with_capacity(1).await;
        let user_id = insert_browser_user(&db, 212, "alice");
        let session = manager.create(user_id, "Delete race").await.unwrap();

        let reserved = manager.reserve_delete(user_id, session.id).await.unwrap();
        assert_eq!(reserved.status, BrowserSessionStatus::Stopping);
        assert!(matches!(
            manager.start(user_id, session.id).await,
            Err(BrowserSessionError::Conflict)
        ));

        db.transition_browser_session(
            session.id,
            user_id,
            &[BrowserSessionStatus::Stopping],
            BrowserSessionStatus::Stopped,
            None,
        )
        .unwrap()
        .unwrap();
        manager.delete(user_id, session.id).await.unwrap();
    }

    #[tokio::test]
    async fn cancelling_start_cleans_starting_state_and_releases_capacity() {
        let _guard = BROWSER_TEST_LOCK.lock().await;
        let (manager, db) = manager_with_capacity(1).await;
        let manager = Arc::new(manager);
        let user_id = insert_browser_user(&db, 213, "alice");
        let session = manager.create(user_id, "Cancelled start").await.unwrap();
        let start_manager = manager.clone();
        let start = tokio::spawn(async move { start_manager.start(user_id, session.id).await });

        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if manager.get(user_id, session.id).await.unwrap().status
                    == BrowserSessionStatus::Starting
                {
                    start.abort();
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(start.await.unwrap_err().is_cancelled());

        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if manager.get(user_id, session.id).await.unwrap().status
                    != BrowserSessionStatus::Starting
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            manager.get(user_id, session.id).await.unwrap().status,
            BrowserSessionStatus::Failed
        );
        assert!(manager.capacity.clone().try_acquire_owned().is_ok());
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
    async fn handler_exit_during_stop_keeps_capacity_until_child_is_reaped() {
        let _guard = BROWSER_TEST_LOCK.lock().await;
        let (manager, db) = manager_with_capacity(1).await;
        let user_id = insert_browser_user(&db, 210, "alice");
        let stopping = manager.create(user_id, "Stopping").await.unwrap();
        let next = manager.create(user_id, "Next").await.unwrap();
        manager.start(user_id, stopping.id).await.unwrap();
        db.transition_browser_session(
            stopping.id,
            user_id,
            &[BrowserSessionStatus::Running],
            BrowserSessionStatus::Stopping,
            None,
        )
        .unwrap()
        .unwrap();

        manager
            .abort_handler_for_test(user_id, stopping.id)
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let finished = manager
                    .sessions
                    .lock()
                    .await
                    .get(&stopping.id)
                    .unwrap()
                    .monitor
                    .is_finished();
                if finished {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();

        let next_start = manager.start(user_id, next.id).await;
        let capacity_remained_held =
            matches!(next_start, Err(BrowserSessionError::CapacityReached));
        let next_started = next_start.is_ok();

        db.transition_browser_session(
            stopping.id,
            user_id,
            &[BrowserSessionStatus::Stopping],
            BrowserSessionStatus::Running,
            None,
        )
        .unwrap()
        .unwrap();
        manager.stop(user_id, stopping.id).await.unwrap();
        if next_started {
            manager.stop(user_id, next.id).await.unwrap();
        }
        if capacity_remained_held {
            manager.start(user_id, next.id).await.unwrap();
            manager.stop(user_id, next.id).await.unwrap();
        }
        manager.delete(user_id, stopping.id).await.unwrap();
        manager.delete(user_id, next.id).await.unwrap();
        assert!(
            capacity_remained_held,
            "handler termination during stopping must not release capacity before child cleanup"
        );
    }

    #[tokio::test]
    async fn failed_browser_kill_keeps_capacity_reserved() {
        let (manager, db) = manager_with_capacity(1).await;
        let user_id = insert_browser_user(&db, 211, "alice");
        let session = manager.create(user_id, "Failed cleanup").await.unwrap();
        db.transition_browser_session(
            session.id,
            user_id,
            &[BrowserSessionStatus::Stopped],
            BrowserSessionStatus::Stopping,
            None,
        )
        .unwrap()
        .unwrap();

        let permit = Arc::new(Mutex::new(Some(
            manager.capacity.clone().try_acquire_owned().unwrap(),
        )));
        let expected = [BrowserSessionStatus::Stopping];
        finish_unexpected_exit(
            &db,
            session.id,
            user_id,
            &expected,
            &permit,
            Err(BrowserError::Shutdown("simulated kill failure".to_owned())),
        )
        .await
        .unwrap();

        assert_eq!(
            manager.get(user_id, session.id).await.unwrap().status,
            BrowserSessionStatus::Failed
        );
        assert!(manager.capacity.clone().try_acquire_owned().is_err());
        permit.lock().await.take();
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

    #[cfg(unix)]
    #[test]
    fn private_profile_creation_rejects_symlink_components() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let root = temporary_profile("symlinks");

        let root_target = root.join("root-target");
        std::fs::create_dir_all(&root_target).unwrap();
        let root_link = root.join("root-link");
        symlink(&root_target, &root_link).unwrap();
        let root_result =
            create_private_profile_directory(&root_link, &root_link.join("301").join("1"));

        let profile_root = root.join("profile-root");
        std::fs::create_dir_all(&profile_root).unwrap();
        let outside_user = root.join("outside-user");
        std::fs::create_dir_all(&outside_user).unwrap();
        symlink(&outside_user, profile_root.join("302")).unwrap();
        let user_result =
            create_private_profile_directory(&profile_root, &profile_root.join("302").join("2"));

        let session_root = root.join("session-root");
        let user_directory = session_root.join("303");
        std::fs::create_dir_all(&user_directory).unwrap();
        let outside_session = root.join("outside-session");
        std::fs::create_dir_all(&outside_session).unwrap();
        std::fs::set_permissions(&outside_session, std::fs::Permissions::from_mode(0o755)).unwrap();
        symlink(&outside_session, user_directory.join("3")).unwrap();
        let session_result =
            create_private_profile_directory(&session_root, &user_directory.join("3"));

        let escaped_root_write = root_target.join("301").join("1").exists();
        let escaped_user_write = outside_user.join("2").exists();
        let escaped_session_write =
            outside_session.metadata().unwrap().permissions().mode() & 0o777 != 0o755;
        let _ = std::fs::remove_dir_all(&root);

        assert!(
            root_result.is_err(),
            "profile root symlinks must be rejected"
        );
        assert!(
            user_result.is_err(),
            "user directory symlinks must be rejected"
        );
        assert!(
            session_result.is_err(),
            "session directory symlinks must be rejected"
        );
        assert!(
            !escaped_root_write,
            "root symlink must not redirect profile creation"
        );
        assert!(
            !escaped_user_write,
            "user symlink must not redirect profile creation"
        );
        assert!(
            !escaped_session_write,
            "session symlink must not redirect profile creation"
        );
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
