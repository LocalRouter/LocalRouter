//! One password manager as an MCP server.

use std::any::Any;
use std::sync::{Arc, Weak};

use async_trait::async_trait;
use lr_config::{Client, ConfigManager, LlmMode, McpMode, McpPermissions, PermissionState};
use lr_mcp::gateway::access_control::FirewallCheckResult;
use lr_mcp::gateway::virtual_server::*;
use lr_mcp::protocol::McpTool;
use lr_passwords::{Connection, Requester, State, Writes, PASSWORD_LENGTH, PASSWORD_LENGTHS};
use lr_secret_scanner::KnownSecrets;
use lr_server::state::AppState;
use serde::Serialize;
use serde_json::{json, Value};

use super::answer::{Redactor, References};

const STATUS: &str = "status";
const SEARCH: &str = "search";
const GET_ITEM: &str = "get_item";
const GET_TOTP: &str = "get_totp";
const CREATE_ITEM: &str = "create_item";
const UPDATE_ITEM: &str = "update_item";

/// A tool, whatever the name of the password manager.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct Tool {
    /// Part of settings.
    pub name: &'static str,
    pub description: &'static str,
    /// Answers with secrets: with "Ask" for the password manager, it asks.
    pub reveals: bool,
    /// What the password manager has to be able to do. A tool that writes
    /// asks each time, whatever its permission.
    pub writes: Writes,
}

const fn tool(
    name: &'static str,
    reveals: bool,
    writes: Writes,
    description: &'static str,
) -> Tool {
    Tool {
        name,
        description,
        reveals,
        writes,
    }
}

pub(crate) const TOOLS: [Tool; 6] = [
    tool(
        STATUS,
        false,
        Writes::Nothing,
        "Whether it is locked, and which account it is",
    ),
    tool(
        SEARCH,
        false,
        Writes::Nothing,
        "Find items by name, user name, address or folder",
    ),
    tool(
        GET_ITEM,
        true,
        Writes::Nothing,
        "Read an item. Its secrets come as references",
    ),
    tool(
        GET_TOTP,
        true,
        Writes::Nothing,
        "The current one-time code of an item, as a reference",
    ),
    tool(
        CREATE_ITEM,
        true,
        Writes::NewItems,
        "Add a login or a note. You are asked each time",
    ),
    tool(
        UPDATE_ITEM,
        true,
        Writes::Everything,
        "Change an item. You are asked each time",
    ),
];

/// The tools of a kind of password manager.
pub(crate) fn tools(kind: &str) -> Vec<Tool> {
    let writes = lr_passwords::kind(kind).map_or(Writes::Nothing, |kind| kind.writes);
    let tools = TOOLS.into_iter();
    tools.filter(|tool| tool.writes <= writes).collect()
}

const FOUND: usize = 25;
const MOST_FOUND: usize = 200;

pub(crate) fn reveals(tool: &str) -> bool {
    let mut tools = TOOLS.iter();
    tools
        .find(|known| known.name == tool)
        .is_none_or(|tool| tool.reveals)
}

pub(super) struct PasswordServer {
    pub(super) id: String,
    name: String,
    /// `<slug>__`
    prefix: String,
    tools: Vec<Tool>,
    pub(super) connection: Arc<Connection>,
    config: ConfigManager,
    pub(super) redactor: Redactor,
    pub(super) state: Weak<AppState>,
}

#[derive(Clone)]
struct Session {
    client_id: String,
    permissions: McpPermissions,
}

impl VirtualSessionState for Session {
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
    fn clone_box(&self) -> Box<dyn VirtualSessionState> {
        Box::new(self.clone())
    }
}

impl PasswordServer {
    pub fn new(
        connection: Arc<Connection>,
        config: ConfigManager,
        known: Arc<KnownSecrets>,
        references: Arc<References>,
        state: Weak<AppState>,
    ) -> Self {
        let settings = connection.config();
        Self {
            prefix: format!("{}__", settings.slug()),
            tools: tools(&settings.kind),
            id: settings.id,
            name: settings.name,
            connection,
            config,
            redactor: Redactor { known, references },
            state,
        }
    }

    fn tool(&self, name: &str) -> Option<&Tool> {
        self.tools.iter().find(|tool| tool.name == name)
    }

    fn writes(&self, tool: &str) -> bool {
        self.tool(tool)
            .is_some_and(|tool| tool.writes > Writes::Nothing)
    }

