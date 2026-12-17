//! Supabase REST client — device token lookup, heartbeat (`touch_device`)
//! and revocation through PostgREST (issue #5). Requests authenticate with
//! the service role key via the `apikey` and `Authorization` headers;
//! neither the key nor device token hashes ever appear in error messages.

use serde::{Deserialize, Serialize};

use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION};
use reqwest::{Client, RequestBuilder, Response, Url};

/// A `devices` row as returned by PostgREST for a device token hash lookup.
#[derive(Debug, Deserialize)]
pub struct DeviceRow {
    /// Telegram user id owning the device.
    pub telegram_user_id: i64,
    /// Telegram username owning the device.
    pub telegram_username: String,
}

/// PATCH payload for `touch_device`; PostgREST casts the literal `now` to
/// the type of the `last_seen_at` column.
#[derive(Serialize)]
struct LastSeenUpdate {
    last_seen_at: &'static str,
}

/// PATCH payload for `revoke_device`.
#[derive(Serialize)]
struct RevokeUpdate {
    revoked: bool,
}

/// Failure modes of the Supabase REST client. The `Display` representation
/// never includes the service key or a device token hash.
#[derive(Debug)]
pub enum SupabaseError {
    /// PostgREST answered with a non-2xx status code.
    Status(u16),
    /// Transport or decoding failure. Messages strip the request URL, whose
    /// query string carries the device token hash.
    Http(String),
}

impl std::fmt::Display for SupabaseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Status(code) => write!(f, "supabase REST request failed with status {code}"),
            Self::Http(message) => write!(f, "supabase REST request failed: {message}"),
        }
    }
}

impl std::error::Error for SupabaseError {}

/// Client for the Supabase PostgREST `devices` endpoint. Cheap to clone; it
/// lives in the shared application state.
#[derive(Clone)]
pub struct SupabaseClient {
    /// PostgREST root of the project, `<base_url>/rest/v1/`.
    rest_url: Url,
    /// Service role key; sent as `apikey` and `Authorization: Bearer`.
    service_key: String,
    /// Shared HTTP handle.
    client: Client,
}

impl SupabaseClient {
    /// Creates a client for the Supabase project at `base_url` (e.g.
    /// `https://<project>.supabase.co`) authenticating with `service_key`.
    pub fn new(base_url: &str, service_key: &str) -> Result<Self, String> {
        let rest_url = Url::parse(base_url)
            .and_then(|base| base.join("rest/v1/"))
            .map_err(|error| format!("invalid Supabase base URL: {error}"))?;
        let client = Client::builder()
            .build()
            .map_err(|error| format!("failed to build HTTP client: {error}"))?;
        Ok(Self {
            rest_url,
            service_key: service_key.to_owned(),
            client,
        })
    }

    /// Returns the first active (non-revoked) device row for the hash, or
    /// `None` when no device matches. 200 + `[]` maps to `None`; any other
    /// status maps to [`SupabaseError::Status`].
    pub async fn find_active_device(
        &self,
        device_token_hash: &str,
    ) -> Result<Option<DeviceRow>, SupabaseError> {
        let mut url = self.devices_url()?;
        url.query_pairs_mut()
            .append_pair("select", "telegram_user_id,telegram_username")
            .append_pair("device_token_hash", &format!("eq.{device_token_hash}"))
            .append_pair("revoked", "eq.false");
        let response = self.send(self.client.get(url), "device lookup").await?;
        let response = Self::check_status(response)?;
        let rows: Vec<DeviceRow> = response.json().await.map_err(|error| {
            SupabaseError::Http(format!(
                "invalid device lookup response: {}",
                error.without_url()
            ))
        })?;
        Ok(rows.into_iter().next())
    }

    /// Best-effort `PATCH .../devices` setting `last_seen_at = now` for the
    /// hash. Callers decide whether to ignore the error.
    pub async fn touch_device(&self, device_token_hash: &str) -> Result<(), SupabaseError> {
        let mut url = self.devices_url()?;
        url.query_pairs_mut()
            .append_pair("device_token_hash", &format!("eq.{device_token_hash}"));
        let update = LastSeenUpdate {
            last_seen_at: "now",
        };
        let response = self
            .send(self.client.patch(url).json(&update), "device heartbeat")
            .await?;
        Self::check_status(response)?;
        Ok(())
    }

    /// `PATCH .../devices` setting `revoked = true` for the hash; the
    /// response body is ignored.
    pub async fn revoke_device(&self, device_token_hash: &str) -> Result<(), SupabaseError> {
        let mut url = self.devices_url()?;
        url.query_pairs_mut()
            .append_pair("device_token_hash", &format!("eq.{device_token_hash}"));
        let update = RevokeUpdate { revoked: true };
        let response = self
            .send(self.client.patch(url).json(&update), "device revoke")
            .await?;
        Self::check_status(response)?;
        Ok(())
    }

    /// URL of the PostgREST `devices` endpoint.
    fn devices_url(&self) -> Result<Url, SupabaseError> {
        self.rest_url
            .join("devices")
            .map_err(|error| SupabaseError::Http(format!("invalid devices URL: {error}")))
    }

