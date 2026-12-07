//! Claude Code sessions started outside Verun (plain `claude` in a terminal)
//! for a task's folder, so they can be continued inside Verun.
use serde::Serialize;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, serde::Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct OutsideSession {
    pub agent_type: String,
    pub resume_id: String,
    pub title: String,
    pub updated_at: i64,
    /// Folder the session ran in; differs from the task's when it ran in the repo root.
    pub source_cwd: String,
    pub account_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SessionLookupResult {
    #[serde(rename_all = "camelCase")]
    VerunTask {
        task: Box<crate::db::Task>,
        session_id: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    VerunSession {
        task: Box<crate::db::Task>,
        session: Box<crate::db::Session>,
    },
    #[serde(rename_all = "camelCase")]
    OutsideSession {
        session: Box<OutsideSession>,
        matched_project_id: Option<String>,
    },
    NotFound,
}

#[derive(Clone, Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportSessionByIdInput {
    pub resume_id: String,
    pub agent_type: String,
    pub title: Option<String>,
    pub account_id: Option<String>,
    pub target_task_id: Option<String>,
    pub project_id: Option<String>,
    pub base_branch: Option<String>,
    pub directory: Option<String>,
}

/// List resumable sessions in one Claude projects folder, skipping ids Verun already tracks.
pub fn scan_claude_dir(
    dir: &Path,
    known: &HashSet<String>,
    source_cwd: &str,
    account_id: Option<&str>,
) -> Vec<OutsideSession> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(id) = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_suffix(".jsonl"))
        else {
            continue;
        };
        if uuid::Uuid::parse_str(id).is_err() || known.contains(id) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Some(title) = transcript_title(&text) else {
            continue;
        };
        let updated_at = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        found.push(OutsideSession {
            agent_type: "claude".into(),
            resume_id: id.to_string(),
            title,
            updated_at,
            source_cwd: source_cwd.to_string(),
            account_id: account_id.map(str::to_string),
        });
    }
    found
}

/// A summary if Claude wrote one, else the first real prompt. `None` when the
/// transcript has no user prompt at all (nothing to continue).
fn transcript_title(text: &str) -> Option<String> {
    let mut summary = None;
    let mut first_prompt = None;
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        match v["type"].as_str() {
            Some("summary") if summary.is_none() => {
                summary = v["summary"].as_str().map(str::to_string);
            }
            Some("user") if first_prompt.is_none() && v["isMeta"] != true => {
                let content = &v["message"]["content"];
                let text = content.as_str().map(str::to_string).or_else(|| {
                    content.as_array().and_then(|parts| {
                        parts
                            .iter()
                            .find(|p| p["type"] == "text")
                            .and_then(|p| p["text"].as_str())
                            .map(str::to_string)
                    })
                });
                // Slash commands and hook output are wrapped in <tags>; they aren't prompts.
                if let Some(t) = text.map(|t| t.trim().to_string()) {
                    if !t.is_empty() && !t.starts_with('<') {
                        first_prompt = Some(t);
                    }
                }
            }
            _ => {}
        }
    }
    let has_prompt = first_prompt.is_some() || text.lines().any(|l| l.contains("\"type\":\"user\""));
    if !has_prompt {
        return None;
    }
    let title = summary.or(first_prompt)?;
    let line = title.lines().next().unwrap_or("").trim();
    Some(line.chars().take(80).collect())
}

