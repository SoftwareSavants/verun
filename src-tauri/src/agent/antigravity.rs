use super::account_files::account_home_dir;
use super::{
    AbortStrategy, AccountHome, AccountProfile, Agent, AgentKind, AgentSkill, InputMode,
    ModelOption, SessionArgs,
};
use crate::accounts::identity::{
    decode_jwt_payload, non_empty_str, read_identity_object, unknown_identity, AccountIdentity,
    SignInStatus,
};
use crate::markdown_skills::scan_skills_dir;
use crate::policy::TrustLevel;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The env var that moves Antigravity's home directory (`~/.gemini` by default).
const GEMINI_HOME_VAR: &str = "GEMINI_HOME";

/// Serialize a JSON-RPC 2.0 value into a single newline-delimited frame.
fn frame(v: &Value) -> Result<Vec<u8>, String> {
    let mut buf = serde_json::to_vec(v).map_err(|e| format!("serialize acp frame: {e}"))?;
    buf.push(b'\n');
    Ok(buf)
}

/// Map an ACP `stopReason` to Verun's turn-end status vocabulary.
fn stop_reason_to_status(sr: &str) -> &'static str {
    match sr {
        "cancelled" | "canceled" | "interrupted" => "interrupted",
        "refusal" | "error" | "max_tokens" | "max_turn_requests" => "error",
        _ => "completed",
    }
}

/// Render an ACP `{oldText, newText}` file change as a git-style unified diff
/// string for display. Trims common leading/trailing lines so edits show only
/// the changed region; a brand-new file (empty `old`) yields `+` lines only.
fn render_unified_diff(path: &str, old: &str, new: &str) -> String {
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();
    let mut start = 0;
    while start < old_lines.len()
        && start < new_lines.len()
        && old_lines[start] == new_lines[start]
    {
        start += 1;
    }
    let (mut eo, mut en) = (old_lines.len(), new_lines.len());
    while eo > start && en > start && old_lines[eo - 1] == new_lines[en - 1] {
        eo -= 1;
        en -= 1;
    }
    let mut s = format!("--- a/{path}\n+++ b/{path}\n");
    for line in &old_lines[start..eo] {
        s.push('-');
        s.push_str(line);
        s.push('\n');
    }
    for line in &new_lines[start..en] {
        s.push('+');
        s.push_str(line);
        s.push('\n');
    }
    s
}

/// Parse a `data:<mime>;base64,<payload>` URL into `(mime, base64_data)`.
fn parse_data_url(url: &str) -> Option<(&str, &str)> {
    let rest = url.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    let mime = meta.strip_suffix(";base64")?;
    if mime.is_empty() || data.is_empty() {
        return None;
    }
    Some((mime, data))
}

