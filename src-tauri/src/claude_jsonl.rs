// Knowledge of Claude Code's on-disk session JSONL format lives in this one file.
// Where those files live (the per-account Claude home and the folder slug of a
// cwd) is `claude_home.rs`.
//
// Format (verified against Claude Code 2.1.101): one JSON object per line, with
// a per-line `uuid` field on real message lines and a `sessionId` field that we
// rewrite when forking. Other line types (e.g. `file-history-snapshot`,
// `last-prompt`, internal markers) are passed through unchanged but their
// `sessionId` is still rewritten if present.
//
// To fork a session at a given message UUID, we copy the source JSONL up to and
// including the line whose `uuid` matches `last_kept_uuid`, drop everything
// after, and rewrite `sessionId` on every kept line to point at the new id.
//
// Pinned to a known-good CLI version. Bumps to Claude Code that change this
// format are expected to break here loudly rather than silently produce broken
// forks; the constant below is the version we have validated.

use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

#[allow(dead_code)]
pub const VERIFIED_CLAUDE_CODE_VERSION: &str = "2.1.101";

#[derive(Debug)]
pub enum JsonlError {
    Io(String),
    NotFound(PathBuf),
    MessageUuidNotFound(String),
    MalformedLine { line_no: usize, reason: String },
}

impl std::fmt::Display for JsonlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            JsonlError::Io(s) => write!(f, "jsonl io error: {s}"),
            JsonlError::NotFound(p) => write!(f, "jsonl file not found: {}", p.display()),
            JsonlError::MessageUuidNotFound(u) => {
                write!(f, "message uuid not found in transcript: {u}")
            }
            JsonlError::MalformedLine { line_no, reason } => {
                write!(f, "malformed jsonl line {line_no}: {reason}")
            }
        }
    }
}

impl std::error::Error for JsonlError {}

/// Copy a session JSONL to `dest`, rewriting every kept line's `sessionId` to
/// `new_session_id`. With `cut_after`, the copy ends at (and includes) the
/// line whose `uuid` equals it; without, the whole transcript is copied.
#[cfg(test)]
pub fn copy_transcript(
    src: &Path,
    dest: &Path,
    new_session_id: &str,
    cut_after: Option<&str>,
) -> Result<(), JsonlError> {
    copy_transcript_with_options(src, dest, new_session_id, cut_after, false)
}

/// Copy a session JSONL to `dest`, optionally stripping `session-owner` lines
/// when moving a transcript across accounts so interactive `claude --resume`
/// does not halt with "This session belongs to another account".
pub fn copy_transcript_with_options(
    src: &Path,
    dest: &Path,
    new_session_id: &str,
    cut_after: Option<&str>,
    strip_session_owner: bool,
) -> Result<(), JsonlError> {
    if !src.exists() {
        return Err(JsonlError::NotFound(src.to_path_buf()));
    }
    let f = File::open(src).map_err(|e| JsonlError::Io(e.to_string()))?;
    let reader = BufReader::new(f);

    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| JsonlError::Io(e.to_string()))?;
    }
    let out_file = File::create(dest).map_err(|e| JsonlError::Io(e.to_string()))?;
    let mut out = BufWriter::new(out_file);

    let mut found = cut_after.is_none();
    for (idx, line_res) in reader.lines().enumerate() {
        let line_no = idx + 1;
        let line = line_res.map_err(|e| JsonlError::Io(e.to_string()))?;
        if line.is_empty() {
            continue;
        }
        let mut value: serde_json::Value =
            serde_json::from_str(&line).map_err(|e| JsonlError::MalformedLine {
                line_no,
                reason: e.to_string(),
            })?;

        if strip_session_owner && value.get("type").and_then(|v| v.as_str()) == Some("session-owner")
        {
            continue;
        }

        if let Some(obj) = value.as_object_mut() {
            if let Some(sid) = obj.get_mut("sessionId") {
                if sid.is_string() {
                    *sid = serde_json::Value::String(new_session_id.to_string());
                }
            }
        }

        let uuid_match = value
            .get("uuid")
            .and_then(|v| v.as_str())
            .zip(cut_after)
            .is_some_and(|(u, cut)| u == cut);

        let serialized = serde_json::to_string(&value).map_err(|e| JsonlError::MalformedLine {
            line_no,
            reason: e.to_string(),
        })?;
        writeln!(out, "{serialized}").map_err(|e| JsonlError::Io(e.to_string()))?;

        if uuid_match {
            found = true;
            break;
        }
    }

    out.flush().map_err(|e| JsonlError::Io(e.to_string()))?;

    if !found {
        // Best-effort cleanup of the half-written destination so the caller
        // doesn't see a misleading file.
        let _ = std::fs::remove_file(dest);
        return Err(JsonlError::MessageUuidNotFound(cut_after.unwrap_or_default().to_string()));
    }

    Ok(())
}