/// Make the transcript resumable from `to_cwd` and return its conversation as chat items.
pub fn adopt_claude_transcript(
    home: &crate::claude_home::ClaudeHome,
    from_cwd: &Path,
    to_cwd: &Path,
    resume_id: &str,
) -> Result<Vec<crate::stream::OutputItem>, String> {
    uuid::Uuid::parse_str(resume_id).map_err(|_| "Not a Claude session id".to_string())?;
    let source = crate::claude_home::transcript_in(&home.projects_dir(from_cwd), resume_id);
    let text = std::fs::read_to_string(&source)
        .map_err(|e| format!("Can't read the session transcript: {e}"))?;
    if from_cwd != to_cwd {
        // Claude resumes only transcripts filed under the current folder.
        let dest_dir = home.projects_dir(to_cwd);
        std::fs::create_dir_all(&dest_dir).map_err(|e| e.to_string())?;
        let dest = crate::claude_home::transcript_in(&dest_dir, resume_id);
        if !dest.exists() {
            std::fs::copy(&source, &dest).map_err(|e| format!("Can't copy the transcript: {e}"))?;
        }
    }
    Ok(text
        .lines()
        .flat_map(crate::claude_jsonl::parse_transcript_line)
        .collect())
}

/// Folders whose outside sessions belong to a task: its own, and for a worktree
/// task also the project's main checkout, where `claude` is usually run by hand.
fn task_folders(task: &crate::db::Task, project: &crate::db::Project) -> Vec<String> {
    let mut folders = vec![task.worktree_path.clone()];
    if project.repo_path != task.worktree_path {
        folders.push(project.repo_path.clone());
    }
    folders
}

async fn claude_homes(
    pool: &sqlx::SqlitePool,
) -> Vec<(Option<String>, crate::claude_home::ClaudeHome)> {
    let mut homes = Vec::new();
    if let Some(home) = crate::claude_home::process_default() {
        homes.push((None, home));
    }
    for account in crate::db::list_accounts(pool).await.unwrap_or_default() {
        if account.agent_type == "claude" && account.removed_at.is_none() {
            if let Ok(home) = crate::claude_home::for_account(pool, Some(&account.id)).await {
                homes.push((Some(account.id), home));
            }
        }
    }
    homes
}

async fn task_and_project(
    pool: &sqlx::SqlitePool,
    task_id: &str,
) -> Result<(crate::db::Task, crate::db::Project), String> {
    let task = crate::db::get_task(pool, task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;
    let project = crate::db::get_project(pool, &task.project_id)
        .await?
        .ok_or_else(|| format!("Project {} not found", task.project_id))?;
    Ok((task, project))
}

/// Newest first, across the Default and added Claude accounts.
pub async fn list_for_task(
    pool: &sqlx::SqlitePool,
    task_id: &str,
) -> Result<Vec<OutsideSession>, String> {
    let (task, project) = task_and_project(pool, task_id).await?;
    let known: HashSet<String> = crate::db::list_resume_session_ids(pool)
        .await?
        .into_iter()
        .collect();
    let homes = claude_homes(pool).await;
    let folders = task_folders(&task, &project);
    let mut found = tokio::task::spawn_blocking(move || {
        let mut found = Vec::new();
        for (account, home) in &homes {
            for folder in &folders {
                let dir = home.projects_dir(Path::new(folder));
                found.extend(scan_claude_dir(&dir, &known, folder, account.as_deref()));
            }
        }
        found
    })
    .await
    .map_err(|e| e.to_string())?;
    found.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    found.dedup_by(|a, b| a.resume_id == b.resume_id);
    found.truncate(50);
    Ok(found)
}

/// Continue an outside session as a new Verun session in the task, with its history.
pub async fn adopt(
    app: &tauri::AppHandle,
    pool: &sqlx::SqlitePool,
    db_tx: &crate::db::DbWriteTx,
    task_id: &str,
    session: &OutsideSession,
) -> Result<crate::db::Session, String> {
    use tauri::{Emitter, Manager};
    let (task, project) = task_and_project(pool, task_id).await?;
    // Only the folders this task owns; never an arbitrary path from the UI.
    if !task_folders(&task, &project).contains(&session.source_cwd) {
        return Err("That session isn't from this task's folders".into());
    }
    let home = crate::claude_home::for_account(pool, session.account_id.as_deref()).await?;
    let (from, to, id) = (
        session.source_cwd.clone(),
        task.worktree_path.clone(),
        session.resume_id.clone(),
    );
    let items = tokio::task::spawn_blocking(move || {
        adopt_claude_transcript(&home, Path::new(&from), Path::new(&to), &id)
    })
    .await
    .map_err(|e| e.to_string())??;
    let now = crate::task::epoch_ms();
    let mut created = crate::task::new_session(
        task.id.clone(),
        "claude".into(),
        None,
        session.account_id.clone(),
    );
    created.resume_session_id = Some(session.resume_id.clone());
    created.name = Some(session.title.clone());
    let data_dir = app.state::<crate::blob::AppDataDir>().0.clone();
    let lines = crate::claude_terminal::build_persist_lines(
        pool,
        &data_dir,
        crate::claude_terminal::partition_tail_batch(&items),
    )
    .await;
    let (done, received) = tokio::sync::oneshot::channel();
    db_tx
        .send(crate::db::DbWrite::InsertSessionWithLines {
            session: Box::new(created.clone()),
            lines: lines.into_iter().map(|l| (l, now)).collect(),
            done,
        })
        .await
        .map_err(|e| e.to_string())?;
    received.await.map_err(|e| e.to_string())??;
    let _ = app.emit("session-created", &created);
    Ok(created)
}

fn file_mtime_ms(path: &Path) -> i64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn transcript_cwd(text: &str) -> Option<String> {
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if let Some(cwd) = v["cwd"].as_str().filter(|s| !s.trim().is_empty()) {
            return Some(cwd.to_string());
        }
    }
    None
}