    fn permission(&self, state: &dyn VirtualSessionState, tool: &str) -> PermissionState {
        let Some(tool) = self.tool(tool) else {
            return PermissionState::Off;
        };
        state
            .as_any()
            .downcast_ref::<Session>()
            .map_or(PermissionState::Off, |session| {
                let permissions = &session.permissions;
                permissions.resolve_password_tool(&self.id, tool.name, tool.reveals)
            })
    }

    fn allowed(&self, state: &dyn VirtualSessionState) -> Vec<&'static str> {
        let names = self.tools.iter().map(|tool| tool.name);
        names
            .filter(|name| self.permission(state, name).is_enabled())
            .collect()
    }

    fn definition(&self, tool: &str, client_id: &str) -> McpTool {
        let name = &self.name;
        let item = json!({"type": "string", "description": "The id of the item, from search"});
        let (description, properties, required) = match tool {
            STATUS => (
                format!("Whether the password manager {name} is locked, and which account it is. Does not unlock it."),
                json!({}),
                json!([]),
            ),
            SEARCH => (
                format!("Find items in the password manager {name} by name, user name, web address or folder. Answers with their ids, without secrets. If the vault is locked, the user is asked to unlock it."),
                json!({
                    "query": {"type": "string", "description": "Words that all have to match. Leave it out to list everything"},
                    "limit": {"type": "integer", "minimum": 1, "maximum": MOST_FOUND, "description": format!("How many to answer with; {FOUND} if left out")},
                }),
                json!([]),
            ),
            GET_ITEM => (
                format!("Read one item of the password manager {name}. {}", self.use_of_references(client_id)),
                json!({ "id": item }),
                json!(["id"]),
            ),
            CREATE_ITEM => (
                format!("Add a login or a note to the password manager {name}. The user is asked each time. Leave out the password of a login to have a random one made, which is best: nobody gets to see it, and the answer has a reference to it for where it is needed."),
                writable(json!({
                    "kind": {"type": "string", "enum": ["login", "note"]},
                    "name": {"type": "string", "description": "What to call it"},
                })),
                json!(["kind", "name"]),
            ),
            UPDATE_ITEM => (
                format!("Change an item of the password manager {name}. The user is asked each time. What is left out stays as it is."),
                writable(json!({
                    "id": item,
                    "name": {"type": "string", "description": "A new name"},
                    "generate_password": {"type": "boolean", "description": "Make a new random password"},
                })),
                json!(["id"]),
            ),
            _ => (
                format!("The current one-time code (TOTP) of an item of the password manager {name}, as a reference, and for how many seconds it is valid."),
                json!({ "id": item }),
                json!(["id"]),
            ),
        };
        McpTool {
            name: format!("{}{tool}", self.prefix),
            description: Some(description),
            input_schema: json!({
                "type": "object",
                "properties": properties,
                "required": required,
            }),
        }
    }

    /// How a model uses a reference. It depends on what of a client goes
    /// through LocalRouter.
    fn use_of_references(&self, client_id: &str) -> String {
        let config = self.config.get();
        let client = config.clients.iter().find(|client| client.id == client_id);
        let only_mcp = client.is_some_and(|client| {
            client.llm_mode == LlmMode::Off && client.mcp_mode == McpMode::Gateway
        });
        if only_mcp {
            "Passwords and other secrets come as references like <localrouter-redacted id='…' …/>. Copy one unchanged, with everything between < and >, into the arguments of an MCP tool, and the tool gets the real value. In files and commands a reference stays what it is.".into()
        } else {
            "Passwords and other secrets come as references like <localrouter-redacted id='…' …/>. To use one, copy it unchanged, with everything between < and >, to where the value belongs, such as a file, a command or the arguments of a tool: the real value is put in its place. The value itself cannot be shown to you.".into()
        }
    }

    async fn call(
        &self,
        tool: &str,
        arguments: &Value,
        requester: Requester,
    ) -> Result<Value, String> {
        let text = |key: &str| arguments[key].as_str().map(str::trim).unwrap_or_default();
        let id = || match text("id") {
            "" => Err("\"id\" is missing: take it from the answer of search".to_string()),
            id => Ok(id),
        };
        let connection = &self.connection;
        let client = requester.client_id.clone();
        match tool {
            STATUS => {
                let status = connection.status().await;
                let mut answer = json!({
                    "state": status.state,
                    "account": status.account.name,
                    "server": status.account.server,
                });
                if let Some(problem) = status.problem {
                    answer["problem"] = json!(problem);
                }
                let hint = match status.state {
                    State::Locked => "The user is asked to unlock it when an item is needed",
                    State::SignedOut => "The user has to sign in, in LocalRouter under Password managers",
                    State::NotInstalled => "The user has to install its program; LocalRouter says how under Password managers",
                    State::Unlocked | State::Failed => return Ok(answer),
                };
                answer["hint"] = json!(hint);
                Ok(answer)
            }
            SEARCH => {
                let limit = arguments["limit"].as_u64().map_or(FOUND, |limit| {
                    usize::try_from(limit)
                        .unwrap_or(MOST_FOUND)
                        .clamp(1, MOST_FOUND)
                });
                let found = connection
                    .search(&requester, text("query"), limit)
                    .await
                    .map_err(|e| self.explain(e))?;
                let mut answer = json!({ "items": found.items, "found": found.total });
                if found.total > found.items.len() {
                    answer["hint"] = json!("There are more. Use other words or a higher limit");
                }
                Ok(answer)
            }
            GET_ITEM => {
                let item = connection
                    .item(&requester, id()?)
                    .await
                    .map_err(|e| self.explain(e))?;
                self.redactor.item(&client, &self.id, &item).await
            }
            GET_TOTP => {
                let id = id()?;
                let (code, valid_for) = connection
                    .totp(&requester, id)
                    .await
                    .map_err(|e| self.explain(e))?;
                let code = self.redactor.code(&client, &self.id, id, code).await?;
                Ok(json!({ "code": code, "valid_for_seconds": valid_for }))
            }
            CREATE_ITEM => self.create(arguments, requester).await,
            UPDATE_ITEM => self.update(id()?, arguments, requester).await,
            _ => Err("There is no such tool".into()),
        }
    }

    pub(super) fn explain(&self, error: lr_passwords::Error) -> String {
        use lr_passwords::Error;
        match error {
            Error::SignedOut => format!("Nobody is signed in to {}. The user can sign in in LocalRouter, under Password managers", self.name),
            Error::NotInstalled(what) => format!("{what} is not installed. LocalRouter says how to install it, under Password managers"),
            error => error.to_string(),
        }
    }
}

