//! Using usage-limit resets with the logins LocalRouter can use: ChatGPT
//! (LocalRouter's own login, or Codex's when "Use Claude Code and Codex
//! logins" is on) and Claude (Claude Code's login, under the same setting).

use std::sync::{Arc, Weak};

use lr_usage::fetch;
use lr_usage::{AccountRef, RedeemOutcome, ResetExecutor, ResetOffer, UsageTracker};

use crate::control::usage_poller::UsagePoller;

/// The app's [`ResetExecutor`].
pub struct AppResetExecutor {
    tracker: Weak<UsageTracker>,
    poller: Weak<UsagePoller>,
    client: reqwest::Client,
}

impl AppResetExecutor {
    pub fn new(tracker: &Arc<UsageTracker>, poller: &Arc<UsagePoller>) -> Arc<Self> {
        Arc::new(Self {
            tracker: Arc::downgrade(tracker),
            poller: Arc::downgrade(poller),
            client: fetch::client(),
        })
    }

    fn cli_logins_allowed(&self) -> bool {
        self.tracker
            .upgrade()
            .is_some_and(|t| t.config().read_cli_logins)
    }

    /// An access token (and its ChatGPT account id) for the ChatGPT
    /// account `account`: LocalRouter's login first, then Codex's.
    async fn chatgpt_token(&self, account: &AccountRef) -> Option<(String, Option<String>)> {
        let matches = |token: &str, fallback_id: Option<&str>| {
            let id = lr_usage::classify::chatgpt_account_from_jwt(token)
                .or_else(|| fallback_id.map(str::to_string));
            let candidate = AccountRef::chatgpt(id.as_deref());
            let ok = account.login.is_none() || candidate.login == account.login;
            ok.then_some(id)
        };
        if let Some(source) = lr_providers::oauth::token_source("openai-codex") {
            if let Ok(token) = source.access_token().await {
                if let Some(id) = matches(&token, None) {
                    return Some((token, id));
                }
            }
        }
        if self.cli_logins_allowed() {
            let login = tokio::task::spawn_blocking(lr_usage::cli_logins::read_codex_login)
                .await
                .ok()
                .flatten()?;
            if let Some(id) = matches(&login.access_token, login.account_id.as_deref()) {
                return Some((login.access_token, id));
            }
        }
        None
    }

    async fn redeem_chatgpt(
        &self,
        account: &AccountRef,
        offer: Option<&ResetOffer>,
        request_id: &str,
    ) -> RedeemOutcome {
        let Some((token, account_id)) = self.chatgpt_token(account).await else {
            return RedeemOutcome::Failed(
                "No ChatGPT login for this account: sign in to ChatGPT Plus/Pro in LocalRouter, \
                 or turn on \"Use Claude Code and Codex logins\" in Settings → Usage"
                    .to_string(),
            );
        };
        fetch::redeem_codex_reset(
            &self.client,
            &token,
            account_id.as_deref(),
            offer.map(|o| o.id.as_str()),
            request_id,
        )
        .await
    }

    async fn redeem_claude(&self, offer: Option<&ResetOffer>, request_id: &str) -> RedeemOutcome {
        if !self.cli_logins_allowed() {
            return RedeemOutcome::Failed(
                "Claude resets use Claude Code's login: turn on \"Use Claude Code and Codex \
                 logins\" in Settings → Usage"
                    .to_string(),
            );
        }
        let login = tokio::task::spawn_blocking(lr_usage::cli_logins::read_claude_code_login)
            .await
            .ok()
            .flatten();
        let Some(login) = login.filter(|l| !l.is_expired(chrono::Utc::now().timestamp_millis()))
        else {
            return RedeemOutcome::Failed(
                "No current Claude Code login: run Claude Code to refresh it".to_string(),
            );
        };
        let organization =
            match fetch::fetch_claude_organization(&self.client, &login.access_token).await {
                Ok(org) => org,
                Err(e) => return RedeemOutcome::Failed(format!("Claude organization: {e}")),
            };
        let offer_id = offer
            .map(|o| o.id.as_str())
            .unwrap_or(lr_usage::bodies::CLAUDE_SESSION_RESET_ID);
        fetch::redeem_claude_reset(
            &self.client,
            &login.access_token,
            &organization,
            offer_id,
            request_id,
        )
        .await
    }
}

#[async_trait::async_trait]
impl ResetExecutor for AppResetExecutor {
    async fn redeem(
        &self,
        account: &AccountRef,
        offer: Option<&ResetOffer>,
        request_id: &str,
    ) -> RedeemOutcome {
        match account.provider.as_str() {
            "openai" => self.redeem_chatgpt(account, offer, request_id).await,
            "anthropic" => self.redeem_claude(offer, request_id).await,
            other => RedeemOutcome::Failed(format!("{other} has no usage-limit resets")),
        }
    }

    fn after_redeem(&self, _account: &AccountRef) {
        if let Some(poller) = self.poller.upgrade() {
            poller.refresh_now();
        }
    }
}