/// Find a Claude JSONL transcript anywhere under `<home>/projects/*/<id>.jsonl`.
pub fn find_claude_session_in_home(
    home: &crate::claude_home::ClaudeHome,
    id: &str,
    account_id: Option<&str>,
) -> Option<(OutsideSession, PathBuf)> {
    if uuid::Uuid::parse_str(id).is_err() {
        return None;
    }
    let projects_root = home.root().join("projects");
    let entries = std::fs::read_dir(projects_root).ok()?;
    let target_name = format!("{id}.jsonl");
    for entry in entries.flatten() {
        let candidate = entry.path().join(&target_name);
        if !candidate.is_file() {
            continue;
        }
        let text = std::fs::read_to_string(&candidate).ok()?;
        let title = transcript_title(&text).unwrap_or_else(|| "Claude session".into());
        let source_cwd = transcript_cwd(&text).unwrap_or_default();
        return Some((
            OutsideSession {
                agent_type: "claude".into(),
                resume_id: id.to_string(),
                title,
                updated_at: file_mtime_ms(&candidate),
                source_cwd,
                account_id: account_id.map(str::to_string),
            },
            candidate,
        ));
    }
    None
}

fn parse_codex_rollout(path: &Path, id: &str, account_id: Option<&str>) -> Option<OutsideSession> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut cwd = String::new();
    let mut title: Option<String> = None;
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if v["type"] == "session_meta" && cwd.is_empty() {
            if let Some(c) = v["payload"]["cwd"].as_str() {
                cwd = c.to_string();
            }
        } else if title.is_none()
            && v["type"] == "response_item"
            && v["payload"]["type"] == "message"
            && v["payload"]["role"] == "user"
        {
            if let Some(parts) = v["payload"]["content"].as_array() {
                if let Some(t) = parts
                    .iter()
                    .find_map(|p| p["text"].as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.starts_with('<'))
                {
                    let first_line = t.lines().next().unwrap_or("").trim();
                    title = Some(first_line.chars().take(80).collect());
                }
            }
        }
        if !cwd.is_empty() && title.is_some() {
            break;
        }
    }
    Some(OutsideSession {
        agent_type: "codex".into(),
        resume_id: id.to_string(),
        title: title.unwrap_or_else(|| "Codex session".into()),
        updated_at: file_mtime_ms(path),
        source_cwd: cwd,
        account_id: account_id.map(str::to_string),
    })
}

