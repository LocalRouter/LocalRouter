//! Mixed tool executions that wait for their clients' tool results.
//!
//! A client can have several conversations at once, each stopped at a mixed
//! tool call of its own.

use std::time::Duration;

use dashmap::mapref::entry::Entry;
use dashmap::DashMap;

use lr_providers::{ChatMessage, CompletionRequest};

use crate::session::{
    compute_message_hash, compute_message_hashes, score_session_match, PendingMixedExecution,
};

/// Executions kept per client; the oldest goes first.
const MAX_PENDING_PER_CLIENT: usize = 64;

/// The waiting executions by client id, oldest first. Dropping an execution
/// stops its gateway calls that still run.
#[derive(Default)]
pub struct PendingExecutions {
    by_client: DashMap<String, Vec<PendingMixedExecution>>,
}

impl PendingExecutions {
    /// Add an execution. It replaces an earlier one of the same session: that
    /// conversation went on without answering it. Two that stopped at the same
    /// request both stay: clients also start several agents with one prompt.
    pub(crate) fn insert(&self, client_id: &str, pending: PendingMixedExecution) {
        let mut waiting = self.by_client.entry(client_id.to_string()).or_default();
        let before = waiting.len();
        waiting.retain(|other| {
            other.session_id != pending.session_id
                || other.client_message_hashes == pending.client_message_hashes
        });
        if waiting.len() < before {
            tracing::warn!(
                "MCP via LLM: a new mixed tool call replaces the unanswered one of the same conversation of client {}",
                short_id(client_id)
            );
        }
        if waiting.len() >= MAX_PENDING_PER_CLIENT {
            tracing::warn!(
                "MCP via LLM: client {} has {} unanswered mixed tool calls, dropping the oldest",
                short_id(client_id),
                waiting.len()
            );
            waiting.remove(0);
        }
        waiting.push(pending);
    }

    /// Remove and return the execution whose client calls `request` answers,
    /// with the answers.
    ///
    /// Some providers use the same call ids again and again. A request that
    /// answers a like-named call of another conversation matches none, and
    /// when more than one matches, the one of `session_id` is preferred, then
    /// the one with the most calls answered, then the one whose conversation
    /// the request continues, then the newest.
    pub(crate) fn take_answered(
        &self,
        client_id: &str,
        request: &CompletionRequest,
        session_id: Option<&str>,
    ) -> Option<(PendingMixedExecution, Vec<ChatMessage>)> {
        // Matched and removed under one lock, so an execution is resumed once.
        let Entry::Occupied(mut entry) = self.by_client.entry(client_id.to_string()) else {
            return None;
        };
        let mut answered: Vec<(usize, Vec<ChatMessage>)> = entry
            .get()
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                session_id == Some(p.session_id.as_str()) || may_answer(&request.messages, p)
            })
            .map(|(i, p)| {
                (
                    i,
                    client_tool_results(&request.messages, &p.client_tool_call_ids),
                )
            })
            .filter(|(_, results)| !results.is_empty())
            .collect();
        let (index, results) = if answered.len() > 1 {
            let hashes = compute_message_hashes(&request.messages);
            let rank = |(index, results): &(usize, Vec<ChatMessage>)| {
                let pending = &entry.get()[*index];
                (
                    session_id == Some(pending.session_id.as_str()),
                    results.len(),
                    score_session_match(&pending.client_message_hashes, &hashes),
                )
            };
            answered.into_iter().max_by(|a, b| {
                let ((a_session, a_answers, a_score), (b_session, b_answers, b_score)) =
                    (rank(a), rank(b));
                (a_session, a_answers)
                    .cmp(&(b_session, b_answers))
                    .then(a_score.total_cmp(&b_score))
            })?
        } else {
            answered.pop()?
        };
        let pending = entry.get_mut().remove(index);
        if entry.get().is_empty() {
            entry.remove();
        }
        Some((pending, results))
    }

    /// Drop the executions that waited `ttl` or longer.
    pub(crate) fn remove_expired(&self, ttl: Duration) {
        self.by_client.retain(|client_id, waiting| {
            waiting.retain(|pending| {
                let waited = pending.waiting_since.elapsed();
                if waited >= ttl {
                    tracing::warn!(
                        "MCP via LLM: the mixed tool call of client {} was not answered in {:.0}s, dropping its {} gateway calls",
                        short_id(client_id),
                        waited.as_secs_f64(),
                        pending.mcp_handles.len()
                    );
                }
                waited < ttl
            });
            !waiting.is_empty()
        });
    }

    #[cfg(test)]
    pub(crate) fn count(&self, client_id: &str) -> usize {
        self.by_client.get(client_id).map_or(0, |w| w.len())
    }
}