    /// Headers authenticating the request with the service role key.
    fn auth_headers(&self) -> Result<HeaderMap, SupabaseError> {
        let invalid_key =
            || SupabaseError::Http("service key is not valid HTTP header content".into());
        let mut headers = HeaderMap::with_capacity(2);
        let apikey = HeaderValue::from_str(&self.service_key).map_err(|_| invalid_key())?;
        let bearer = HeaderValue::from_str(&format!("Bearer {}", self.service_key))
            .map_err(|_| invalid_key())?;
        headers.insert("apikey", apikey);
        headers.insert(AUTHORIZATION, bearer);
        Ok(headers)
    }

    /// Sends an authenticated request, mapping transport failures to
    /// [`SupabaseError::Http`] with the URL stripped (the query string can
    /// carry the device token hash).
    async fn send(
        &self,
        builder: RequestBuilder,
        operation: &str,
    ) -> Result<Response, SupabaseError> {
        builder
            .headers(self.auth_headers()?)
            .send()
            .await
            .map_err(|error| {
                SupabaseError::Http(format!("{operation} failed: {}", error.without_url()))
            })
    }

    /// Maps non-2xx responses to [`SupabaseError::Status`].
    fn check_status(response: Response) -> Result<Response, SupabaseError> {
        let status = response.status();
        if status.is_success() {
            Ok(response)
        } else {
            Err(SupabaseError::Status(status.as_u16()))
        }
    }
}

// The stub is `pub(crate)` (items marked where the server tests need them)
// so the session-route tests can reuse one PostgREST stub implementation.
#[cfg(test)]
pub(crate) mod tests {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use super::{SupabaseClient, SupabaseError};
    use axum::extract::State;
    use axum::http::{HeaderMap, StatusCode, Uri};
    use axum::routing::get;
    use axum::{Json, Router};
    use serde_json::{json, Value};

    /// Service key the stub expects; requests with any other `apikey`
    /// header get 401 (realistic PostgREST behavior).
    pub(crate) const SERVICE_KEY: &str = "svc-test-key";
    /// Device token hash the stub recognizes as alice's active device.
    const ALICE_HASH: &str = "hash-alice";

    /// One request observed by the stub server.
    #[derive(Debug, Clone)]
    struct StubRequest {
        method: String,
        path: String,
        query: String,
        headers: HashMap<String, String>,
        body: String,
    }

    impl StubRequest {
        /// Header value by lowercase name, if it was valid UTF-8.
        fn header(&self, name: &str) -> Option<&str> {
            self.headers.get(name).map(String::as_str)
        }
    }

    /// State shared between the stub server and the test. The recognized
    /// device token hash is configurable so other modules' tests can log in
    /// with their own token; request inspection stays private to the
    /// Supabase client tests.
    #[derive(Clone)]
    pub(crate) struct StubState {
        requests: Arc<Mutex<Vec<StubRequest>>>,
        recognized_hash: String,
    }

    impl StubState {
        /// Stub recognizing `device_token_hash` as the one active device.
        fn new(device_token_hash: &str) -> Self {
            Self {
                requests: Arc::new(Mutex::new(Vec::new())),
                recognized_hash: device_token_hash.to_owned(),
            }
        }

        /// Records a request; called from inside the stub handlers.
        fn record(&self, method: &str, uri: &Uri, headers: &HeaderMap, body: &str) {
            let headers = headers
                .iter()
                .filter_map(|(name, value)| {
                    value
                        .to_str()
                        .ok()
                        .map(|value| (name.as_str().to_owned(), value.to_owned()))
                })
                .collect();
            self.requests.lock().unwrap().push(StubRequest {
                method: method.to_owned(),
                path: uri.path().to_owned(),
                query: uri.query().unwrap_or_default().to_owned(),
                headers,
                body: body.to_owned(),
            });
        }

        /// Snapshot of the requests recorded so far.
        fn requests(&self) -> Vec<StubRequest> {
            self.requests.lock().unwrap().clone()
        }
    }

    /// Spawns the stub recognizing [`ALICE_HASH`] as alice's active device.
    pub(crate) async fn spawn_stub() -> (String, StubState) {
        spawn_stub_matching(ALICE_HASH).await
    }