/// Find a Codex rollout JSONL file under `<codex_home>/sessions/**` whose name ends with `{id}.jsonl`.
pub fn find_codex_session_in_home(
    codex_home: &Path,
    id: &str,
    account_id: Option<&str>,
) -> Option<OutsideSession> {
    if id.is_empty() || id.contains('/') || id.contains('\\') || id.contains("..") {
        return None;
    }
    let sessions_root = codex_home.join("sessions");
    if !sessions_root.is_dir() {
        return None;
    }
    let exact = format!("{id}.jsonl");
    let suffix = format!("-{id}.jsonl");
    let mut stack = vec![sessions_root];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if name == exact || name.ends_with(&suffix) {
                    if let Some(found) = parse_codex_rollout(&path, id, account_id) {
                        return Some(found);
                    }
                }
            }
        }
    }
    None
}

async fn codex_homes(pool: &sqlx::SqlitePool) -> Vec<(Option<String>, PathBuf)> {
    let mut homes = Vec::new();
    let default_home = std::env::var_os("CODEX_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".codex"))
        });
    if let Some(h) = default_home {
        homes.push((None, h));
    }
    for account in crate::db::list_accounts(pool).await.unwrap_or_default() {
        if account.agent_type == "codex" && account.removed_at.is_none() {
            homes.push((Some(account.id), PathBuf::from(account.config_dir)));
        }
    }
    homes
}

/// Best matching project id for a session's working directory (longest path-boundary match).
pub fn match_project_for_cwd(projects: &[crate::db::Project], cwd: &str) -> Option<String> {
    if cwd.trim().is_empty() {
        return None;
    }
    let target = Path::new(cwd);
    projects
        .iter()
        .filter(|p| {
            let repo = Path::new(&p.repo_path);
            target == repo || target.starts_with(repo)
        })
        .max_by_key(|p| p.repo_path.len())
        .map(|p| p.id.clone())
}

/// Auto-lookup an ID across Verun tasks, Verun sessions (id or resume_session_id),
/// and local Claude / Codex session files on disk.
pub async fn lookup_by_id(
    pool: &sqlx::SqlitePool,
    raw_id: &str,
) -> Result<SessionLookupResult, String> {
    let id = raw_id.trim();
    if id.is_empty() {
        return Ok(SessionLookupResult::NotFound);
    }

    if let Some(session) = crate::db::find_session_by_any_id(pool, id).await? {
        if let Some(task) = crate::db::get_task(pool, &session.task_id).await? {
            return Ok(SessionLookupResult::VerunSession {
                task: Box::new(task),
                session: Box::new(session),
            });
        }
    }

    if let Some(task) = crate::db::get_task(pool, id).await? {
        let session_id = crate::db::latest_session_for_task(pool, &task.id)
            .await?
            .map(|s| s.id);
        return Ok(SessionLookupResult::VerunTask {
            task: Box::new(task),
            session_id,
        });
    }

    let claude = claude_homes(pool).await;
    let codex = codex_homes(pool).await;
    let id_owned = id.to_string();
    let found = tokio::task::spawn_blocking(move || {
        for (account, home) in &claude {
            if let Some((session, _)) =
                find_claude_session_in_home(home, &id_owned, account.as_deref())
            {
                return Some(session);
            }
        }
        for (account, home) in &codex {
            if let Some(session) = find_codex_session_in_home(home, &id_owned, account.as_deref()) {
                return Some(session);
            }
        }
        None
    })
    .await
    .map_err(|e| e.to_string())?;

    if let Some(session) = found {
        let projects = crate::db::list_projects(pool).await.unwrap_or_default();
        let matched_project_id = match_project_for_cwd(&projects, &session.source_cwd);
        return Ok(SessionLookupResult::OutsideSession {
            session: Box::new(session),
            matched_project_id,
        });
    }

    Ok(SessionLookupResult::NotFound)
}