/// Strip `type == "session-owner"` lines whose `accountUuid` does not match
/// `expected_account_uuid` in-place (via temp file + rename). Preserves all
/// other lines verbatim and skips rewriting if nothing mismatches.
///
/// Used before spawning `claude --resume` in Terminal mode so transcripts
/// previously forked/continued from another account don't trigger Claude's
/// blocking "This session belongs to another account" dialog.
pub fn strip_mismatched_session_owners(
    path: &Path,
    expected_account_uuid: Option<&str>,
) -> Result<bool, JsonlError> {
    let Some(expected) = expected_account_uuid.filter(|s| !s.is_empty()) else {
        return Ok(false);
    };
    if !path.exists() {
        return Ok(false);
    }

    let raw = std::fs::read_to_string(path).map_err(|e| JsonlError::Io(e.to_string()))?;
    if !raw.contains("session-owner") {
        return Ok(false);
    }

    let mut kept: Vec<&str> = Vec::new();
    let mut stripped_any = false;
    for line in raw.lines() {
        let is_mismatched_owner = line.contains("session-owner")
            && serde_json::from_str::<serde_json::Value>(line)
                .ok()
                .is_some_and(|v| {
                    v.get("type").and_then(|t| t.as_str()) == Some("session-owner")
                        && v.get("accountUuid").and_then(|u| u.as_str()) != Some(expected)
                });
        if is_mismatched_owner {
            stripped_any = true;
        } else {
            kept.push(line);
        }
    }

    if !stripped_any {
        return Ok(false);
    }

    let dir = path
        .parent()
        .ok_or_else(|| JsonlError::Io("transcript has no parent directory".into()))?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("transcript.jsonl");
    let tmp_path = dir.join(format!(
        ".{file_name}.verun-owner-fix.{}",
        std::process::id()
    ));
    {
        let out_file = File::create(&tmp_path).map_err(|e| JsonlError::Io(e.to_string()))?;
        let mut out = BufWriter::new(out_file);
        for line in kept {
            writeln!(out, "{line}").map_err(|e| JsonlError::Io(e.to_string()))?;
        }
        out.flush().map_err(|e| JsonlError::Io(e.to_string()))?;
    }
    std::fs::rename(&tmp_path, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_path);
        JsonlError::Io(e.to_string())
    })?;
    Ok(true)
}

// ---------------------------------------------------------------------------
// Transcript line parsing (terminal mode)
// ---------------------------------------------------------------------------
//
// When a Claude session is being driven through a real PTY (terminal mode),
// we tail the on-disk JSONL transcript rather than stdout. The shape of
// transcript lines is a superset of stream-json: each line is one JSON object
// with a top-level `type` field, plus wrapping metadata (uuid, parentUuid,
// timestamp, sessionId). The message payloads under `.message.content` are
// identical to the Anthropic API shape.
//
// `parse_transcript_line` maps a single line to zero or more OutputItems
// ready to be emitted to the frontend and persisted via the existing
// `verun_items` / `verun_user_message` paths. Lines that carry internal
// bookkeeping (queue-operation, ai-title, last-prompt, attachment) are
// ignored.

use crate::stream::OutputItem;

/// Parse a single Claude JSONL transcript line into zero or more OutputItems.
///
/// Returns an empty vec for internal/bookkeeping line types and for any line
/// that fails to parse as JSON. Callers that need to distinguish "ignored"
/// from "malformed" should inspect the input themselves - here we favour
/// forward compatibility with CLI version bumps that might introduce new
/// passthrough line types.
#[allow(dead_code)] // wired up by the transcript tailer in the next phase
pub fn parse_transcript_line(line: &str) -> Vec<OutputItem> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let value: serde_json::Value = match serde_json::from_str(trimmed) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    let msg_type = value.get("type").and_then(|t| t.as_str()).unwrap_or("");
    match msg_type {
        "user" => parse_transcript_user(&value),
        "assistant" => parse_transcript_assistant(&value),
        // Everything else is either bookkeeping (queue-operation, ai-title,
        // last-prompt) or contextual system injections (attachment) that the
        // frontend does not render.
        _ => Vec::new(),
    }
}

/// What to do with a fake "user" message Claude TUI injected into the
/// transcript when a slash command (or skill) ran.
#[derive(Debug, PartialEq, Eq)]
enum EnvelopeAction {
    /// Not a Claude-injected envelope - render as a normal user message.
    Keep,
    /// Drop entirely: skill bodies, bare stdout-only envelopes, etc.
    Drop,
    /// Replace the message text with this clean form (e.g. "/adapt wassup")
    /// so the chat shows the command the user ran instead of the raw XML.
    Replace(String),
}