fn short_id(client_id: &str) -> &str {
    client_id.get(..8).unwrap_or(client_id)
}

fn answers(message: &ChatMessage, call_ids: &[String]) -> bool {
    message.role == "tool"
        && message
            .tool_call_id
            .as_ref()
            .is_some_and(|id| call_ids.contains(id))
}

/// Whether an assistant message is the client's copy of one of the calls.
fn repeats_call(message: &ChatMessage, call_ids: &[String]) -> bool {
    message.role == "assistant"
        && message
            .tool_calls
            .iter()
            .flatten()
            .any(|call| call_ids.contains(&call.id))
}

/// Where the client's answer to the calls `call_ids` begins: at its copy of the
/// calls, or at the first result when the client did not send them back.
///
/// The copy may be one assistant message for each call, with the results in
/// between (Responses items). An assistant message with an id already seen
/// further on is an earlier call the provider gave the same id.
fn answer_start(messages: &[ChatMessage], call_ids: &[String]) -> usize {
    let mut seen: Vec<&str> = Vec::new();
    let mut start = None;
    for (i, message) in messages.iter().enumerate().rev() {
        if repeats_call(message, call_ids) {
            let ids = message.tool_calls.iter().flatten().map(|c| c.id.as_str());
            if ids.clone().any(|id| seen.contains(&id)) {
                break;
            }
            seen.extend(ids);
            start = Some(i);
        } else if start.is_some() && !answers(message, call_ids) {
            break;
        }
    }
    start
        .or_else(|| messages.iter().position(|m| answers(m, call_ids)))
        .unwrap_or(messages.len())
}

/// Whether the results in `messages` can be for the calls of `pending`, not for
/// others with the same ids.
fn may_answer(messages: &[ChatMessage], pending: &PendingMixedExecution) -> bool {
    let call_ids = &pending.client_tool_call_ids;
    let start = answer_start(messages, call_ids);
    let answer = &messages[start..];
    // The model went on after them: they were given in an earlier turn. (The
    // last message may be the beginning of the reply the client asks for.)
    let went_on = answer
        .iter()
        .rev()
        .skip(1)
        .any(|m| m.role == "assistant" && !repeats_call(m, call_ids));
    if went_on {
        return false;
    }
    let calls = pending.full_assistant_message.tool_calls.iter().flatten();
    let copies = answer
        .iter()
        .filter_map(|m| m.tool_calls.as_ref())
        .flatten();
    let pairs: Vec<_> = copies
        .filter_map(|copy| Some((copy, calls.clone().find(|call| call.id == copy.id)?)))
        .collect();
    if pairs
        .iter()
        .any(|(copy, call)| copy.function.name != call.function.name)
    {
        return false;
    }
    // Clients may write the arguments anew, so other arguments alone do not
    // tell: the request before the call must be another one too.
    pairs
        .iter()
        .all(|(copy, call)| same_json(&copy.function.arguments, &call.function.arguments))
        || pending.client_message_hashes.last().is_none_or(|asked| {
            messages[..start]
                .iter()
                .rfind(|m| m.role != "assistant")
                .is_some_and(|m| compute_message_hash(&m.role, &m.content) == *asked)
        })
}

fn same_json(a: &str, b: &str) -> bool {
    let parse = |text| serde_json::from_str::<serde_json::Value>(text);
    a == b || matches!((parse(a), parse(b)), (Ok(a), Ok(b)) if a == b)
}

/// The tool messages that answer the calls `call_ids`.
pub(crate) fn client_tool_results(
    messages: &[ChatMessage],
    call_ids: &[String],
) -> Vec<ChatMessage> {
    messages[answer_start(messages, call_ids)..]
        .iter()
        .filter(|m| answers(m, call_ids))
        .cloned()
        .collect()
}

/// What the client sent with those results, for example a new user message.
pub(crate) fn messages_beside_results(
    messages: &[ChatMessage],
    call_ids: &[String],
) -> Vec<ChatMessage> {
    messages[answer_start(messages, call_ids)..]
        .iter()
        .filter(|m| !answers(m, call_ids) && !repeats_call(m, call_ids))
        .cloned()
        .collect()
}