/// What both tools that write take, and `more`.
fn writable(mut more: Value) -> Value {
    let (shortest, longest) = (PASSWORD_LENGTHS.start(), PASSWORD_LENGTHS.end());
    let both = json!({
        "username": {"type": "string"},
        "url": {"type": "string", "description": "The web address of a login"},
        "password": {"type": "string", "description": "For a password that exists already: a reference to it, or the password itself"},
        "length": {"type": "integer", "minimum": shortest, "maximum": longest, "description": format!("Of a random password; {PASSWORD_LENGTH} if left out")},
        "symbols": {"type": "boolean", "description": "Whether a random password has symbols besides letters and digits; true if left out"},
        "notes": {"type": "string", "description": "Secret text, such as a key. In place of the notes there are"},
        "file": {"type": "string", "description": "Instead of notes, the full path of a file on the user's machine, such as a key file. Its content becomes the notes without being shown to you"},
    });
    if let (Some(more), Value::Object(both)) = (more.as_object_mut(), both) {
        more.extend(both);
    }
    more
}

#[async_trait]
impl VirtualMcpServer for PasswordServer {
    fn id(&self) -> &str {
        &self.id
    }

    fn display_name(&self) -> &str {
        &self.name
    }

    fn owns_tool(&self, tool_name: &str) -> bool {
        // Names nobody has are answered here as well: another server of that
        // name must not get what was meant for this one.
        tool_name.starts_with(&self.prefix)
    }

    fn is_enabled(&self, client: &Client) -> bool {
        let state = self.create_session_state(client);
        !self.allowed(state.as_ref()).is_empty()
    }

    fn list_tools(&self, state: &dyn VirtualSessionState) -> Vec<McpTool> {
        let Some(session) = state.as_any().downcast_ref::<Session>() else {
            return Vec::new();
        };
        let tools = self.allowed(state).into_iter();
        tools
            .map(|tool| self.definition(tool, &session.client_id))
            .collect()
    }