/// Classify a user-message text against Claude TUI's slash-command envelope
/// shapes. Native Claude TUI hides this scaffolding; we either hide or
/// summarise it depending on the shape:
///
/// ```text
/// <command-message>adapt</command-message>
/// <command-name>/adapt</command-name>
/// <command-args>wassup</command-args>
/// ```
///
/// → `Replace("/adapt wassup")`
///
/// ```text
/// <local-command-stdout>Set model to Sonnet 4.6</local-command-stdout>
/// ```
///
/// → `Drop` (post-execution side-effect; the command itself was already shown
///   when the user typed it).
///
/// ```text
/// Base directory for this skill: /Users/x/.claude/skills/adapt
/// ...skill markdown body...
/// ```
///
/// → `Drop` (skill-body injection - the model needs it but the user doesn't).
fn classify_envelope(text: &str) -> EnvelopeAction {
    let trimmed = text.trim_start();

    // Skill body injection: drop entirely.
    if trimmed.starts_with("Base directory for this skill:") {
        return EnvelopeAction::Drop;
    }
    // Bare post-execution stdout (e.g. /model result): drop.
    if trimmed.starts_with("<local-command-stdout>") {
        return EnvelopeAction::Drop;
    }
    // System-reminder context injections (Verun's harness, /loop tickers,
    // tool-result post-instructions, etc.) - the model needs them, the
    // user doesn't.
    if trimmed.starts_with("<system-reminder>") {
        return EnvelopeAction::Drop;
    }

    let is_envelope = trimmed.starts_with("<local-command-caveat>")
        || trimmed.starts_with("<command-name>")
        || trimmed.starts_with("<command-message>")
        || trimmed.starts_with("<command-args>");
    if !is_envelope {
        return EnvelopeAction::Keep;
    }

    // Envelope: try to extract command-name (already includes the slash)
    // and command-args, render as "/<name> <args>".
    if let Some(name) = extract_tag(text, "command-name") {
        let name = name.trim();
        let args = extract_tag(text, "command-args").unwrap_or_default();
        let args = args.trim();
        let line = if args.is_empty() {
            name.to_string()
        } else {
            format!("{name} {args}")
        };
        return EnvelopeAction::Replace(line);
    }

    // Envelope without a parseable command-name: drop the raw XML rather
    // than letting it leak into the chat.
    EnvelopeAction::Drop
}

/// Pull the contents of `<tag>...</tag>` out of `text`, if present. Returns
/// `None` when either the open or close tag is missing. Inner content is
/// returned verbatim (no HTML decoding) - Claude's envelopes don't entity-
/// encode and the only contents we extract are command names and arg
/// strings the user typed.
fn extract_tag(text: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = text.find(&open)? + open.len();
    let rest = &text[start..];
    let end = rest.find(&close)?;
    Some(rest[..end].to_string())
}

#[allow(dead_code)]
fn parse_transcript_user(value: &serde_json::Value) -> Vec<OutputItem> {
    let content = match value.get("message").and_then(|m| m.get("content")) {
        Some(c) => c,
        None => return Vec::new(),
    };

    // CLI tags synthesised turns (e.g. ScheduleWakeup follow-ups) with
    // `isMeta:true`. Real human input has the field absent or false.
    let is_meta = value
        .get("isMeta")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    // The user prompt form comes as either a raw string or as an array of
    // text blocks. Tool results always come as an array with `tool_result`
    // blocks.
    if let Some(s) = content.as_str() {
        if s.is_empty() {
            return Vec::new();
        }
        match classify_envelope(s) {
            EnvelopeAction::Drop => return Vec::new(),
            EnvelopeAction::Replace(text) => {
                return vec![OutputItem::TranscriptUserMessage { text, is_meta }];
            }
            EnvelopeAction::Keep => {
                return vec![OutputItem::TranscriptUserMessage {
                    text: s.to_string(),
                    is_meta,
                }];
            }
        }
    }

    let blocks = match content.as_array() {
        Some(a) => a,
        None => return Vec::new(),
    };

    let mut items = Vec::new();
    for block in blocks {
        let kind = block.get("type").and_then(|t| t.as_str()).unwrap_or("");
        match kind {
            "text" => {
                if let Some(text) = block.get("text").and_then(|t| t.as_str()) {
                    if text.is_empty() {
                        continue;
                    }
                    match classify_envelope(text) {
                        EnvelopeAction::Drop => continue,
                        EnvelopeAction::Replace(t) => items.push(OutputItem::TranscriptUserMessage {
                            text: t,
                            is_meta,
                        }),
                        EnvelopeAction::Keep => items.push(OutputItem::TranscriptUserMessage {
                            text: text.to_string(),
                            is_meta,
                        }),
                    }
                }
            }
            "tool_result" => {
                let is_error = block
                    .get("is_error")
                    .and_then(|e| e.as_bool())
                    .unwrap_or(false);
                let text = extract_tool_result_text(block.get("content"));
                if !text.is_empty() {
                    let tool_use_id = block
                        .get("tool_use_id")
                        .and_then(|i| i.as_str())
                        .map(str::to_string);
                    items.push(OutputItem::ToolResult { text, is_error, tool_use_id });
                }
            }
            "image" => {
                if let Some(att) = parse_image_block(block) {
                    items.push(att);
                }
            }
            _ => {}
        }
    }
    items
}

