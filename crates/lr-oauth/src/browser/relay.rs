//! Handing in a sign-in's callback from another machine.
//!
//! Sign-ins end with a redirect to a loopback address, which is the user's
//! machine. When LocalRouter runs elsewhere, its UI passes the address on.

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::LazyLock;
use std::time::Duration;

use lr_types::{AppError, AppResult};
use parking_lot::Mutex;
use reqwest::Url;

/// Ports on which a sign-in waits for its callback. Counted: a new server
/// can take a port just before the end of the previous one is noticed.
static WAITING: LazyLock<Mutex<HashMap<u16, usize>>> = LazyLock::new(Default::default);

/// Marks a port as waiting for as long as it exists.
pub(super) struct Waiting(u16);

impl Waiting {
    pub(super) fn on(port: u16) -> Self {
        *WAITING.lock().entry(port).or_default() += 1;
        Self(port)
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        let mut waiting = WAITING.lock();
        if let Some(count) = waiting.get_mut(&self.0) {
            *count -= 1;
            if *count == 0 {
                waiting.remove(&self.0);
            }
        }
    }
}

/// The page to show the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallbackAnswer {
    pub status: u16,
    pub html: String,
}

/// Port and path of a loopback URL a sign-in redirects to.
pub fn loopback_callback(url: &str) -> Option<(u16, String)> {
    let url = Url::parse(url.trim()).ok()?;
    let host = url.host_str()?;
    if url.scheme() != "http" || !["localhost", "127.0.0.1", "[::1]"].contains(&host) {
        return None;
    }
    let mut path = url.path().to_string();
    if let Some(query) = url.query() {
        path = format!("{path}?{query}");
    }
    Some((url.port_or_known_default()?, path))
}

/// Pass the address a browser was sent to on to the sign-in waiting for it.
/// Reaches nothing else on this machine.
pub async fn relay_callback(callback_url: &str) -> AppResult<CallbackAnswer> {
    let refuse = |message: &str| AppError::OAuthBrowser(message.to_string());
    let (port, path) = loopback_callback(callback_url).ok_or_else(|| {
        refuse("This is not the address a sign-in ends at. It starts with http://localhost")
    })?;
    if !path.contains("state=") {
        return Err(refuse("The address is incomplete. Copy all of it"));
    }
    if !WAITING.lock().contains_key(&port) {
        return Err(refuse("No sign-in is waiting for this. Start it again"));
    }
    let failed = |e: reqwest::Error| refuse(&format!("The sign-in could not continue: {e}"));
    let response = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(failed)?
        .get(format!("http://{}:{port}{path}", Ipv4Addr::LOCALHOST))
        .send()
        .await
        .map_err(failed)?;
    Ok(CallbackAnswer {
        status: response.status().as_u16(),
        html: response.text().await.map_err(failed)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::{CallbackServerManager, FlowId};

    #[test]
    fn only_loopback_addresses_are_callbacks() {
        assert_eq!(
            loopback_callback("http://localhost:1455/auth/callback?code=a%20b&state=s"),
            Some((1455, "/auth/callback?code=a%20b&state=s".into()))
        );
        for other in [
            "https://localhost:1/callback",
            "http://example.com:1455/callback",
            "http://localhost.example.com/callback",
            "code",
        ] {
            assert_eq!(loopback_callback(other), None, "{other}");
        }
    }

    #[tokio::test]
    async fn a_callback_reaches_the_waiting_sign_in_and_nothing_else() {
        let other = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let unrelated = other.local_addr().unwrap().port();
        let elsewhere = format!("http://localhost:{unrelated}/callback?code=c&state=s");
        assert!(relay_callback(&elsewhere).await.is_err());

        let port = {
            let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            free.local_addr().unwrap().port()
        };
        let manager = CallbackServerManager::new();
        let flow = FlowId::new();
        let result = manager
            .register_listener(flow, port, "expected".into())
            .await
            .unwrap();
        let url = format!("http://localhost:{port}/callback?code=c%2F1&state=");
        assert_eq!(
            relay_callback(&format!("{url}wrong")).await.unwrap().status,
            400
        );
        let answer = relay_callback(&format!("{url}expected")).await.unwrap();
        assert_eq!(answer.status, 200);
        assert_eq!(result.await.unwrap().unwrap().code, "c/1");

        manager.cancel_flow(flow, port);
        for _ in 0..100 {
            if !WAITING.lock().contains_key(&port) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(relay_callback(&format!("{url}expected")).await.is_err());
    }
}