    /// Spawns the PostgREST stub serving `GET`/`PATCH /rest/v1/devices` on
    /// `127.0.0.1:0`, treating `device_token_hash` as the one active device
    /// hash. `GET` returns the alice row when the query filters on it, `[]`
    /// for any other hash, and 401 when the `apikey` header does not match
    /// [`SERVICE_KEY`]. `PATCH` requests are recorded and answered with 204.
    /// Returns the stub's base URL and the shared state the test can inspect.
    pub(crate) async fn spawn_stub_matching(device_token_hash: &str) -> (String, StubState) {
        let state = StubState::new(device_token_hash);
        let app = Router::new()
            .route("/rest/v1/devices", get(get_devices).patch(patch_devices))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("stub server failed");
        });
        (base_url, state)
    }

    async fn get_devices(
        State(state): State<StubState>,
        headers: HeaderMap,
        uri: Uri,
    ) -> (StatusCode, Json<Value>) {
        state.record("GET", &uri, &headers, "");
        let apikey = headers.get("apikey").and_then(|value| value.to_str().ok());
        if apikey != Some(SERVICE_KEY) {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({"message": "invalid api key"})),
            );
        }
        if uri
            .query()
            .unwrap_or_default()
            .contains(&format!("device_token_hash=eq.{}", state.recognized_hash))
        {
            (
                StatusCode::OK,
                Json(json!([{"telegram_user_id": 42, "telegram_username": "alice"}])),
            )
        } else {
            (StatusCode::OK, Json(json!([])))
        }
    }

    async fn patch_devices(
        State(state): State<StubState>,
        headers: HeaderMap,
        uri: Uri,
        body: String,
    ) -> StatusCode {
        state.record("PATCH", &uri, &headers, &body);
        StatusCode::NO_CONTENT
    }

    #[tokio::test]
    async fn unknown_hash_returns_none() {
        let (base_url, state) = spawn_stub().await;
        let client = SupabaseClient::new(&base_url, SERVICE_KEY).unwrap();
        let row = client.find_active_device("hash-unknown").await.unwrap();
        assert!(row.is_none());
        let requests = state.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "GET");
        assert_eq!(requests[0].path, "/rest/v1/devices");
        assert!(requests[0]
            .query
            .contains("device_token_hash=eq.hash-unknown"));
        assert!(requests[0].query.contains("revoked=eq.false"));
    }

    #[tokio::test]
    async fn active_device_returns_row() {
        let (base_url, state) = spawn_stub().await;
        let client = SupabaseClient::new(&base_url, SERVICE_KEY).unwrap();
        let row = client
            .find_active_device(ALICE_HASH)
            .await
            .unwrap()
            .expect("alice's active device");
        assert_eq!(row.telegram_user_id, 42);
        assert_eq!(row.telegram_username, "alice");
        let requests = state.requests();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert_eq!(request.method, "GET");
        assert_eq!(request.path, "/rest/v1/devices");
        assert_eq!(request.header("apikey"), Some(SERVICE_KEY));
        let bearer = format!("Bearer {SERVICE_KEY}");
        assert_eq!(request.header("authorization"), Some(bearer.as_str()));
        assert!(request.query.contains("select=telegram_user_id"));
        assert!(request.query.contains("device_token_hash=eq.hash-alice"));
        assert!(request.query.contains("revoked=eq.false"));
    }

    #[tokio::test]
    async fn rest_error_status_is_reported() {
        let (base_url, _state) = spawn_stub().await;
        let client = SupabaseClient::new(&base_url, "not-the-service-key").unwrap();
        let error = client.find_active_device(ALICE_HASH).await.unwrap_err();
        assert!(matches!(error, SupabaseError::Status(401)));
        // Display must not leak the service key or the token hash.
        let display = error.to_string();
        assert!(!display.contains("not-the-service-key"));
        assert!(!display.contains(ALICE_HASH));
    }

    #[tokio::test]
    async fn unreachable_base_url_is_http_error() {
        let client = SupabaseClient::new("http://127.0.0.1:1", SERVICE_KEY).unwrap();
        let error = client.find_active_device(ALICE_HASH).await.unwrap_err();
        assert!(matches!(error, SupabaseError::Http(_)));
        // Display must not leak the token hash via the request URL.
        let display = error.to_string();
        assert!(!display.contains(ALICE_HASH));
        assert!(!display.contains(SERVICE_KEY));
    }

    #[tokio::test]
    async fn touch_device_sends_patch() {
        let (base_url, state) = spawn_stub().await;
        let client = SupabaseClient::new(&base_url, SERVICE_KEY).unwrap();
        client.touch_device(ALICE_HASH).await.unwrap();
        let requests = state.requests();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert_eq!(request.method, "PATCH");
        assert_eq!(request.path, "/rest/v1/devices");
        assert!(request.query.contains("device_token_hash=eq.hash-alice"));
        assert_eq!(request.header("apikey"), Some(SERVICE_KEY));
        let body: Value = serde_json::from_str(&request.body).unwrap();
        assert_eq!(body, json!({"last_seen_at": "now"}));
    }

    #[tokio::test]
    async fn revoke_device_sends_patch() {
        let (base_url, state) = spawn_stub().await;
        let client = SupabaseClient::new(&base_url, SERVICE_KEY).unwrap();
        client.revoke_device(ALICE_HASH).await.unwrap();
        let requests = state.requests();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert_eq!(request.method, "PATCH");
        assert_eq!(request.path, "/rest/v1/devices");
        assert!(request.query.contains("device_token_hash=eq.hash-alice"));
        assert_eq!(request.header("apikey"), Some(SERVICE_KEY));
        let body: Value = serde_json::from_str(&request.body).unwrap();
        assert_eq!(body, json!({"revoked": true}));
    }
}