    fn check_permissions(
        &self,
        state: &dyn VirtualSessionState,
        tool_name: &str,
        _arguments: Option<&Value>,
        session_approved: bool,
        session_denied: bool,
    ) -> VirtualFirewallResult {
        let tool = tool_name.strip_prefix(&self.prefix).unwrap_or(tool_name);
        let writes = self.writes(tool);
        VirtualFirewallResult::Standard(match self.permission(state, tool) {
            PermissionState::Off => FirewallCheckResult::Deny,
            // It asks itself, once it is known what exactly changes.
            _ if writes => FirewallCheckResult::Allow,
            PermissionState::Allow => FirewallCheckResult::Allow,
            PermissionState::Ask if session_denied => FirewallCheckResult::Deny,
            PermissionState::Ask if session_approved => FirewallCheckResult::Allow,
            PermissionState::Ask => FirewallCheckResult::Ask,
        })
    }

    async fn name_what_is_asked(&self, arguments: &mut Value) {
        let id = arguments["id"].as_str().unwrap_or_default().trim();
        let name = match self.connection.find_name(id).await {
            Some(name) => name,
            None if self.connection.is_unlocked() => "There is none with this id".into(),
            None => "Not known while the vault is locked".into(),
        };
        // Only the vault says what it is called, and nothing else the client
        // wrote is shown as if it did.
        *arguments = json!({ "id": id, "item": name });
    }

    fn check_references(&self, tool_name: &str, sent: &Value) -> Result<(), String> {
        let tool = tool_name.strip_prefix(&self.prefix).unwrap_or(tool_name);
        if self.writes(tool) {
            super::write::check_references(sent)?;
        }
        Ok(())
    }

    fn hide_from_monitor(&self, tool_name: &str, arguments: &mut Value) {
        let tool = tool_name.strip_prefix(&self.prefix).unwrap_or(tool_name);
        if !self.writes(tool) {
            return;
        }
        for key in super::write::SECRETS {
            let secret = arguments.get_mut(key).filter(|value| !value.is_null());
            if let Some(secret) = secret {
                *secret = json!("(not shown)");
            }
        }
    }

    async fn handle_tool_call(
        &self,
        state: Box<dyn VirtualSessionState>,
        tool_name: &str,
        arguments: Value,
        client_id: &str,
        client_name: &str,
    ) -> VirtualToolCallResult {
        let tool = tool_name.strip_prefix(&self.prefix).unwrap_or(tool_name);
        // "Try it out" gets here without a check of its permissions.
        let same_client = state
            .as_any()
            .downcast_ref::<Session>()
            .is_some_and(|session| session.client_id == client_id);
        if !same_client || !self.permission(state.as_ref(), tool).is_enabled() {
            return VirtualToolCallResult::ToolError(format!(
                "This client may not use this tool of {}",
                self.name
            ));
        }
        let requester = Requester {
            client_id: client_id.into(),
            client_name: client_name.into(),
            tool: tool_name.into(),
        };
        match self.call(tool, &arguments, requester).await {
            Ok(answer) => VirtualToolCallResult::Success(json!({
                "content": [{
                    "type": "text",
                    "text": serde_json::to_string_pretty(&answer).unwrap_or_default(),
                }],
            })),
            Err(error) => VirtualToolCallResult::ToolError(error),
        }
    }

    fn build_instructions(&self, state: &dyn VirtualSessionState) -> Option<VirtualInstructions> {
        let session = state.as_any().downcast_ref::<Session>()?;
        let allowed = self.allowed(state);
        if allowed.is_empty() {
            return None;
        }
        let mut content = format!("The user's password manager {}.\n", self.name);
        if allowed.contains(&GET_ITEM) {
            content.push_str(&self.use_of_references(&session.client_id));
            content.push('\n');
        }
        Some(VirtualInstructions {
            section_title: self.prefix.trim_end_matches('_').to_string(),
            content,
            tool_names: Vec::new(), // populated by gateway
            priority: 35,
        })
    }

    fn create_session_state(&self, client: &Client) -> Box<dyn VirtualSessionState> {
        Box::new(Session {
            client_id: client.id.clone(),
            permissions: client.mcp_permissions.clone(),
        })
    }

    fn update_session_state(&self, state: &mut dyn VirtualSessionState, client: &Client) {
        if let Some(session) = state.as_any_mut().downcast_mut::<Session>() {
            session.permissions = client.mcp_permissions.clone();
        }
    }

    fn all_tool_names(&self) -> Vec<String> {
        let names = self.tools.iter().map(|tool| tool.name);
        names.map(|name| format!("{}{name}", self.prefix)).collect()
    }

    fn is_tool_indexable(&self, _tool_name: &str) -> bool {
        // An answer has to stay whole for its references to work.
        false
    }
}