fn copy_claude_transcript_from_file(
    source: &Path,
    home: &crate::claude_home::ClaudeHome,
    to_cwd: &Path,
    resume_id: &str,
) -> Result<Vec<crate::stream::OutputItem>, String> {
    let text = std::fs::read_to_string(source)
        .map_err(|e| format!("Can't read the session transcript: {e}"))?;
    let dest_dir = home.projects_dir(to_cwd);
    std::fs::create_dir_all(&dest_dir).map_err(|e| e.to_string())?;
    let dest = crate::claude_home::transcript_in(&dest_dir, resume_id);
    if source != dest && !dest.exists() {
        std::fs::copy(source, &dest).map_err(|e| format!("Can't copy the transcript: {e}"))?;
    }
    Ok(text
        .lines()
        .flat_map(crate::claude_jsonl::parse_transcript_line)
        .collect())
}

/// Import any session by ID either into an existing task (`target_task_id`)
/// or into a newly created task in `project_id`.
#[allow(clippy::too_many_arguments)]
pub async fn import_by_id(
    app: &tauri::AppHandle,
    pool: &sqlx::SqlitePool,
    db_tx: &crate::db::DbWriteTx,
    pty_map: &crate::pty::ActivePtyMap,
    hook_pty_map: &crate::task::HookPtyMap,
    setup_in_progress: &crate::task::SetupInProgress,
    input: ImportSessionByIdInput,
) -> Result<(crate::db::Task, crate::db::Session), String> {
    use tauri::{Emitter, Manager};

    let resume_id = input.resume_id.trim().to_string();
    if resume_id.is_empty() {
        return Err("Session ID cannot be empty".into());
    }
    let agent_type = input.agent_type.trim().to_string();
    if agent_type.is_empty() {
        return Err("Agent type is required".into());
    }

    // If this session is Claude and its JSONL exists on disk, find it up front
    // so we can copy the transcript and hydrate history regardless of source cwd.
    let claude_match: Option<(OutsideSession, PathBuf, crate::claude_home::ClaudeHome)> =
        if agent_type == "claude" {
            let homes = claude_homes(pool).await;
            let preferred = input.account_id.clone();
            let rid = resume_id.clone();
            tokio::task::spawn_blocking(move || {
                // Check preferred account first, then all others.
                let mut ordered = homes;
                ordered.sort_by_key(|(acc, _)| if *acc == preferred { 0 } else { 1 });
                for (acc, home) in ordered {
                    if let Some((sess, path)) =
                        find_claude_session_in_home(&home, &rid, acc.as_deref())
                    {
                        return Some((sess, path, home));
                    }
                }
                None
            })
            .await
            .map_err(|e| e.to_string())?
        } else {
            None
        };

    let resolved_account_id = input
        .account_id
        .clone()
        .or_else(|| claude_match.as_ref().and_then(|(s, _, _)| s.account_id.clone()));
    let resolved_title = input
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| claude_match.as_ref().map(|(s, _, _)| s.title.clone()));

    let data_dir = app.state::<crate::blob::AppDataDir>().0.clone();

    // Case A: Import into an existing task
    if let Some(task_id) = input.target_task_id.as_deref() {
        let (task, _) = task_and_project(pool, task_id).await?;
        let items = if let Some((_, source_path, home)) = claude_match {
            let to_cwd = PathBuf::from(&task.worktree_path);
            let rid = resume_id.clone();
            tokio::task::spawn_blocking(move || {
                copy_claude_transcript_from_file(&source_path, &home, &to_cwd, &rid)
            })
            .await
            .map_err(|e| e.to_string())??
        } else {
            Vec::new()
        };

        let now = crate::task::epoch_ms();
        let mut created = crate::task::new_session(
            task.id.clone(),
            agent_type,
            None,
            resolved_account_id,
        );
        created.resume_session_id = Some(resume_id);
        created.name = resolved_title;

        let lines = if items.is_empty() {
            Vec::new()
        } else {
            crate::claude_terminal::build_persist_lines(
                pool,
                &data_dir,
                crate::claude_terminal::partition_tail_batch(&items),
            )
            .await
        };

        let (done, received) = tokio::sync::oneshot::channel();
        db_tx
            .send(crate::db::DbWrite::InsertSessionWithLines {
                session: Box::new(created.clone()),
                lines: lines.into_iter().map(|l| (l, now)).collect(),
                done,
            })
            .await
            .map_err(|e| e.to_string())?;
        received.await.map_err(|e| e.to_string())??;
        let _ = app.emit("session-created", &created);
        return Ok((task, created));
    }

    // Case B: Create a new task in project_id and import the session into it
    let project_id = input
        .project_id
        .ok_or_else(|| "Select a project to import this session into".to_string())?;
    let project = crate::db::get_project(pool, &project_id)
        .await?
        .ok_or_else(|| format!("Project {project_id} not found"))?;
    let existing_directory = input.directory.is_some();
    let hook = if existing_directory {
        ""
    } else {
        project.setup_hook.as_str()
    };
    let setup_env = crate::task::hook_account_env(app, &project.id, hook).await?;
    let port_offset = crate::db::next_port_offset(pool, &project.id).await?;
    let task_id = uuid::Uuid::new_v4().to_string();
    let base_branch = input
        .base_branch
        .filter(|b| !b.trim().is_empty())
        .unwrap_or_else(|| project.base_branch.clone());

    let (worktree_path, branch, is_git) = if let Some(dir_path) = input.directory {
        let info =
            tokio::task::spawn_blocking(move || crate::workspace::inspect_directory(&dir_path))
                .await
                .map_err(|e| e.to_string())??;
        (info.path, info.branch, info.is_git)
    } else {
        let rp = project.repo_path.clone();
        let br = crate::task::generate_branch_name(&rp);
        let br_clone = br.clone();
        let bb = base_branch;
        let path =
            tokio::task::spawn_blocking(move || crate::worktree::create_worktree(&rp, &br_clone, &bb))
                .await
                .map_err(|e| format!("Join error: {e}"))??;
        (path, br, true)
    };

    #[cfg(unix)]
    {
        let socket_path = crate::mcp::socket_path(&data_dir);
        if let Ok(relay) = crate::mcp::relay_binary_path() {
            let _ = crate::mcp::write_verun_mcp_config(&data_dir, &task_id, &socket_path, &relay);
            let _ = crate::mcp::pre_approve_verun_in_claude_settings(Path::new(&worktree_path));
        }
    }

    let items = if let Some((_, source_path, home)) = claude_match {
        let to_cwd = PathBuf::from(&worktree_path);
        let rid = resume_id.clone();
        tokio::task::spawn_blocking(move || {
            copy_claude_transcript_from_file(&source_path, &home, &to_cwd, &rid)
        })
        .await
        .map_err(|e| e.to_string())??
    } else {
        Vec::new()
    };

    let now = crate::task::epoch_ms();
    let task = crate::db::Task {
        id: task_id.clone(),
        project_id: project.id.clone(),
        name: resolved_title.clone(),
        worktree_path: worktree_path.clone(),
        branch,
        created_at: now,
        merge_base_sha: None,
        port_offset,
        archived: false,
        archived_at: None,
        last_commit_message: None,
        parent_task_id: None,
        agent_type: agent_type.clone(),
        last_pushed_sha: None,
        existing_directory,
        is_git,
    };

    let mut session = crate::task::new_session(
        task.id.clone(),
        agent_type,
        None,
        resolved_account_id,
    );
    session.resume_session_id = Some(resume_id);
    session.name = resolved_title;

    let lines = if items.is_empty() {
        Vec::new()
    } else {
        crate::claude_terminal::build_persist_lines(
            pool,
            &data_dir,
            crate::claude_terminal::partition_tail_batch(&items),
        )
        .await
    };

    let (done, ready) = tokio::sync::oneshot::channel();
    db_tx
        .send(crate::db::DbWrite::InsertTaskWithSession {
            task: Box::new(task.clone()),
            session: Box::new(session.clone()),
            lines: lines.into_iter().map(|l| (l, now)).collect(),
            done,
        })
        .await
        .map_err(|e| e.to_string())?;
    ready.await.map_err(|e| e.to_string())??;

    if !existing_directory {
        crate::task::spawn_setup_hook(
            app,
            pty_map,
            hook_pty_map,
            setup_in_progress,
            &task.id,
            &task.worktree_path,
            &project.setup_hook,
            task.port_offset,
            &project.repo_path,
            setup_env,
        );
    }

    let _ = app.emit(
        "task-created",
        serde_json::json!({ "taskId": task.id, "projectId": task.project_id }),
    );
    let _ = app.emit("session-created", &session);
    Ok((task, session))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude_home::ClaudeHome;
    use std::fs;

    const A: &str = "11111111-1111-4111-8111-111111111111";
    const B: &str = "22222222-2222-4222-8222-222222222222";
    const C: &str = "33333333-3333-4333-8333-333333333333";

    fn user(text: &str) -> String {
        serde_json::json!({"type":"user","message":{"role":"user","content":text},"sessionId":A}).to_string()
    }
    fn assistant(text: &str) -> String {
        serde_json::json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":text}]},"sessionId":A}).to_string()
    }

    #[test]
    fn lists_unknown_sessions_with_a_readable_title_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(format!("{A}.jsonl")), [user("<command-name>/clear</command-name>"), user("Fix the flaky login test"), assistant("On it")].join("\n")).unwrap();
        let summary = serde_json::json!({"type":"summary","summary":"Login test cleanup"}).to_string();
        fs::write(dir.path().join(format!("{B}.jsonl")), [summary, user("hello")].join("\n")).unwrap();
        // Already tracked by Verun, and one with no user message: both hidden.
        fs::write(dir.path().join(format!("{C}.jsonl")), user("tracked")).unwrap();
        fs::write(dir.path().join("44444444-4444-4444-8444-444444444444.jsonl"), assistant("no prompt")).unwrap();
        fs::write(dir.path().join("notes.txt"), "x").unwrap();

        let known = HashSet::from([C.to_string()]);
        let mut found = scan_claude_dir(dir.path(), &known, "/repo", Some("acct"));
        found.sort_by(|a, b| a.resume_id.cmp(&b.resume_id));
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].title, "Fix the flaky login test");
        assert_eq!(found[1].title, "Login test cleanup");
        assert_eq!(found[0].source_cwd, "/repo");
        assert_eq!(found[0].account_id.as_deref(), Some("acct"));
        assert_eq!(found[0].agent_type, "claude");
    }

    #[test]
    fn missing_folder_lists_nothing() {
        let dir = tempfile::tempdir().unwrap();
        assert!(scan_claude_dir(&dir.path().join("nope"), &HashSet::new(), "/repo", None).is_empty());
    }

    #[test]
    fn adopting_from_the_repo_root_copies_the_transcript_into_the_task_folder() {
        let root = tempfile::tempdir().unwrap();
        let home = ClaudeHome::for_config_dir(root.path().join(".claude"));
        let (repo, wt) = (root.path().join("repo"), root.path().join("wt"));
        let src = home.projects_dir(&repo);
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join(format!("{A}.jsonl")), [user("Fix it"), assistant("Done")].join("\n")).unwrap();

        let items = adopt_claude_transcript(&home, &repo, &wt, A).unwrap();
        assert!(!items.is_empty());
        let copied = home.projects_dir(&wt).join(format!("{A}.jsonl"));
        assert!(copied.exists(), "transcript must be resumable from the task folder");
        assert!(src.join(format!("{A}.jsonl")).exists(), "the original stays put");
    }

    #[test]
    fn adopting_in_place_needs_no_copy_and_rejects_bad_ids() {
        let root = tempfile::tempdir().unwrap();
        let home = ClaudeHome::for_config_dir(root.path().join(".claude"));
        let repo = root.path().join("repo");
        fs::create_dir_all(home.projects_dir(&repo)).unwrap();
        fs::write(home.projects_dir(&repo).join(format!("{A}.jsonl")), user("Hi")).unwrap();
        assert!(adopt_claude_transcript(&home, &repo, &repo, A).is_ok());
        assert!(adopt_claude_transcript(&home, &repo, &repo, "../../etc/passwd").is_err());
    }

    #[test]
    fn finds_claude_session_anywhere_under_projects_and_reads_cwd() {
        let root = tempfile::tempdir().unwrap();
        let home = ClaudeHome::for_config_dir(root.path().join(".claude"));
        let slug_dir = home.root().join("projects").join("-Users-me-verun");
        fs::create_dir_all(&slug_dir).unwrap();
        let line = serde_json::json!({
            "type": "user",
            "cwd": "/Users/me/verun",
            "message": {"role": "user", "content": "Investigate memory leak"},
            "sessionId": A
        })
        .to_string();
        fs::write(slug_dir.join(format!("{A}.jsonl")), line).unwrap();

        let (found, path) = find_claude_session_in_home(&home, A, Some("acct-1")).unwrap();
        assert_eq!(found.agent_type, "claude");
        assert_eq!(found.resume_id, A);
        assert_eq!(found.title, "Investigate memory leak");
        assert_eq!(found.source_cwd, "/Users/me/verun");
        assert_eq!(found.account_id.as_deref(), Some("acct-1"));
        assert_eq!(path, slug_dir.join(format!("{A}.jsonl")));
        assert!(find_claude_session_in_home(&home, "../escape", None).is_none());
    }

    #[test]
    fn finds_codex_session_by_id_under_sessions_tree() {
        let root = tempfile::tempdir().unwrap();
        let day_dir = root.path().join("sessions/2026/12/07");
        fs::create_dir_all(&day_dir).unwrap();
        let meta = serde_json::json!({
            "type": "session_meta",
            "payload": { "id": B, "cwd": "/Users/me/app" }
        })
        .to_string();
        let msg = serde_json::json!({
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [{ "type": "input_text", "text": "Migrate database pool" }]
            }
        })
        .to_string();
        fs::write(
            day_dir.join(format!("rollout-2026-12-07T10-00-00-{B}.jsonl")),
            format!("{meta}\n{msg}\n"),
        )
        .unwrap();

        let found = find_codex_session_in_home(root.path(), B, None).unwrap();
        assert_eq!(found.agent_type, "codex");
        assert_eq!(found.resume_id, B);
        assert_eq!(found.source_cwd, "/Users/me/app");
        assert_eq!(found.title, "Migrate database pool");
    }

    #[test]
    fn match_project_for_cwd_matches_exact_and_nested_paths() {
        let projects = vec![
            crate::db::Project {
                id: "p1".into(),
                name: "verun".into(),
                repo_path: "/Users/me/verun".into(),
                base_branch: "main".into(),
                setup_hook: "".into(),
                destroy_hook: "".into(),
                start_command: "".into(),
                auto_start: false,
                created_at: 1,
                default_agent_type: "claude".into(),
            },
            crate::db::Project {
                id: "p2".into(),
                name: "verun-cloud".into(),
                repo_path: "/Users/me/verun-cloud".into(),
                base_branch: "main".into(),
                setup_hook: "".into(),
                destroy_hook: "".into(),
                start_command: "".into(),
                auto_start: false,
                created_at: 2,
                default_agent_type: "claude".into(),
            },
        ];
        assert_eq!(
            match_project_for_cwd(&projects, "/Users/me/verun/.verun/worktrees/foo").as_deref(),
            Some("p1")
        );
        assert_eq!(
            match_project_for_cwd(&projects, "/Users/me/verun-cloud").as_deref(),
            Some("p2")
        );
        assert_eq!(match_project_for_cwd(&projects, "/other/repo"), None);
    }
}
