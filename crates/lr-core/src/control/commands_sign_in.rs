//! Completing a browser sign-in from a UI on another machine.

use lr_core_macros::command;
use serde::Serialize;

/// The page for the user's browser.
#[derive(Debug, Serialize)]
pub struct OAuthCallbackAnswer {
    pub status: u16,
    pub html: String,
}

/// Hand in the address a sign-in sent the user's browser to
/// (`http://localhost:<port>/callback?code=…&state=…`), which leads to the
/// user's machine and not to this one.
#[command]
pub async fn oauth_relay_callback(callback_url: String) -> Result<OAuthCallbackAnswer, String> {
    let answer = lr_oauth::browser::relay_callback(&callback_url)
        .await
        .map_err(|e| e.to_string())?;
    Ok(OAuthCallbackAnswer {
        status: answer.status,
        html: answer.html,
    })
}