/// Extract the select option values from an ACP `configOption` entry.
/// Handles both flat `[{ value, name }]` and grouped `[{ group, options: [{ value, name }] }]`.
fn config_option_values(opt: &Value) -> Vec<String> {
    let Some(arr) = opt.get("options").and_then(|o| o.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in arr {
        if let Some(v) = entry.get("value").and_then(|v| v.as_str()) {
            out.push(v.to_string());
        } else if let Some(group) = entry.get("options").and_then(|o| o.as_array()) {
            for item in group {
                if let Some(v) = item.get("value").and_then(|v| v.as_str()) {
                    out.push(v.to_string());
                }
            }
        }
    }
    out
}

/// Find a configOption in a session setup response (`configOptions` array).
fn find_config_option(
    session_meta: &Value,
    predicate: impl Fn(&Value) -> bool,
) -> Option<&Value> {
    session_meta
        .get("configOptions")
        .and_then(|c| c.as_array())
        .and_then(|arr| arr.iter().find(|opt| predicate(opt)))
}

/// Google Antigravity CLI (`agy`) - Google's agentic coding harness.
///
/// Transport: `agy acp` speaks ACP (Agent Client Protocol) v1, newline-delimited
/// JSON-RPC 2.0 over stdio. One process persists across turns; each turn is a
/// `session/prompt` request whose JSON-RPC response carries `stopReason` and
/// optional token `usage`. Model, thinking level, and plan/auto modes are
/// configured via `session/set_config_option` and `session/set_mode`.
///
/// Binary: `agy`
/// Transport: `agy acp` (ACP v1 / JSON-RPC 2.0, NDJSON on stdio)
/// Docs: https://antigravity.google/docs/cli/reference
pub struct Antigravity;

impl Agent for Antigravity {
    fn kind(&self) -> AgentKind {
        AgentKind::Antigravity
    }
    fn display_name(&self) -> &'static str {
        "Antigravity"
    }
    fn cli_binary(&self) -> &'static str {
        "agy"
    }
    fn input_mode(&self) -> InputMode {
        InputMode::JsonRpcStdio
    }

    fn install_hint(&self) -> &'static str {
        "curl -fsSL https://antigravity.google/cli/install.sh | bash"
    }

    fn docs_url(&self) -> &'static str {
        "https://antigravity.google/docs/cli/reference"
    }

    fn available_models(&self) -> Vec<ModelOption> {
        vec![
            ModelOption::new(
                "gemini-4-neon",
                "Gemini 4 Neon",
                "Frontier agentic coding & complex software engineering (1M context)",
            ),
            ModelOption::new(
                "gemini-helium",
                "Gemini Helium",
                "High-speed workhorse for everyday coding & subagents (1M context)",
            ),
            ModelOption::new(
                "gemini-4-carbon",
                "Gemini 4 Carbon",
                "Deep, long-horizon architecture & reasoning",
            ),
            ModelOption::new(
                "gemini-4-hydrogen",
                "Gemini 4 Hydrogen",
                "Fast everyday execution & lower-latency tasks",
            ),
            ModelOption::new(
                "gemini-4-argon",
                "Gemini 4 Argon",
                "Heavy multi-step reasoning",
            ),
        ]
    }

    fn build_session_args(&self, _args: &SessionArgs<'_>) -> Vec<String> {
        vec!["acp".into()]
    }

    fn uses_rpc(&self) -> bool {
        true
    }
    fn persists_across_turns(&self) -> bool {
        true
    }
    fn abort_strategy(&self) -> AbortStrategy {
        AbortStrategy::Interrupt
    }

    fn supports_resume(&self) -> bool {
        true
    }
    fn supports_plan_mode(&self) -> bool {
        true
    }
    fn supports_effort(&self) -> bool {
        true
    }
    fn supports_attachments(&self) -> bool {
        true
    }
    fn supports_skills(&self) -> bool {
        true
    }

    fn discover_skills(&self, scan_root: Option<&Path>, agent_home: &Path) -> Vec<AgentSkill> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        let mut add = |skills: Vec<AgentSkill>| {
            for s in skills {
                if seen.insert(s.name.clone()) {
                    out.push(s);
                }
            }
        };

        // Project-local skills override user-global skills of the same name.
        if let Some(root) = scan_root {
            add(scan_skills_dir(&root.join(".agents").join("skills")));
        }
        // `agent_home` is either `$HOME` (default) or a per-account `GEMINI_HOME`.
        let gemini_home = agent_home.join(".gemini");
        add(scan_skills_dir(&gemini_home.join("config").join("skills")));
        add(scan_skills_dir(
            &gemini_home.join("antigravity-cli").join("skills"),
        ));
        add(scan_skills_dir(&agent_home.join("config").join("skills")));
        add(scan_skills_dir(
            &agent_home.join("antigravity-cli").join("skills"),
        ));

        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    // ── ACP v1 RPC seam ─────────────────────────────────────────────────

    fn rpc_encode_initialize(
        &self,
        req_id: i64,
        ci: &super::RpcClientInfo<'_>,
    ) -> Result<Vec<u8>, String> {
        // Advertise no client fs/terminal capabilities so `agy acp` uses its
        // native file editing (which produces structured diffs) and terminal.
        frame(&json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": "initialize",
            "params": {
                "protocolVersion": 1,
                "clientInfo": { "name": ci.name, "version": ci.version },
                "clientCapabilities": {
                    "fs": {
                        "readTextFile": false,
                        "writeTextFile": false
                    },
                    "terminal": false
                }
            }
        }))
    }

    fn rpc_encode_authenticate(
        &self,
        req_id: i64,
        init_response: &Value,
        has_api_key: bool,
    ) -> Option<Result<Vec<u8>, String>> {
        let methods = init_response.get("authMethods").and_then(|m| m.as_array())?;
        if methods.is_empty() {
            return None;
        }
        let has_method = |id: &str| {
            methods
                .iter()
                .any(|m| m.get("id").and_then(|v| v.as_str()) == Some(id))
        };
        let method_id = if has_api_key && has_method("gemini-api-key") {
            "gemini-api-key"
        } else if has_method("oauth-personal") {
            "oauth-personal"
        } else {
            methods.first()?.get("id")?.as_str()?
        };
        Some(frame(&json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": "authenticate",
            "params": { "methodId": method_id }
        })))
    }

    fn rpc_encode_start(
        &self,
        req_id: i64,
        p: &super::RpcStartParams<'_>,
    ) -> Result<Vec<u8>, String> {
        frame(&json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": "session/new",
            "params": { "cwd": p.cwd, "mcpServers": [] }
        }))
    }

    fn rpc_encode_resume(
        &self,
        req_id: i64,
        p: &super::RpcResumeParams<'_>,
    ) -> Result<Vec<u8>, String> {
        frame(&json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": "session/resume",
            "params": { "sessionId": p.session_id, "cwd": p.cwd, "mcpServers": [] }
        }))
    }

    fn rpc_parse_session_id(&self, r: &Value) -> Option<String> {
        r.get("sessionId")
            .and_then(|s| s.as_str())
            .map(|s| s.to_string())
    }

    fn rpc_encode_set_model(
        &self,
        req_id: i64,
        session_id: &str,
        session_meta: &Value,
        model: Option<&str>,
    ) -> Option<Result<Vec<u8>, String>> {
        let target = model.map(str::trim).filter(|m| !m.is_empty())?;
        let model_opt = find_config_option(session_meta, |opt| {
            opt.get("id").and_then(|v| v.as_str()) == Some("model")
                || opt.get("category").and_then(|v| v.as_str()) == Some("model")
        });
        if let Some(opt) = model_opt {
            if opt.get("currentValue").and_then(|v| v.as_str()) == Some(target) {
                return None;
            }
        }
        let config_id = model_opt
            .and_then(|opt| opt.get("id").and_then(|v| v.as_str()))
            .unwrap_or("model");
        Some(frame(&json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": "session/set_config_option",
            "params": {
                "sessionId": session_id,
                "configId": config_id,
                "value": target
            }
        })))
    }

    fn rpc_encode_set_effort(
        &self,
        req_id: i64,
        session_id: &str,
        session_meta: &Value,
        effort: Option<&str>,
    ) -> Option<Result<Vec<u8>, String>> {
        let target = effort.map(str::trim).filter(|e| !e.is_empty())?;
        let opt = find_config_option(session_meta, |opt| {
            opt.get("category").and_then(|v| v.as_str()) == Some("thought_level")
                || matches!(
                    opt.get("id").and_then(|v| v.as_str()),
                    Some("thought_level" | "thinking_level")
                )
        })?;
        let config_id = opt.get("id").and_then(|v| v.as_str())?;
        let values = config_option_values(opt);
        let matched = values
            .iter()
            .find(|v| v.eq_ignore_ascii_case(target))?
            .as_str();
        if opt.get("currentValue").and_then(|v| v.as_str()) == Some(matched) {
            return None;
        }
        Some(frame(&json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": "session/set_config_option",
            "params": {
                "sessionId": session_id,
                "configId": config_id,
                "value": matched
            }
        })))
    }

    fn rpc_encode_set_mode(
        &self,
        req_id: i64,
        session_id: &str,
        session_meta: &Value,
        plan_mode: bool,
        trust_level: TrustLevel,
    ) -> Option<Result<Vec<u8>, String>> {
        let modes = session_meta.get("modes");
        let available: Vec<&str> = modes
            .and_then(|m| m.get("availableModes"))
            .and_then(|a| a.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|m| m.get("id").and_then(|id| id.as_str()))
                    .collect()
            })
            .unwrap_or_default();
        let desired = if plan_mode {
            "plan"
        } else if trust_level == TrustLevel::FullAuto && available.contains(&"auto") {
            "auto"
        } else {
            "default"
        };
        if let Some(current) = modes
            .and_then(|m| m.get("currentModeId"))
            .and_then(|s| s.as_str())
        {
            if current == desired {
                return None;
            }
        }
        if !available.is_empty() && !available.contains(&desired) {
            return None;
        }
        Some(frame(&json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": "session/set_mode",
            "params": {
                "sessionId": session_id,
                "modeId": desired
            }
        })))
    }

    fn rpc_encode_turn(
        &self,
        req_id: i64,
        p: &super::RpcTurnParams<'_>,
    ) -> Result<Vec<u8>, String> {
        let mut blocks: Vec<Value> = Vec::new();
        if !p.prompt.is_empty() {
            blocks.push(json!({ "type": "text", "text": p.prompt }));
        }
        for url in p.image_urls {
            if let Some((mime, data)) = parse_data_url(url) {
                blocks.push(json!({
                    "type": "image",
                    "data": data,
                    "mimeType": mime
                }));
            }
        }
        if blocks.is_empty() {
            blocks.push(json!({ "type": "text", "text": "" }));
        }
        frame(&json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": "session/prompt",
            "params": {
                "sessionId": p.session_id,
                "prompt": blocks
            }
        }))
    }

    fn rpc_encode_interrupt(
        &self,
        _req_id: i64,
        session_id: &str,
        _turn_id: Option<&str>,
    ) -> Result<Option<Vec<u8>>, String> {
        // ACP v1 `session/cancel` is a JSON-RPC notification (no `id` field).
        frame(&json!({
            "jsonrpc": "2.0",
            "method": "session/cancel",
            "params": { "sessionId": session_id }
        }))
        .map(Some)
    }

    fn rpc_is_recoverable_resume_error(&self, message: &str) -> bool {
        let m = message.to_lowercase();
        m.contains("session")
            && (m.contains("not found")
                || m.contains("does not exist")
                || m.contains("unknown")
                || m.contains("no such"))
    }

    fn rpc_decode_turn_response(&self, result: &Value) -> Option<crate::stream::OutputItem> {
        let stop_reason = result
            .get("stopReason")
            .or_else(|| result.get("stop_reason"))
            .and_then(|s| s.as_str())?;
        let status = stop_reason_to_status(stop_reason);
        let usage = result.get("usage");
        let read_u64 = |camel: &str, snake: &str| {
            usage
                .and_then(|u| u.get(camel).or_else(|| u.get(snake)))
                .and_then(|v| v.as_u64())
        };
        let error = if status == "error" {
            Some(format!("Antigravity stopped with reason: {stop_reason}"))
        } else {
            None
        };
        Some(crate::stream::OutputItem::TurnEnd {
            status: status.to_string(),
            cost: None,
            input_tokens: read_u64("inputTokens", "input_tokens"),
            output_tokens: read_u64("outputTokens", "output_tokens"),
            cache_read_tokens: read_u64("cachedReadTokens", "cached_read_tokens"),
            cache_write_tokens: read_u64("cachedWriteTokens", "cached_write_tokens"),
            error,
        })
    }

    fn rpc_extract_usage(&self, method: &str, params: &Value) -> Option<super::RpcTokenUsage> {
        if method != "session/update" {
            return None;
        }
        let u = params.get("update")?;
        if u.get("sessionUpdate").and_then(|s| s.as_str()) != Some("usage_update") {
            return None;
        }
        let usage = u.get("usage").unwrap_or(u);
        let input_tokens = usage
            .get("inputTokens")
            .or_else(|| usage.get("input_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let output_tokens = usage
            .get("outputTokens")
            .or_else(|| usage.get("output_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let cached_input_tokens = usage
            .get("cachedReadTokens")
            .or_else(|| usage.get("cached_read_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        if input_tokens == 0 && output_tokens == 0 && cached_input_tokens == 0 {
            return None;
        }
        Some(super::RpcTokenUsage {
            input_tokens,
            output_tokens,
            cached_input_tokens,
        })
    }

    fn rpc_decode_notification(
        &self,
        method: &str,
        params: &Value,
    ) -> Vec<crate::stream::OutputItem> {
        use crate::stream::OutputItem;
        if method != "session/update" {
            return vec![];
        }
        let Some(u) = params.get("update") else {
            return vec![];
        };
        match u.get("sessionUpdate").and_then(|s| s.as_str()).unwrap_or("") {
            "agent_thought_chunk" => u
                .pointer("/content/text")
                .and_then(|t| t.as_str())
                .filter(|s| !s.is_empty())
                .map(|t| vec![OutputItem::Thinking {
                    text: t.to_string(),
                }])
                .unwrap_or_default(),
            "agent_message_chunk" => u
                .pointer("/content/text")
                .and_then(|t| t.as_str())
                .filter(|s| !s.is_empty())
                .map(|t| vec![OutputItem::Text {
                    text: t.to_string(),
                }])
                .unwrap_or_default(),
            "tool_call" => {
                let tool = u
                    .get("title")
                    .and_then(|t| t.as_str())
                    .unwrap_or("tool")
                    .to_string();
                let input = u
                    .get("rawInput")
                    .map(|a| serde_json::to_string_pretty(a).unwrap_or_default())
                    .unwrap_or_default();
                let id = u
                    .get("toolCallId")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                vec![OutputItem::ToolStart { tool, input, id }]
            }
            "tool_call_update" => {
                let status = u.get("status").and_then(|s| s.as_str()).unwrap_or("");
                if status != "completed" && status != "failed" {
                    return vec![];
                }
                let is_error = status == "failed";
                let tool_use_id = u
                    .get("toolCallId")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                let mut out = Vec::new();
                if let Some(items) = u.get("content").and_then(|c| c.as_array()) {
                    for it in items {
                        match it.get("type").and_then(|t| t.as_str()) {
                            Some("diff") => {
                                let path = it.get("path").and_then(|p| p.as_str()).unwrap_or("");
                                let old = it.get("oldText").and_then(|t| t.as_str()).unwrap_or("");
                                let new = it.get("newText").and_then(|t| t.as_str()).unwrap_or("");
                                out.push(OutputItem::ToolResult {
                                    text: render_unified_diff(path, old, new),
                                    is_error,
                                    tool_use_id: tool_use_id.clone(),
                                });
                            }
                            Some("content") => {
                                let text = it
                                    .pointer("/content/text")
                                    .and_then(|t| t.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                out.push(OutputItem::ToolResult {
                                    text,
                                    is_error,
                                    tool_use_id: tool_use_id.clone(),
                                });
                            }
                            _ => {}
                        }
                    }
                }
                if out.is_empty() {
                    if let Some(raw) = u.get("rawOutput") {
                        let text = match raw {
                            Value::String(s) => s.clone(),
                            Value::Object(obj) => obj
                                .get("combinedOutput")
                                .or_else(|| obj.get("combined_output"))
                                .or_else(|| obj.get("output"))
                                .and_then(|v| v.as_str())
                                .map(str::to_string)
                                .unwrap_or_else(|| {
                                    serde_json::to_string_pretty(raw).unwrap_or_default()
                                }),
                            Value::Null => String::new(),
                            other => serde_json::to_string_pretty(other).unwrap_or_default(),
                        };
                        if !text.is_empty() || is_error {
                            out.push(OutputItem::ToolResult {
                                text,
                                is_error,
                                tool_use_id,
                            });
                        }
                    }
                }
                out
            }
            _ => vec![],
        }
    }

    fn rpc_is_approval(&self, method: &str) -> bool {
        method == "session/request_permission"
    }

    fn rpc_should_auto_approve(
        &self,
        trust_level: TrustLevel,
        method: &str,
        params: &Value,
    ) -> bool {
        if trust_level != TrustLevel::FullAuto || method != "session/request_permission" {
            return false;
        }
        // Native user input prompts share `session/request_permission` with
        // `interaction_*` toolCallIds; never auto-approve those.
        let tc_id = params
            .pointer("/toolCall/toolCallId")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        !tc_id.starts_with("interaction_")
    }

    fn rpc_build_approval_entry(
        &self,
        session_id: &str,
        request_id: &str,
        _method: &str,
        params: &Value,
    ) -> crate::task::PendingApprovalEntry {
        let tc = params.get("toolCall").cloned().unwrap_or(Value::Null);
        let kind = tc.get("kind").and_then(|k| k.as_str()).unwrap_or("");
        let tool_name = match kind {
            "edit" => "Edit",
            "execute" => "Bash",
            "read" => "Read",
            _ => tc.get("title").and_then(|t| t.as_str()).unwrap_or("Tool"),
        }
        .to_string();
        let tool_use_id = tc
            .get("toolCallId")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let tool_input = json!({
            "toolCall": tc,
            "_acpOptions": params.get("options").cloned().unwrap_or(json!([])),
        });
        crate::task::PendingApprovalEntry {
            request_id: request_id.to_string(),
            session_id: session_id.to_string(),
            tool_name,
            tool_input,
            prompt: None,
            tool_use_id,
        }
    }

    fn rpc_encode_approval_response(
        &self,
        _method: &str,
        server_req_id: &Value,
        response: &crate::task::ApprovalResponse,
        entry_input: &Value,
    ) -> Option<Result<Vec<u8>, String>> {
        let allow = response.behavior == "allow";
        let options = entry_input.get("_acpOptions").and_then(|o| o.as_array())?;
        let want_prefix = if allow { "allow" } else { "reject" };
        let once = format!("{want_prefix}_once");
        let pick = options
            .iter()
            .find(|o| o.get("kind").and_then(|k| k.as_str()) == Some(once.as_str()))
            .or_else(|| {
                options.iter().find(|o| {
                    o.get("kind")
                        .and_then(|k| k.as_str())
                        .map(|k| k.starts_with(want_prefix))
                        .unwrap_or(false)
                })
            });
        let option_id = pick
            .and_then(|o| o.get("optionId"))
            .cloned()
            .unwrap_or(Value::Null);
        Some(frame(&json!({
            "jsonrpc": "2.0",
            "id": server_req_id,
            "result": { "outcome": { "outcome": "selected", "optionId": option_id } }
        })))
    }

    // ── Accounts ───────────────────────────────────────────────────────

    fn account_profile(&self) -> Option<AccountProfile> {
        Some(AccountProfile {
            scrub_vars: &[
                GEMINI_HOME_VAR,
                "GEMINI_API_KEY",
                "GOOGLE_API_KEY",
                "GOOGLE_APPLICATION_CREDENTIALS",
                "GOOGLE_GENAI_USE_VERTEXAI",
                "GOOGLE_CLOUD_ACCESS_TOKEN",
                "AGY_ACP_FORCE_FILE_STORAGE",
                "AGY_ACP_CCPA_PROJECT",
                "AGY_ACP_ENABLE_OAUTH",
                "NO_BROWSER",
                "CI",
            ],
            // Keep added accounts' ACP tokens isolated in their own GEMINI_HOME
            // file storage rather than sharing a single OS keychain entry.
            fixed_env: &[("AGY_ACP_FORCE_FILE_STORAGE", "1")],
            api_key_vars: &["GEMINI_API_KEY"],
            login_args: Some(&["acp", "--login"]),
            logout_args: None,
            login_hint: Some(
                "Finish signing in with Google in your browser (or paste the code back here if prompted).",
            ),
            logout_hint: None,
            allows_existing_dir: true,
            required_secret: None,
            in_project_env: true,
            min_cli_version: None,
        })
    }

    fn account_home_env(&self, dir: &Path) -> Vec<(String, String)> {
        vec![(
            GEMINI_HOME_VAR.to_string(),
            dir.to_string_lossy().into_owned(),
        )]
    }

    fn account_standard_home(&self, user_home: &Path) -> Option<PathBuf> {
        Some(standard_home(user_home))
    }

    fn prepare_account_dir(&self, dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(dir.join("antigravity-acp"))
    }

    fn read_account_identity(&self, home: AccountHome<'_>) -> AccountIdentity {
        antigravity_identity(home, std::env::var_os(GEMINI_HOME_VAR))
    }
}

/// Antigravity's home when `GEMINI_HOME` is not set: `~/.gemini`.
fn standard_home(user_home: &Path) -> PathBuf {
    user_home.join(".gemini")
}

/// Who `agy acp` is signed in as at `home`. Antigravity stores ACP credentials
/// in `<home>/antigravity-acp/acp_token.json` when using file storage. Missing
/// or empty object means signed out; a valid non-empty object means signed in
/// (with `email` extracted from `email`, `account`, or `id_token` JWT claims if
/// present); unreadable or non-object JSON returns `Unknown`.
fn antigravity_identity(
    home: AccountHome<'_>,
    inherited_gemini_home: Option<OsString>,
) -> AccountIdentity {
    let path = account_home_dir(home, inherited_gemini_home, standard_home)
        .join("antigravity-acp")
        .join("acp_token.json");
    let obj = match read_identity_object(&path) {
        Ok(obj) => obj,
        Err(identity) => return identity,
    };
    if obj.is_empty() {
        return AccountIdentity::with_status(SignInStatus::SignedOut);
    }
    let val = Value::Object(obj);
    let email = non_empty_str(&val, "email")
        .or_else(|| non_empty_str(&val, "account"))
        .or_else(|| {
            non_empty_str(&val, "id_token")
                .and_then(|tok| decode_jwt_payload(&tok))
                .and_then(|claims| non_empty_str(&claims, "email"))
        });
    let has_token = non_empty_str(&val, "access_token").is_some()
        || non_empty_str(&val, "refresh_token").is_some()
        || non_empty_str(&val, "id_token").is_some()
        || email.is_some();
    if !has_token {
        return unknown_identity(&path, "has no recognizable ACP token fields");
    }
    AccountIdentity {
        status: SignInStatus::SignedIn,
        email,
        ..AccountIdentity::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::identity::jwt;
    use std::fs;
    use tempfile::TempDir;

    fn write_token(dir: &Path, json: &str) {
        let acp_dir = dir.join("antigravity-acp");
        fs::create_dir_all(&acp_dir).unwrap();
        fs::write(acp_dir.join("acp_token.json"), json).unwrap();
    }

    #[test]
    fn antigravity_account_profile_and_home() {
        let profile = Antigravity.account_profile().expect("profile");
        assert!(profile.scrub_vars.contains(&"GEMINI_HOME"));
        assert!(profile.scrub_vars.contains(&"GEMINI_API_KEY"));
        assert!(profile.scrub_vars.contains(&"GOOGLE_API_KEY"));
        assert_eq!(profile.fixed_env, &[("AGY_ACP_FORCE_FILE_STORAGE", "1")]);
        assert_eq!(profile.api_key_vars, &["GEMINI_API_KEY"]);
        assert_eq!(profile.login_args, Some(&["acp", "--login"][..]));
        assert_eq!(
            Antigravity.account_home_env(Path::new("/acc/a1")),
            vec![("GEMINI_HOME".to_string(), "/acc/a1".to_string())]
        );
        assert_eq!(
            Antigravity.account_standard_home(Path::new("/Users/me")),
            Some(PathBuf::from("/Users/me/.gemini"))
        );
    }

    #[test]
    fn antigravity_identity_reads_token_and_jwt_email() {
        let dir = TempDir::new().unwrap();
        assert_eq!(
            Antigravity.read_account_identity(AccountHome::Dir(dir.path())),
            AccountIdentity::with_status(SignInStatus::SignedOut)
        );

        let token = jwt(r#"{"email":"dev@acme.com"}"#);
        write_token(dir.path(), &format!(r#"{{"id_token":"{token}"}}"#));
        assert_eq!(
            Antigravity.read_account_identity(AccountHome::Dir(dir.path())),
            AccountIdentity {
                status: SignInStatus::SignedIn,
                email: Some("dev@acme.com".into()),
                ..AccountIdentity::default()
            }
        );

        write_token(dir.path(), "{}");
        assert_eq!(
            Antigravity.read_account_identity(AccountHome::Dir(dir.path())),
            AccountIdentity::with_status(SignInStatus::SignedOut)
        );

        write_token(dir.path(), "not json");
        assert_eq!(
            Antigravity.read_account_identity(AccountHome::Dir(dir.path())),
            AccountIdentity::with_status(SignInStatus::Unknown)
        );
    }
}
