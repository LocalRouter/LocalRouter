//! Calling control commands by name with JSON arguments.
//!
//! One table serves every transport: the desktop app hands `invoke` calls to
//! [`dispatch`], and the control API does the same for remote callers after
//! checking the token's grants.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::LazyLock;

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{Map, Value};

pub use lr_control::Grant;

use crate::host::AppHandle;

/// A failed command: the JSON the frontend's `invoke` promise rejects with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandError(String);

impl CommandError {
    /// An error whose payload is a plain string, like most commands return.
    pub fn message(message: impl Into<String>) -> Self {
        Self(Value::String(message.into()).to_string())
    }

    /// An error with an already-serialized JSON payload.
    pub fn from_json(json: String) -> Self {
        Self(json)
    }

    pub fn into_json(self) -> String {
        self.0
    }
}

impl std::fmt::Display for CommandError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match serde_json::from_str::<Value>(&self.0) {
            Ok(Value::String(message)) => f.write_str(&message),
            _ => f.write_str(&self.0),
        }
    }
}

impl std::error::Error for CommandError {}

/// The serialized JSON result of a command.
pub type CommandOutput = Result<String, CommandError>;
pub type CommandFuture = Pin<Box<dyn Future<Output = CommandOutput> + Send>>;

/// Arguments of one call, keyed by camelCase parameter name.
pub struct Args(Map<String, Value>);

impl Args {
    pub fn from_value(args: Value) -> Result<Self, CommandError> {
        match args {
            Value::Object(map) => Ok(Self(map)),
            Value::Null => Ok(Self(Map::new())),
            _ => Err(CommandError::message(
                "command arguments must be a JSON object",
            )),
        }
    }

    /// Remove and deserialize one argument. An absent one deserializes from
    /// `null`, which makes `Option` parameters optional.
    pub fn take<T: DeserializeOwned>(
        &mut self,
        command: &str,
        key: &str,
    ) -> Result<T, CommandError> {
        let (value, present) = match self.0.remove(key) {
            Some(value) => (value, true),
            None => (Value::Null, false),
        };
        serde_json::from_value(value).map_err(|e| {
            CommandError::message(if present {
                format!("invalid args `{key}` for command `{command}`: {e}")
            } else {
                format!("command {command} missing required key {key}")
            })
        })
    }
}

pub(crate) fn respond_value<T: Serialize>(value: T) -> CommandOutput {
    serde_json::to_string(&value)
        .map_err(|e| CommandError::message(format!("Failed to serialize the result: {e}")))
}

pub(crate) fn respond_result<T: Serialize, E: Serialize>(result: Result<T, E>) -> CommandOutput {
    match result {
        Ok(value) => respond_value(value),
        Err(error) => Err(match serde_json::to_string(&error) {
            Ok(json) => CommandError::from_json(json),
            Err(e) => CommandError::message(format!("Failed to serialize the error: {e}")),
        }),
    }
}

/// Run a synchronous command off the async workers.
pub(crate) fn blocking(run: impl FnOnce() -> CommandOutput + Send + 'static) -> CommandFuture {
    Box::pin(async move { joined(tokio::task::spawn_blocking(run).await) })
}

fn joined(result: Result<CommandOutput, tokio::task::JoinError>) -> CommandOutput {
    result.unwrap_or_else(|e| {
        Err(CommandError::message(if e.is_panic() {
            "The command failed unexpectedly"
        } else {
            "The server stopped before the command finished"
        }))
    })
}

/// One entry of the command table.
pub struct CommandSpec {
    pub name: &'static str,
    /// What a remote caller must hold: all of these.
    pub grants: &'static [Grant],
    pub run: fn(AppHandle, Args) -> CommandFuture,
}

static BY_NAME: LazyLock<HashMap<&'static str, &'static CommandSpec>> = LazyLock::new(|| {
    crate::commands::TABLE
        .iter()
        .map(|spec| (spec.name, spec))
        .collect()
});

/// The specification of a command, or `None` for a name the core lacks.
pub fn find(name: &str) -> Option<&'static CommandSpec> {
    BY_NAME.get(name).copied()
}

/// Every command, in table order.
pub fn all() -> &'static [CommandSpec] {
    crate::commands::TABLE
}

/// Run a command on the core's runtime. Stopping the core fails calls in
/// flight instead of leaving them pending.
pub async fn dispatch(app: &AppHandle, name: &str, args: Value) -> CommandOutput {
    let spec =
        find(name).ok_or_else(|| CommandError::message(format!("Command {name} not found")))?;
    let args = Args::from_value(args)?;
    joined(app.runtime().spawn((spec.run)(app.clone(), args)).await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::State;
    use lr_core_macros::command;
    use serde_json::json;

    #[command]
    async fn sample_async(
        client_id: String,
        limit: Option<u32>,
        counter: State<'_, u64>,
        app: AppHandle,
    ) -> Result<Value, String> {
        assert!(app.try_state::<u64>().is_some());
        if client_id == "bad" {
            return Err("no such client".into());
        }
        Ok(json!({ "id": client_id, "limit": limit, "counter": *counter }))
    }

    #[command]
    fn sample_sync(value: i32) -> i32 {
        value + 1
    }

    #[command]
    fn sample_unit() {}

    fn app() -> AppHandle {
        AppHandle::new(tokio::runtime::Handle::current())
    }

    fn args(value: Value) -> Args {
        Args::from_value(value).unwrap()
    }

    #[tokio::test]
    async fn arguments_and_state_are_injected() {
        let app = app();
        app.manage(5u64);
        let run = |v| __dispatch_sample_async(app.clone(), args(v));
        assert_eq!(
            run(json!({"clientId": "a", "limit": 3})).await.unwrap(),
            r#"{"id":"a","limit":3,"counter":5}"#
        );
        assert_eq!(
            run(json!({"clientId": "a"})).await.unwrap(),
            r#"{"id":"a","limit":null,"counter":5}"#
        );
        assert_eq!(
            run(json!({"clientId": "bad"})).await.unwrap_err(),
            CommandError::message("no such client")
        );
    }

    #[tokio::test]
    async fn bad_arguments_and_missing_state_are_reported() {
        let app = app();
        let error = __dispatch_sample_async(app.clone(), args(json!({})))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("missing required key clientId"));
        let error = __dispatch_sample_async(app.clone(), args(json!({"clientId": 1})))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("invalid args `clientId`"));
        let error = __dispatch_sample_async(app, args(json!({"clientId": "a"})))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("not available"));
    }

    #[tokio::test]
    async fn sync_and_unit_commands_run() {
        assert_eq!(
            __dispatch_sample_sync(app(), args(json!({"value": 1})))
                .await
                .unwrap(),
            "2"
        );
        assert_eq!(
            __dispatch_sample_unit(app(), args(Value::Null))
                .await
                .unwrap(),
            "null"
        );
    }

    #[tokio::test]
    async fn unknown_commands_fail() {
        let error = dispatch(&app(), "nope", Value::Null).await.unwrap_err();
        assert_eq!(error.to_string(), "Command nope not found");
    }

    #[test]
    fn command_names_are_unique() {
        assert_eq!(BY_NAME.len(), all().len());
    }
}