/// Parse a transcript `image` content block into `OutputItem::UserAttachment`.
/// Returns `None` for malformed blocks (missing/empty data, non-base64 source).
/// Falls back to `application/octet-stream` when `media_type` is omitted, so
/// the caller can still round-trip the bytes into the blob store even though
/// the chat UI's image-only filter will probably drop the resulting ref.
#[allow(dead_code)]
fn parse_image_block(block: &serde_json::Value) -> Option<OutputItem> {
    let source = block.get("source")?;
    if source.get("type").and_then(|t| t.as_str()) != Some("base64") {
        return None;
    }
    let data = source.get("data").and_then(|d| d.as_str())?;
    if data.is_empty() {
        return None;
    }
    let mime = source
        .get("media_type")
        .and_then(|m| m.as_str())
        .unwrap_or("application/octet-stream")
        .to_string();
    Some(OutputItem::UserAttachment {
        mime,
        data_b64: data.to_string(),
    })
}

#[allow(dead_code)]
fn parse_transcript_assistant(value: &serde_json::Value) -> Vec<OutputItem> {
    let content = match value
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_array())
    {
        Some(a) => a,
        None => return Vec::new(),
    };

    // An API error (usage limit, prompt too long) arrives as a synthetic
    // assistant message; chat shows it as an error, so the terminal's mirror does too.
    let synthetic = value
        .get("message")
        .and_then(|m| m.get("model"))
        .and_then(|m| m.as_str())
        == Some("<synthetic>");
    let mut items = Vec::new();
    for block in content {
        let kind = block.get("type").and_then(|t| t.as_str()).unwrap_or("");
        match kind {
            "text" if synthetic => {
                if let Some(text) = block.get("text").and_then(|t| t.as_str()) {
                    if !text.is_empty() {
                        items.push(OutputItem::ErrorMessage {
                            message: text.to_string(),
                            raw: serde_json::to_string(value).ok(),
                        });
                    }
                }
            }
            "text" => {
                if let Some(text) = block.get("text").and_then(|t| t.as_str()) {
                    if !text.is_empty() {
                        items.push(OutputItem::Text {
                            text: text.to_string(),
                        });
                    }
                }
            }
            "thinking" => {
                if let Some(text) = block.get("thinking").and_then(|t| t.as_str()) {
                    if !text.is_empty() {
                        items.push(OutputItem::Thinking {
                            text: text.to_string(),
                        });
                    }
                }
            }
            "tool_use" | "server_tool_use" | "mcp_tool_use" => {
                let tool = block
                    .get("name")
                    .and_then(|n| n.as_str())
                    .unwrap_or("tool")
                    .to_string();
                let input_value = block
                    .get("input")
                    .cloned()
                    .unwrap_or(serde_json::Value::Object(Default::default()));
                let is_empty_obj = input_value
                    .as_object()
                    .map(|o| o.is_empty())
                    .unwrap_or(false);
                let input = if is_empty_obj {
                    String::new()
                } else {
                    serde_json::to_string_pretty(&input_value).unwrap_or_default()
                };
                let id = block.get("id").and_then(|i| i.as_str()).map(str::to_string);
                items.push(OutputItem::ToolStart { tool, input, id });
            }
            _ => {}
        }
    }
    items
}

