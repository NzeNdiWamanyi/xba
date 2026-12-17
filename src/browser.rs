//! Browser session lifecycle and control through isolated managed Chromium
//! processes (PRD sections 5 and 6).

use std::path::Path;
use std::time::Duration;

use chromiumoxide::browser::{Browser, BrowserConfig};
use chromiumoxide::Handler;
use futures::StreamExt;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::timeout;

const BROWSER_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);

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
        let config_builder = config_builder.no_sandbox();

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
            None => Err(BrowserError::Handler(
                "Chromium CDP handler ended without a result".to_owned(),
            )),
        }
    }

    async fn kill_browser(&mut self) -> Result<(), BrowserError> {
        match self.browser.kill().await {
            Some(Ok(())) | None => Ok(()),
            Some(Err(error)) => Err(BrowserError::Shutdown(error.to_string())),
        }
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
    use std::path::PathBuf;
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
        let profile = temporary_profile("timeout");
        let mut runtime = BrowserRuntime::launch(&profile).await.unwrap();

        runtime.close_with_timeout(Duration::ZERO).await.unwrap();
        assert!(runtime.browser.try_wait().unwrap().is_some());

        let _ = std::fs::remove_dir_all(profile);
    }
}