#[allow(dead_code)]
fn extract_tool_result_text(content: Option<&serde_json::Value>) -> String {
    match content {
        None => String::new(),
        Some(v) => {
            if let Some(s) = v.as_str() {
                return s.to_string();
            }
            if let Some(arr) = v.as_array() {
                let mut out = String::new();
                for block in arr {
                    if let Some(text) = block.get("text").and_then(|t| t.as_str()) {
                        out.push_str(text);
                    }
                }
                return out;
            }
            String::new()
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_synthetic_api_error_in_a_terminal_transcript_is_an_error_like_in_chat() {
        let line = r#"{"type":"assistant","error":"rate_limit","isApiErrorMessage":true,"uuid":"e1","message":{"model":"<synthetic>","role":"assistant","content":[{"type":"text","text":"You've hit your weekly limit · resets Oct 18 at 5pm (UTC)"}]}}"#;
        let items = parse_transcript_line(line);
        assert_eq!(items.len(), 1, "{items:?}");
        match &items[0] {
            OutputItem::ErrorMessage { message, raw } => {
                assert!(message.starts_with("You've hit your weekly limit"));
                assert!(raw.as_deref().unwrap().contains("\"rate_limit\""));
            }
            other => panic!("expected ErrorMessage, got {other:?}"),
        }
    }

    #[test]
    fn a_whole_transcript_copies_renumbered_when_there_is_no_cut() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("a.jsonl");
        let dest = dir.path().join("other/b.jsonl");
        std::fs::write(&src, "{\"uuid\":\"u1\",\"sessionId\":\"old\"}\n{\"uuid\":\"u2\",\"sessionId\":\"old\"}\n").unwrap();
        copy_transcript(&src, &dest, "new", None).unwrap();
        let text = std::fs::read_to_string(&dest).unwrap();
        assert_eq!(text.lines().count(), 2);
        assert!(text.lines().all(|l| l.contains("\"new\"")));
    }

    use super::*;
    use tempfile::TempDir;

    fn write(path: &Path, content: &str) {
        std::fs::write(path, content).unwrap();
    }

    #[test]
    fn truncates_at_message_and_rewrites_session_id() {
        let dir = TempDir::new().unwrap();
        let src = dir.path().join("orig.jsonl");
        let dest = dir.path().join("forked.jsonl");

        write(
            &src,
            r#"{"type":"system","sessionId":"old-id"}
{"type":"user","uuid":"u1","sessionId":"old-id","message":{"role":"user","content":"hi"}}
{"type":"assistant","uuid":"a1","sessionId":"old-id","message":{"role":"assistant","content":"hello"}}
{"type":"user","uuid":"u2","sessionId":"old-id","message":{"role":"user","content":"again"}}
{"type":"assistant","uuid":"a2","sessionId":"old-id","message":{"role":"assistant","content":"second reply"}}
"#,
        );

        copy_transcript(&src, &dest, "new-id", Some("a1")).unwrap();

        let out = std::fs::read_to_string(&dest).unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 3, "expected 3 lines, got {lines:?}");

        for line in &lines {
            assert!(line.contains("\"new-id\""));
            assert!(!line.contains("\"old-id\""));
        }
        assert!(lines[2].contains("\"a1\""));
    }

    #[test]
    fn errors_when_uuid_not_found() {
        let dir = TempDir::new().unwrap();
        let src = dir.path().join("orig.jsonl");
        let dest = dir.path().join("forked.jsonl");
        write(&src, r#"{"type":"user","uuid":"u1"}"#);
        let err = copy_transcript(&src, &dest, "new-id", Some("missing")).unwrap_err();
        assert!(matches!(err, JsonlError::MessageUuidNotFound(_)));
        assert!(!dest.exists(), "dest should be cleaned up on error");
    }

    #[test]
    fn strip_mismatched_session_owners_removes_only_other_account_markers() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("session.jsonl");
        write(
            &path,
            concat!(
                r#"{"type":"user","uuid":"u1","sessionId":"s1"}"#,
                "\n",
                r#"{"type":"session-owner","accountUuid":"acct-old","organizationUuid":"org-old","sessionId":"s1"}"#,
                "\n",
                r#"{"type":"session-owner","accountUuid":"acct-new","organizationUuid":"org-new","sessionId":"s1"}"#,
                "\n",
                r#"{"type":"assistant","uuid":"a1","sessionId":"s1"}"#,
                "\n",
            ),
        );

        let modified = strip_mismatched_session_owners(&path, Some("acct-new")).unwrap();
        assert!(modified);
        let out = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 3, "got: {lines:?}");
        assert!(!out.contains("acct-old"));
        assert!(out.contains("acct-new"));

        // Second pass is a no-op.
        assert!(!strip_mismatched_session_owners(&path, Some("acct-new")).unwrap());
    }

    #[test]
    fn strip_mismatched_session_owners_noop_when_expected_missing() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("session.jsonl");
        let original = "{\"type\":\"session-owner\",\"accountUuid\":\"acct-old\"}\n";
        write(&path, original);
        assert!(!strip_mismatched_session_owners(&path, None).unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    }

    // -----------------------------------------------------------------------
    // Transcript line parsing (terminal mode)
    // -----------------------------------------------------------------------

    #[test]
    fn transcript_skips_empty_and_malformed_lines() {
        assert!(parse_transcript_line("").is_empty());
        assert!(parse_transcript_line("   ").is_empty());
        assert!(parse_transcript_line("not json").is_empty());
        assert!(parse_transcript_line("{broken").is_empty());
    }

    #[test]
    fn transcript_skips_bookkeeping_line_types() {
        for line in [
            r#"{"type":"queue-operation","operation":"enqueue"}"#,
            r#"{"type":"ai-title","aiTitle":"x"}"#,
            r#"{"type":"last-prompt","lastPrompt":"hello"}"#,
            r#"{"type":"attachment","attachment":{"type":"deferred_tools_delta","addedNames":[]}}"#,
            r#"{"type":"attachment","attachment":{"type":"mcp_instructions_delta"}}"#,
            r#"{"type":"attachment","attachment":{"type":"todo_reminder","content":[]}}"#,
        ] {
            assert!(
                parse_transcript_line(line).is_empty(),
                "expected empty for line {line}"
            );
        }
    }

    #[test]
    fn transcript_user_text_prompt_as_array_becomes_user_message() {
        let line = r#"{"parentUuid":null,"type":"user","message":{"role":"user","content":[{"text":"hello claude","type":"text"}]},"uuid":"u1"}"#;
        let items = parse_transcript_line(line);
        match items.as_slice() {
            [OutputItem::TranscriptUserMessage { text, is_meta }] => {
                assert_eq!(text, "hello claude");
                assert!(!is_meta);
            }
            other => panic!("unexpected items: {other:?}"),
        }
    }

    // Issue #230: when the TUI fires a ScheduleWakeup follow-up the synthesised
    // user turn is tagged `isMeta:true` in the JSONL. The parser must surface
    // that flag so the chat renders a wakeup marker on terminal->UI toggle.
    #[test]
    fn transcript_user_is_meta_true_flows_through() {
        let line = r#"{"type":"user","message":{"role":"user","content":"Check if there are local changes"},"isMeta":true,"uuid":"u-wakeup"}"#;
        let items = parse_transcript_line(line);
        match items.as_slice() {
            [OutputItem::TranscriptUserMessage { text, is_meta }] => {
                assert_eq!(text, "Check if there are local changes");
                assert!(*is_meta, "is_meta should be true for CLI-synthesised turns");
            }
            other => panic!("unexpected items: {other:?}"),
        }
    }

    #[test]
    fn transcript_user_is_meta_defaults_false_when_field_absent() {
        let line = r#"{"type":"user","message":{"role":"user","content":"a real human typed this"},"uuid":"u1"}"#;
        let items = parse_transcript_line(line);
        match items.as_slice() {
            [OutputItem::TranscriptUserMessage { is_meta, .. }] => {
                assert!(!is_meta);
            }
            other => panic!("unexpected items: {other:?}"),
        }
    }

    #[test]
    fn transcript_user_text_prompt_as_string_becomes_user_message() {
        let line =
            r#"{"type":"user","message":{"role":"user","content":"inline prompt"},"uuid":"u1"}"#;
        let items = parse_transcript_line(line);
        match items.as_slice() {
            [OutputItem::TranscriptUserMessage { text, .. }] => assert_eq!(text, "inline prompt"),
            other => panic!("unexpected items: {other:?}"),
        }
    }

    #[test]
    fn transcript_user_empty_text_produces_nothing() {
        let line = r#"{"type":"user","message":{"role":"user","content":""},"uuid":"u1"}"#;
        assert!(parse_transcript_line(line).is_empty());
        let line_arr = r#"{"type":"user","message":{"role":"user","content":[{"text":"","type":"text"}]},"uuid":"u1"}"#;
        assert!(parse_transcript_line(line_arr).is_empty());
    }

    // Regression: Claude TUI injects fake `user` messages wrapping local
    // slash-command invocations (e.g. /model, /exit) so the model knows the
    // human ran them. The XML envelope + ANSI escapes leak into UI mode
    // when the user toggles back from terminal. Transform them into a
    // clean "/<name> [args]" line so the chat shows what the user ran.
    #[test]
    fn transcript_user_command_envelope_is_transformed_to_slash_command_form() {
        let line = r#"{"type":"user","message":{"role":"user","content":"<command-message>adapt</command-message>\n<command-name>/adapt</command-name>\n<command-args>wassup</command-args>"},"uuid":"u1"}"#;
        let items = parse_transcript_line(line);
        match items.as_slice() {
            [OutputItem::TranscriptUserMessage { text, .. }] => assert_eq!(text, "/adapt wassup"),
            other => panic!("expected one transformed UserMessage, got {other:?}"),
        }
    }

    #[test]
    fn transcript_user_command_envelope_with_no_args_drops_the_trailing_space() {
        let line = r#"{"type":"user","message":{"role":"user","content":"<command-name>/exit</command-name>\n<command-args></command-args>"},"uuid":"u1"}"#;
        let items = parse_transcript_line(line);
        match items.as_slice() {
            [OutputItem::TranscriptUserMessage { text, .. }] => assert_eq!(text, "/exit"),
            other => panic!("expected /exit, got {other:?}"),
        }
    }

    #[test]
    fn transcript_user_envelope_with_caveat_preamble_still_transforms() {
        // The /model envelope leads with <local-command-caveat> but still
        // carries a <command-name> we can extract.
        let line = r#"{"type":"user","message":{"role":"user","content":"<local-command-caveat>Caveat: foo.</local-command-caveat>\n<command-name>/model</command-name>\n<command-args>opus</command-args>"},"uuid":"u1"}"#;
        let items = parse_transcript_line(line);
        match items.as_slice() {
            [OutputItem::TranscriptUserMessage { text, .. }] => assert_eq!(text, "/model opus"),
            other => panic!("got {other:?}"),
        }
    }

    #[test]
    fn transcript_user_envelope_without_command_name_is_dropped() {
        // Defensive: an envelope that's somehow missing the <command-name>
        // tag should drop rather than leak the raw XML into the chat.
        let line = r#"{"type":"user","message":{"role":"user","content":"<command-message>just-this</command-message>"},"uuid":"u1"}"#;
        assert!(parse_transcript_line(line).is_empty());
    }

    #[test]
    fn transcript_user_system_reminder_injection_is_filtered() {
        // Verun's harness (and /loop, tool-result post-instructions, etc.)
        // injects <system-reminder> blocks as fake user messages to nudge
        // the model. They're scaffolding, not user-facing content.
        let line = r#"{"type":"user","message":{"role":"user","content":"<system-reminder>Respond with just the action or changes and without a thinking block, unless this is a redesign or requires fresh reasoning.</system-reminder>"},"uuid":"u1"}"#;
        assert!(parse_transcript_line(line).is_empty());
    }

    #[test]
    fn transcript_user_skill_body_injection_is_filtered() {
        // Skills (slash commands with a markdown body) inject the body as
        // its own user message starting with "Base directory for this
        // skill: <path>". Native Claude TUI hides this; we do the same.
        let line = r#"{"type":"user","message":{"role":"user","content":"Base directory for this skill: /Users/x/.claude/skills/adapt\n\nAdapt existing designs ..."},"uuid":"u1"}"#;
        assert!(parse_transcript_line(line).is_empty());
    }

    #[test]
    fn transcript_user_bare_local_command_stdout_envelope_is_filtered() {
        // Some commands (subsequent /model invocations, etc.) emit just the
        // stdout block with no caveat or command-name preamble. Same family
        // of TUI scaffolding - filter it too.
        let line = r#"{"type":"user","message":{"role":"user","content":"<local-command-stdout>Set model to Haiku 4.5</local-command-stdout>"},"uuid":"u1"}"#;
        assert!(parse_transcript_line(line).is_empty());
    }

    #[test]
    fn transcript_user_command_envelope_in_array_form_also_transforms() {
        let line = r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"<command-name>/exit</command-name>\n<command-args></command-args>"}]},"uuid":"u1"}"#;
        let items = parse_transcript_line(line);
        match items.as_slice() {
            [OutputItem::TranscriptUserMessage { text, .. }] => assert_eq!(text, "/exit"),
            other => panic!("got {other:?}"),
        }
    }

    #[test]
    fn transcript_user_normal_text_with_xml_lookalike_in_middle_still_renders() {
        // Only filter when the envelope marker is at the *start* of the
        // text, so a real user message that happens to discuss the syntax
        // (e.g. a question about `<command-name>` tags) is still shown.
        let line = r#"{"type":"user","message":{"role":"user","content":"how do i write <command-name>foo</command-name>?"},"uuid":"u1"}"#;
        let items = parse_transcript_line(line);
        match items.as_slice() {
            [OutputItem::TranscriptUserMessage { text, .. }] => assert!(text.contains("how do i write")),
            other => panic!("expected UserMessage, got {other:?}"),
        }
    }

    #[test]
    fn transcript_user_tool_result_string_content() {
        let line = r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"tu_1","type":"tool_result","content":"file1.txt\nfile2.txt","is_error":false}]},"uuid":"u1"}"#;
        let items = parse_transcript_line(line);
        match items.as_slice() {
            [OutputItem::ToolResult { text, is_error, tool_use_id }] => {
                assert_eq!(tool_use_id.as_deref(), Some("tu_1"));
                assert_eq!(text, "file1.txt\nfile2.txt");
                assert!(!is_error);
            }
            other => panic!("unexpected items: {other:?}"),
        }
    }

    #[test]
    fn transcript_user_tool_result_array_content_with_error() {
        let line = r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"tu_1","type":"tool_result","content":[{"type":"text","text":"permission denied"}],"is_error":true}]},"uuid":"u1"}"#;
        let items = parse_transcript_line(line);
        match items.as_slice() {
            [OutputItem::ToolResult { text, is_error, .. }] => {
                assert_eq!(text, "permission denied");
                assert!(*is_error);
            }
            other => panic!("unexpected items: {other:?}"),
        }
    }

    #[test]
    fn transcript_assistant_text_becomes_text_item() {
        let line = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Hi there!"}]},"uuid":"a1"}"#;
        let items = parse_transcript_line(line);
        match items.as_slice() {
            [OutputItem::Text { text }] => assert_eq!(text, "Hi there!"),
            other => panic!("unexpected items: {other:?}"),
        }
    }

    #[test]
    fn transcript_assistant_thinking_becomes_thinking_item_nonempty_only() {
        let empty = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"thinking","thinking":"","signature":"sig"}]},"uuid":"a1"}"#;
        assert!(parse_transcript_line(empty).is_empty());
        let full = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"thinking","thinking":"let me reason","signature":"sig"}]},"uuid":"a2"}"#;
        match parse_transcript_line(full).as_slice() {
            [OutputItem::Thinking { text }] => assert_eq!(text, "let me reason"),
            other => panic!("unexpected items: {other:?}"),
        }
    }

    #[test]
    fn transcript_assistant_tool_use_becomes_tool_start() {
        let line = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"tu_1","name":"Bash","input":{"command":"ls","description":"List files"}}]},"uuid":"a1"}"#;
        match parse_transcript_line(line).as_slice() {
            [OutputItem::ToolStart { tool, input, id }] => {
                assert_eq!(id.as_deref(), Some("tu_1"));
                assert_eq!(tool, "Bash");
                assert!(input.contains("\"command\""));
                assert!(input.contains("\"ls\""));
            }
            other => panic!("unexpected items: {other:?}"),
        }
    }

    #[test]
    fn transcript_assistant_empty_tool_use_input_yields_empty_string() {
        let line = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"tu_1","name":"NoArg","input":{}}]},"uuid":"a1"}"#;
        match parse_transcript_line(line).as_slice() {
            [OutputItem::ToolStart { tool, input, .. }] => {
                assert_eq!(tool, "NoArg");
                assert_eq!(input, "");
            }
            other => panic!("unexpected items: {other:?}"),
        }
    }

    #[test]
    fn transcript_assistant_multiple_blocks_in_order() {
        let line = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"thinking","thinking":"hm","signature":"s"},{"type":"text","text":"running tool"},{"type":"tool_use","id":"tu_1","name":"Bash","input":{"command":"ls"}}]},"uuid":"a1"}"#;
        let items = parse_transcript_line(line);
        assert_eq!(items.len(), 3);
        assert!(matches!(&items[0], OutputItem::Thinking { text } if text == "hm"));
        assert!(matches!(&items[1], OutputItem::Text { text } if text == "running tool"));
        assert!(matches!(&items[2], OutputItem::ToolStart { tool, .. } if tool == "Bash"));
    }

    #[test]
    fn transcript_user_image_block_yields_attachment_item() {
        // Claude writes pasted images as content blocks of type=image with a
        // base64 data URL inline. The terminal-mode parser must surface those
        // so the driver can write them to the blob store alongside the text.
        let line = r#"{"type":"user","message":{"role":"user","content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":"iVBORw0KGgo="}}]},"uuid":"u1"}"#;
        let items = parse_transcript_line(line);
        match items.as_slice() {
            [OutputItem::UserAttachment { mime, data_b64 }] => {
                assert_eq!(mime, "image/png");
                assert_eq!(data_b64, "iVBORw0KGgo=");
            }
            other => panic!("unexpected items: {other:?}"),
        }
    }

    #[test]
    fn transcript_user_text_and_image_block_yields_both_items_in_order() {
        let line = r#"{"type":"user","message":{"role":"user","content":[{"type":"image","source":{"type":"base64","media_type":"image/jpeg","data":"AAAA"}},{"text":"check this","type":"text"}]},"uuid":"u1"}"#;
        let items = parse_transcript_line(line);
        assert_eq!(items.len(), 2, "items: {items:#?}");
        assert!(
            matches!(&items[0], OutputItem::UserAttachment { mime, data_b64 } if mime == "image/jpeg" && data_b64 == "AAAA")
        );
        assert!(matches!(&items[1], OutputItem::TranscriptUserMessage { text, .. } if text == "check this"));
    }

    #[test]
    fn transcript_user_image_block_skipped_when_data_missing_or_empty() {
        // Malformed: missing source.data — drop silently so the rest of the
        // line still flows through.
        let no_data = r#"{"type":"user","message":{"role":"user","content":[{"type":"image","source":{"type":"base64","media_type":"image/png"}}]},"uuid":"u1"}"#;
        assert!(parse_transcript_line(no_data).is_empty());
        let empty_data = r#"{"type":"user","message":{"role":"user","content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":""}}]},"uuid":"u1"}"#;
        assert!(parse_transcript_line(empty_data).is_empty());
    }

    #[test]
    fn transcript_user_image_block_defaults_mime_when_missing() {
        // We've seen older transcript lines omit `media_type`. Falling back to
        // application/octet-stream keeps the blob round-trippable even if the
        // chat UI's image-only filter ends up dropping it.
        let line = r#"{"type":"user","message":{"role":"user","content":[{"type":"image","source":{"type":"base64","data":"AAAA"}}]},"uuid":"u1"}"#;
        match parse_transcript_line(line).as_slice() {
            [OutputItem::UserAttachment { mime, data_b64 }] => {
                assert_eq!(mime, "application/octet-stream");
                assert_eq!(data_b64, "AAAA");
            }
            other => panic!("unexpected items: {other:?}"),
        }
    }

    #[test]
    fn transcript_fixture_file_end_to_end() {
        let fixture = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/claude_jsonl/sample.jsonl"
        ))
        .expect("fixture file should be readable");

        let mut items = Vec::new();
        for line in fixture.lines() {
            items.extend(parse_transcript_line(line));
        }

        // The fixture produces 6 items: user prompt, thinking, assistant text,
        // tool_use, tool_result (string), tool_result (array, error). The
        // remaining 6 lines (queue-operation, 3 attachments, ai-title,
        // last-prompt) are all bookkeeping and produce nothing.
        assert_eq!(items.len(), 6, "items: {items:#?}");
        assert!(matches!(&items[0], OutputItem::TranscriptUserMessage { text, .. } if text == "hello claude"));
        assert!(
            matches!(&items[1], OutputItem::Thinking { text } if text == "let me think about this")
        );
        assert!(matches!(&items[2], OutputItem::Text { text } if text.starts_with("Hi!")));
        assert!(matches!(&items[3], OutputItem::ToolStart { tool, .. } if tool == "Bash"));
        assert!(
            matches!(&items[4], OutputItem::ToolResult { text, is_error, .. } if text.contains("file1.txt") && !is_error)
        );
        assert!(
            matches!(&items[5], OutputItem::ToolResult { text, is_error, .. } if text == "permission denied" && *is_error)
        );
    }
}
