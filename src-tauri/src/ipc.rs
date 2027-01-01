use crate::accounts::login::{self as accounts_login, AccountTerminal, AccountTerminalAction};
use crate::accounts::manage::{
    self as accounts_manage, account_user_home, publish_accounts, AccountsSnapshot,
    NewAccountInput, UpdateAccountInput,
};
use crate::accounts::service::resolve_new_session_account;
use crate::accounts::AccountSelection;
use crate::claude_home::{self, ClaudeHome};
use crate::claude_terminal::{self, ClaudeTerminalMap, OpenClaudeTerminalResult};
use crate::companion::relay::RelayClient;
use crate::db::{self, DbWriteTx, OutputLine, Project, Session, Step, Task};
use crate::file_search::{SearchMap, SearchOpts};
use crate::git_ops;
use crate::github;
use crate::github_remote;
use crate::lsp::LspMap;
use crate::pty::{self, ActivePtyMap};
use crate::task::{
    self, ActiveMap, ApprovalResponse, HookPtyMap, PendingApprovalEntry, PendingApprovalMeta,
    PendingApprovals, PendingControlResponses, SetupInProgress,
};
use crate::tsgo_check::TsgoCheckMap;
use crate::watcher::FileWatcherMap;
use crate::worktree;
use serde::Serialize;
use sqlx::sqlite::SqlitePool;
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::task::JoinError;
use uuid::Uuid;

fn flatten_join<T>(result: Result<Result<T, String>, JoinError>) -> Result<T, String> {
    result.map_err(|e| format!("Task join error: {e}"))?
}

fn emit_git_local_changed(app: &AppHandle, task_id: &str) {
    let _ = app.emit(
        "git-local-changed",
        crate::stream::GitStatusChangedEvent {
            task_id: task_id.to_string(),
            remote_likely_changed: false,
        },
    );
}

fn emit_github_remote_invalidated(app: &AppHandle, task_id: &str, scopes: &[&str]) {
    let _ = app.emit(
        "github-remote-invalidated",
        crate::stream::GitHubRemoteInvalidatedEvent {
            task_id: task_id.to_string(),
            scopes: scopes.iter().map(|s| s.to_string()).collect(),
        },
    );
}

fn github_remote_invalidator(app: &AppHandle) -> github_remote::InvalidateFn {
    let app = app.clone();
    Arc::new(move |task_id, scopes| {
        let _ = app.emit(
            "github-remote-invalidated",
            crate::stream::GitHubRemoteInvalidatedEvent { task_id, scopes },
        );
    })
}

fn github_remote_debugger(app: &AppHandle) -> github_remote::DebugFn {
    let app = app.clone();
    Arc::new(move |event| {
        let _ = app.emit("github-remote-debug", event);
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskWithSession {
    pub task: Task,
    pub session: Session,
}

fn epoch_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

// ---------------------------------------------------------------------------
// Projects
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn add_project(
    pool: State<'_, SqlitePool>,
    db_tx: State<'_, DbWriteTx>,
    repo_path: String,
) -> Result<Project, String> {
    add_project_inner(pool.inner(), db_tx.inner(), repo_path).await
}

async fn add_project_inner(
    pool: &SqlitePool,
    db_tx: &DbWriteTx,
    repo_path: String,
) -> Result<Project, String> {
    let (resolved, base_branch) = flatten_join(
        tokio::task::spawn_blocking({
            let rp = repo_path.clone();
            move || {
                let root = worktree::get_repo_root(&rp)?;
                let branch = worktree::detect_base_branch(&root);
                Ok((root, branch))
            }
        })
        .await,
    )?;

    let name = std::path::Path::new(&resolved)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| resolved.clone());

    let existing = db::list_projects(pool).await?;
    if existing.iter().any(|p| p.repo_path == resolved) {
        return Err("Project already added".to_string());
    }

    // Load config from .verun.json if it exists in the repo
    let config_path = format!("{resolved}/.verun.json");
    let (setup_hook, destroy_hook, start_command) =
        task::parse_verun_config_file(&config_path).unwrap_or_default();

    let project = Project {
        id: Uuid::new_v4().to_string(),
        name,
        repo_path: resolved,
        base_branch,
        setup_hook,
        destroy_hook,
        start_command,
        auto_start: false,
        created_at: epoch_ms(),
        default_agent_type: crate::agent::AgentKind::Claude.as_str().to_string(),
    };

    db_tx
        .send(db::DbWrite::InsertProject(project.clone()))
        .await
        .map_err(|e| format!("DB write failed: {e}"))?;

    Ok(project)
}

#[tauri::command]
pub async fn gh_status() -> Result<github::GhStatus, String> {
    tokio::task::spawn_blocking(github::gh_status)
        .await
        .map_err(|e| format!("Task join error: {e}"))
}

#[tauri::command]
pub async fn list_user_github_repos() -> Result<Vec<github::RemoteRepo>, String> {
    flatten_join(tokio::task::spawn_blocking(|| github::list_user_repos(200)).await)
}

#[tauri::command]
pub async fn search_github_repos(query: String) -> Result<Vec<github::RemoteRepo>, String> {
    flatten_join(tokio::task::spawn_blocking(move || github::search_repos(&query)).await)
}

#[tauri::command]
pub async fn fetch_github_repo(name_with_owner: String) -> Result<github::RemoteRepo, String> {
    flatten_join(
        tokio::task::spawn_blocking(move || github::fetch_repo_by_slug(&name_with_owner)).await,
    )
}

#[tauri::command]
pub async fn clone_github_repo_and_add(
    pool: State<'_, SqlitePool>,
    db_tx: State<'_, DbWriteTx>,
    name_with_owner: Option<String>,
    remote_url: Option<String>,
    parent_dir: String,
) -> Result<Project, String> {
    if parent_dir.trim().is_empty() {
        return Err("Choose a destination folder before cloning.".to_string());
    }
    let (final_url, dir_name) = if let Some(nwo) = name_with_owner.as_ref() {
        let nwo = nwo.trim();
        if nwo.is_empty() || !nwo.contains('/') {
            return Err("Invalid repo identifier; expected `owner/repo`.".to_string());
        }
        let dir = nwo.rsplit('/').next().unwrap_or(nwo).to_string();
        // Always clone over HTTPS for GitHub repos. `gh auth login` configures
        // `gh` as a git credential helper for github.com HTTPS URLs, so the
        // user's OAuth token authenticates the clone — no dependency on SSH
        // keys being set up. (Previously we passed `ssh_url`, which fell over
        // with `Permission denied (publickey). … the repository exists.` for
        // users without SSH configured.)
        let url = format!("https://github.com/{nwo}.git");
        (url, dir)
    } else if let Some(url) = remote_url.as_ref() {
        let url = url.trim();
        if url.is_empty() {
            return Err("Enter a Git URL or owner/repo before cloning.".to_string());
        }
        let dir = derive_dir_name_from_url(url);
        (url.to_string(), dir)
    } else {
        return Err("Pick a repository or paste a Git URL before cloning.".to_string());
    };

    let parent = parent_dir.clone();
    let url_for_clone = final_url.clone();
    let dir_for_clone = dir_name.clone();
    let cloned_path = flatten_join(
        tokio::task::spawn_blocking(move || {
            github::clone_repo(&url_for_clone, &parent, &dir_for_clone)
        })
        .await,
    )?;

    add_project_inner(pool.inner(), db_tx.inner(), cloned_path).await
}

fn derive_dir_name_from_url(url: &str) -> String {
    let trimmed = url.trim_end_matches('/').trim_end_matches(".git");
    let last = trimmed.rsplit(['/', ':']).next().unwrap_or(trimmed);
    if last.is_empty() {
        "repo".to_string()
    } else {
        last.to_string()
    }
}

#[tauri::command]
pub async fn list_projects(pool: State<'_, SqlitePool>) -> Result<Vec<Project>, String> {
    db::list_projects(pool.inner()).await
}

/// Resolve local favicons/app icons for the given project repo paths in a
/// single `spawn_blocking` batch, returning `repoPath -> data:<mime>;base64,...`.
#[tauri::command]
pub async fn get_project_favicons(
    repo_paths: Vec<String>,
) -> Result<std::collections::HashMap<String, String>, String> {
    tokio::task::spawn_blocking(move || crate::project_favicon::find_project_favicons(&repo_paths))
        .await
        .map_err(|e| format!("Failed to resolve project favicons: {e}"))
}

#[tauri::command]
pub async fn delete_project(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    db_tx: State<'_, DbWriteTx>,
    active: State<'_, ActiveMap>,
    id: String,
) -> Result<(), String> {
    let project = db::get_project(pool.inner(), &id)
        .await?
        .ok_or_else(|| format!("Project {id} not found"))?;

    let tasks = db::list_tasks_for_project(pool.inner(), &id).await?;
    // The project's accounts, read once for the destroy hook of every task.
    let project_env = task::destroy_hook_account_env(&app, &project, &tasks, false).await;
    for t in &tasks {
        task::delete_task(
            &app,
            pool.inner(),
            db_tx.inner(),
            active.inner(),
            &project.repo_path,
            t,
            &project.destroy_hook,
            &project_env,
            true,
            false,
        )
        .await?;
    }

    db_tx
        .send(db::DbWrite::DeleteProject { id })
        .await
        .map_err(|e| format!("DB write failed: {e}"))?;

    Ok(())
}

#[tauri::command]
pub async fn update_project_base_branch(
    db_tx: State<'_, DbWriteTx>,
    id: String,
    base_branch: String,
) -> Result<(), String> {
    db_tx
        .send(db::DbWrite::UpdateProjectBaseBranch { id, base_branch })
        .await
        .map_err(|e| format!("DB write failed: {e}"))
}

#[tauri::command]
pub async fn update_project_hooks(
    db_tx: State<'_, DbWriteTx>,
    id: String,
    setup_hook: String,
    destroy_hook: String,
    start_command: String,
    auto_start: bool,
) -> Result<(), String> {
    db_tx
        .send(db::DbWrite::UpdateProjectHooks {
            id,
            setup_hook,
            destroy_hook,
            start_command,
            auto_start,
        })
        .await
        .map_err(|e| format!("DB write failed: {e}"))
}

#[tauri::command]
pub async fn update_project_default_agent(
    db_tx: State<'_, DbWriteTx>,
    id: String,
    default_agent_type: String,
) -> Result<(), String> {
    db_tx
        .send(db::DbWrite::UpdateProjectDefaultAgent {
            id,
            default_agent_type,
        })
        .await
        .map_err(|e| format!("DB write failed: {e}"))
}

/// Export current DB hooks to .verun.json. Writes to `task_id`'s worktree when
/// provided, otherwise to the project repo root.
#[tauri::command]
pub async fn export_project_config(
    pool: State<'_, SqlitePool>,
    project_id: String,
    task_id: Option<String>,
) -> Result<(), String> {
    let project = db::get_project(pool.inner(), &project_id)
        .await?
        .ok_or_else(|| format!("Project {project_id} not found"))?;

    let task = match task_id.as_deref() {
        Some(tid) => Some(
            db::get_task(pool.inner(), tid)
                .await?
                .ok_or_else(|| format!("Task {tid} not found"))?,
        ),
        None => None,
    };

    let config = serde_json::json!({
        "hooks": {
            "setup": &project.setup_hook,
            "destroy": &project.destroy_hook,
        },
        "startCommand": &project.start_command,
    });
    let pretty = serde_json::to_string_pretty(&config).unwrap_or_default();
    let config_path = resolve_config_path(
        &project.repo_path,
        task.as_ref().map(|t| t.worktree_path.as_str()),
    );
    std::fs::write(&config_path, format!("{pretty}\n"))
        .map_err(|e| format!("Failed to write .verun.json: {e}"))
}

/// Resolve which `.verun.json` to read/write: a task's worktree when
/// `task_worktree_path` is `Some`, otherwise the project's repo root.
fn resolve_config_path(repo_path: &str, task_worktree_path: Option<&str>) -> String {
    let base = task_worktree_path.unwrap_or(repo_path);
    format!("{base}/.verun.json")
}

/// Import .verun.json into DB. Reads from `task_id`'s worktree when provided,
/// otherwise from the project repo root. Returns the imported hooks.
#[tauri::command]
pub async fn import_project_config(
    pool: State<'_, SqlitePool>,
    db_tx: State<'_, DbWriteTx>,
    project_id: String,
    task_id: Option<String>,
) -> Result<ImportedHooks, String> {
    let project = db::get_project(pool.inner(), &project_id)
        .await?
        .ok_or_else(|| format!("Project {project_id} not found"))?;

    let task = match task_id.as_deref() {
        Some(tid) => Some(
            db::get_task(pool.inner(), tid)
                .await?
                .ok_or_else(|| format!("Task {tid} not found"))?,
        ),
        None => None,
    };

    let config_path = resolve_config_path(
        &project.repo_path,
        task.as_ref().map(|t| t.worktree_path.as_str()),
    );
    let (setup, destroy, start) = task::parse_verun_config_file(&config_path)
        .ok_or_else(|| "No .verun.json found or file is empty".to_string())?;

    db_tx
        .send(db::DbWrite::UpdateProjectHooks {
            id: project_id,
            setup_hook: setup.clone(),
            destroy_hook: destroy.clone(),
            start_command: start.clone(),
            auto_start: project.auto_start,
        })
        .await
        .map_err(|e| format!("DB write failed: {e}"))?;

    Ok(ImportedHooks {
        setup_hook: setup,
        destroy_hook: destroy,
        start_command: start,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportedHooks {
    pub setup_hook: String,
    pub destroy_hook: String,
    pub start_command: String,
}

// ---------------------------------------------------------------------------
// Tasks
// ---------------------------------------------------------------------------

/// Whether the cloud import of `project_id` can list sessions, on the Claude
/// account that project uses. A probe: an account that can't be used is
/// reported as unavailable with the reason, not as an error.
#[tauri::command]
pub async fn claude_cloud_availability(
    app: AppHandle,
    project_id: String,
) -> crate::cloud_import::Availability {
    let secrets = app.state::<crate::accounts::Secrets>().0.clone();
    crate::cloud_import::project_availability(
        app.state::<SqlitePool>().inner(),
        secrets,
        &project_id,
    )
    .await
}

#[tauri::command]
pub async fn begin_cloud_import(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    map: State<'_, crate::cloud_import::CloudImportMap>,
    pty_map: State<'_, ActivePtyMap>,
    project_id: String,
) -> Result<crate::cloud_import::BeginResult, String> {
    let project = db::get_project(pool.inner(), &project_id)
        .await?
        .ok_or("Project not found")?;
    let port = db::next_port_offset(pool.inner(), &project_id).await?;
    crate::cloud_import::begin(
        app,
        project,
        port,
        map.inner().clone(),
        pty_map.inner().clone(),
    )
    .await
}

#[tauri::command]
pub async fn select_cloud_import(
    map: State<'_, crate::cloud_import::CloudImportMap>,
    pty_map: State<'_, ActivePtyMap>,
    project_id: String,
    import_id: String,
    index: usize,
) -> Result<(), String> {
    crate::cloud_import::select(map.inner(), pty_map.inner(), &project_id, &import_id, index).await
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn finish_cloud_import(
    app: AppHandle,
    window: tauri::WebviewWindow,
    pool: State<'_, SqlitePool>,
    db_tx: State<'_, DbWriteTx>,
    map: State<'_, crate::cloud_import::CloudImportMap>,
    pty_map: State<'_, ActivePtyMap>,
    hook_pty_map: State<'_, HookPtyMap>,
    setup_in_progress: State<'_, SetupInProgress>,
    project_id: String,
    import_id: String,
) -> Result<TaskWithSession, String> {
    let project = db::get_project(pool.inner(), &project_id)
        .await?
        .ok_or("Project not found")?;
    // Before the import creates the task: an account that can't be read leaves
    // nothing behind.
    let project_env = task::hook_account_env(&app, &project.id, &project.setup_hook).await?;
    let (task, session) = crate::cloud_import::finish(
        &app,
        pool.inner(),
        db_tx.inner(),
        map.inner(),
        pty_map.inner(),
        &import_id,
        &project,
    )
    .await?;
    let _ = app.emit("task-created", serde_json::json!({"taskId": task.id, "projectId": task.project_id, "sourceWindow": window.label()}));
    task::spawn_setup_hook(
        &app,
        pty_map.inner(),
        hook_pty_map.inner(),
        setup_in_progress.inner(),
        &task.id,
        &task.worktree_path,
        &project.setup_hook,
        task.port_offset,
        &project.repo_path,
        project_env,
    );
    Ok(TaskWithSession { task, session })
}

#[tauri::command]
pub async fn cancel_cloud_import(
    map: State<'_, crate::cloud_import::CloudImportMap>,
    pty_map: State<'_, ActivePtyMap>,
    import_id: String,
) -> Result<(), String> {
    crate::cloud_import::cancel(map.inner(), pty_map.inner(), &import_id).await
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn create_task(
    app: AppHandle,
    window: tauri::WebviewWindow,
    pool: State<'_, SqlitePool>,
    db_tx: State<'_, DbWriteTx>,
    pty_map: State<'_, ActivePtyMap>,
    hook_pty_map: State<'_, HookPtyMap>,
    setup_in_progress: State<'_, SetupInProgress>,
    project_id: String,
    base_branch: Option<String>,
    agent_type: Option<String>,
    directory: Option<String>,
    account: Option<AccountSelection>,
) -> Result<TaskWithSession, String> {
    let project = db::get_project(pool.inner(), &project_id)
        .await?
        .ok_or_else(|| format!("Project {project_id} not found"))?;

    let agent_type =
        agent_type.unwrap_or_else(|| crate::agent::AgentKind::Claude.as_str().to_string());
    // Before the worktree exists, so a bad pick leaves nothing behind.
    let account_id =
        resolve_new_session_account(pool.inner(), &project_id, &agent_type, account.as_ref())
            .await
            .map_err(|e| e.to_ipc())?;

    let from_task_window = window.label().starts_with("task-");
    let source_window = window.label().to_string();

    let branch = base_branch.unwrap_or(project.base_branch);
    let port_offset = db::next_port_offset(pool.inner(), &project_id).await?;
    let (task, session) = task::create_task(
        &app,
        db_tx.inner(),
        pty_map.inner(),
        hook_pty_map.inner(),
        setup_in_progress.inner(),
        task::CreateTaskParams {
            directory,
            project_id,
            repo_path: project.repo_path,
            base_branch: branch,
            setup_hook: project.setup_hook,
            port_offset,
            from_task_window,
            agent_type,
            account_id,
            source_window,
        },
    )
    .await?;

    // For task windows: store label → taskId so the close handler works
    if from_task_window {
        if let Some(map) = app.try_state::<crate::WindowTaskMap>() {
            map.insert(window.label().to_string(), task.id.clone());
        }
    }

    Ok(TaskWithSession { task, session })
}

#[tauri::command]
pub async fn get_setup_in_progress(
    setup_in_progress: State<'_, SetupInProgress>,
) -> Result<Vec<String>, String> {
    Ok(setup_in_progress.iter().map(|e| e.key().clone()).collect())
}

/// Manually run a hook (setup or destroy) for a task via PTY
#[tauri::command]
pub async fn run_hook(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    pty_map: State<'_, ActivePtyMap>,
    hook_pty_map: State<'_, HookPtyMap>,
    setup_in_progress: State<'_, SetupInProgress>,
    task_id: String,
    hook_type: String,
) -> Result<pty::SpawnResult, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    let project = db::get_project(pool.inner(), &t.project_id)
        .await?
        .ok_or_else(|| format!("Project {} not found", t.project_id))?;

    let (hook_command, ht) = match hook_type.as_str() {
        "setup" => (project.setup_hook.as_str(), task::HookType::Setup),
        "destroy" => (project.destroy_hook.as_str(), task::HookType::Destroy),
        _ => return Err(format!("Invalid hook type: {hook_type}")),
    };

    let project_env = task::hook_account_env(&app, &t.project_id, hook_command).await?;
    task::spawn_hook_pty(
        &app,
        pty_map.inner(),
        hook_pty_map.inner(),
        setup_in_progress.inner(),
        &task_id,
        &t.worktree_path,
        hook_command,
        ht,
        t.port_offset,
        &project.repo_path,
        project_env,
    )
}

/// Stop a running hook for a task
#[tauri::command]
pub async fn stop_hook(
    pty_map: State<'_, ActivePtyMap>,
    hook_pty_map: State<'_, HookPtyMap>,
    task_id: String,
) -> Result<(), String> {
    let entry = hook_pty_map
        .remove(&task_id)
        .ok_or_else(|| "No hook running for this task".to_string())?;

    let terminal_id = entry.1.terminal_id;
    tokio::task::spawn_blocking({
        let map = pty_map.inner().clone();
        move || pty::close_pty(&map, &terminal_id)
    })
    .await
    .map_err(|e| format!("Join error: {e}"))?
}

#[tauri::command]
pub async fn list_tasks(
    pool: State<'_, SqlitePool>,
    project_id: String,
) -> Result<Vec<Task>, String> {
    db::list_tasks_for_project(pool.inner(), &project_id).await
}

#[tauri::command]
pub async fn get_task(pool: State<'_, SqlitePool>, id: String) -> Result<Option<Task>, String> {
    db::get_task(pool.inner(), &id).await
}

#[tauri::command]
pub async fn delete_task(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    db_tx: State<'_, DbWriteTx>,
    active: State<'_, ActiveMap>,
    id: String,
    delete_branch: bool,
    skip_destroy_hook: Option<bool>,
) -> Result<(), String> {
    let t = db::get_task(pool.inner(), &id)
        .await?
        .ok_or_else(|| format!("Task {id} not found"))?;

    let project = db::get_project(pool.inner(), &t.project_id)
        .await?
        .ok_or_else(|| format!("Project {} not found", t.project_id))?;

    let skip_destroy_hook = skip_destroy_hook.unwrap_or(false);
    let project_env =
        task::destroy_hook_account_env(&app, &project, std::slice::from_ref(&t), skip_destroy_hook)
            .await;
    task::delete_task(
        &app,
        pool.inner(),
        db_tx.inner(),
        active.inner(),
        &project.repo_path,
        &t,
        &project.destroy_hook,
        &project_env,
        delete_branch,
        skip_destroy_hook,
    )
    .await
}

#[tauri::command]
pub async fn archive_task(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    db_tx: State<'_, DbWriteTx>,
    active: State<'_, ActiveMap>,
    id: String,
    skip_destroy_hook: Option<bool>,
) -> Result<(), String> {
    let t = db::get_task(pool.inner(), &id)
        .await?
        .ok_or_else(|| format!("Task {id} not found"))?;

    let project = db::get_project(pool.inner(), &t.project_id)
        .await?
        .ok_or_else(|| format!("Project {} not found", t.project_id))?;

    let skip_destroy_hook = skip_destroy_hook.unwrap_or(false);
    let project_env =
        task::destroy_hook_account_env(&app, &project, std::slice::from_ref(&t), skip_destroy_hook)
            .await;
    task::archive_task(
        &app,
        pool.inner(),
        db_tx.inner(),
        active.inner(),
        &t,
        &project.destroy_hook,
        &project_env,
        &project.repo_path,
        skip_destroy_hook,
    )
    .await
}

#[tauri::command]
pub async fn check_task_worktree(
    pool: State<'_, SqlitePool>,
    id: String,
) -> Result<(bool, bool), String> {
    let t = db::get_task(pool.inner(), &id)
        .await?
        .ok_or_else(|| format!("Task {id} not found"))?;

    if t.existing_directory {
        return tokio::task::spawn_blocking(move || {
            (std::path::Path::new(&t.worktree_path).is_dir(), true)
        })
        .await
        .map_err(|e| e.to_string());
    }
    let project = db::get_project(pool.inner(), &t.project_id)
        .await?
        .ok_or_else(|| format!("Project {} not found", t.project_id))?;

    let wtp = t.worktree_path.clone();
    let rp = project.repo_path.clone();
    let branch = t.branch.clone();
    tokio::task::spawn_blocking(move || worktree::check_worktree_exists(&rp, &wtp, &branch))
        .await
        .map_err(|e| format!("Join error: {e}"))
}

#[tauri::command]
pub async fn restore_task(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    db_tx: State<'_, DbWriteTx>,
    pty_map: State<'_, ActivePtyMap>,
    hook_pty_map: State<'_, HookPtyMap>,
    setup_in_progress: State<'_, task::SetupInProgress>,
    id: String,
) -> Result<(), String> {
    let t = db::get_task(pool.inner(), &id)
        .await?
        .ok_or_else(|| format!("Task {id} not found"))?;

    let project = db::get_project(pool.inner(), &t.project_id)
        .await?
        .ok_or_else(|| format!("Project {} not found", t.project_id))?;

    let setup_hook = task::setup_hook_to_run(t.existing_directory, &project.setup_hook);
    // Before the task is restored: an account that can't be read leaves it
    // archived.
    let project_env = task::hook_account_env(&app, &t.project_id, setup_hook).await?;

    db_tx
        .send(db::DbWrite::RestoreTask { id })
        .await
        .map_err(|e| format!("DB write failed: {e}"))?;

    // Re-run setup hook
    task::spawn_setup_hook(
        &app,
        pty_map.inner(),
        hook_pty_map.inner(),
        setup_in_progress.inner(),
        &t.id,
        &t.worktree_path,
        setup_hook,
        t.port_offset,
        &project.repo_path,
        project_env,
    );

    Ok(())
}

/// Rename a task (persists to DB and emits event to frontend)
#[tauri::command]
pub async fn rename_task(
    app: AppHandle,
    db_tx: State<'_, DbWriteTx>,
    task_id: String,
    name: String,
) -> Result<(), String> {
    db_tx
        .send(db::DbWrite::UpdateTaskName {
            id: task_id.clone(),
            name: name.clone(),
        })
        .await
        .map_err(|e| format!("DB write failed: {e}"))?;
    let _ = app.emit("task-name", crate::stream::TaskNameEvent { task_id, name });
    Ok(())
}

// ---------------------------------------------------------------------------
// Sessions
// ---------------------------------------------------------------------------

/// Create a new session (no process spawned — call send_message to talk to Claude)
///
/// `account` is the account picked for it; without one the task's project decides.
#[tauri::command]
pub async fn create_session(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    db_tx: State<'_, DbWriteTx>,
    task_id: String,
    agent_type: String,
    model: Option<String>,
    account: Option<AccountSelection>,
) -> Result<Session, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;
    let account_id =
        resolve_new_session_account(pool.inner(), &t.project_id, &agent_type, account.as_ref())
            .await
            .map_err(|e| e.to_ipc())?;
    task::create_session(&app, db_tx.inner(), task_id, agent_type, model, account_id).await
}

/// Hand a session off to another harness in the same task. Creates the target
/// session (idle) and returns the handoff packet for the UI to draft into its
/// composer, so the user can add instructions before sending.
#[tauri::command]
pub async fn create_session_handoff(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    db_tx: State<'_, DbWriteTx>,
    source_session_id: String,
    target_agent_type: String,
    model: Option<String>,
    account: Option<AccountSelection>,
) -> Result<crate::handoff::SessionHandoff, String> {
    crate::handoff::create_session_handoff(
        &app,
        pool.inner(),
        db_tx.inner(),
        &source_session_id,
        &target_agent_type,
        model,
        account.as_ref(),
    )
    .await
}

/// Fork an existing session into a new session inside the SAME task. The
/// worktree is unchanged. `fork_after_message_uuid: None` forks the whole
/// session; `target` runs the fork on another account (the parent's without).
#[tauri::command]
pub async fn fork_session_in_task(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    session_id: String,
    fork_after_message_uuid: Option<String>,
    target: Option<task::ForkTarget>,
) -> Result<Session, String> {
    task::fork_session_in_task(&app, pool.inner(), session_id, fork_after_message_uuid, target)
        .await
}

/// Fork an existing session at a specific assistant message uuid into a new
/// task with its own worktree. `worktree_state` controls whether the new
/// worktree is restored to the per-turn snapshot ("snapshot") or seeded from
/// the parent's current code ("current"). After the fork completes, the
/// project's setup hook is spawned on the new worktree so dependencies,
/// `.env` files, etc. are installed — same treatment as a fresh task.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn fork_session_to_new_task(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    pty_map: State<'_, ActivePtyMap>,
    hook_pty_map: State<'_, HookPtyMap>,
    setup_in_progress: State<'_, SetupInProgress>,
    session_id: String,
    fork_after_message_uuid: Option<String>,
    worktree_state: task::WorktreeForkState,
    target: Option<task::ForkTarget>,
) -> Result<TaskWithSession, String> {
    let (new_task, new_session, setup_env) = task::fork_session_to_new_task(
        &app,
        pool.inner(),
        session_id,
        fork_after_message_uuid,
        worktree_state,
        target,
    )
    .await?;

    // Spawn the project's setup hook on the new worktree so gitignored
    // files (node_modules, .env, build artifacts) are materialized the same
    // way a fresh task's worktree gets them. Without this, forked tasks
    // look broken for any project with non-trivial setup.
    if let Some(project) = db::get_project(pool.inner(), &new_task.project_id).await? {
        task::spawn_setup_hook(
            &app,
            pty_map.inner(),
            hook_pty_map.inner(),
            setup_in_progress.inner(),
            &new_task.id,
            &new_task.worktree_path,
            &project.setup_hook,
            new_task.port_offset,
            &project.repo_path,
            setup_env,
        );
    }

    Ok(TaskWithSession {
        task: new_task,
        session: new_session,
    })
}

/// Send a message to Claude in this session.
/// Spawns claude -p with --resume if we have a prior session_id.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn send_message(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    db_tx: State<'_, DbWriteTx>,
    app_data: State<'_, crate::blob::AppDataDir>,
    active: State<'_, ActiveMap>,
    pending: State<'_, PendingApprovals>,
    pending_meta: State<'_, PendingApprovalMeta>,
    pending_ctrl: State<'_, PendingControlResponses>,
    session_id: String,
    message: String,
    attachments: Option<Vec<task::AttachmentRef>>,
    model: Option<String>,
    plan_mode: Option<bool>,
    thinking_mode: Option<bool>,
    fast_mode: Option<bool>,
) -> Result<(), String> {
    let session = db::get_session(pool.inner(), &session_id)
        .await?
        .ok_or_else(|| format!("Session {session_id} not found"))?;

    let t = db::get_task(pool.inner(), &session.task_id)
        .await?
        .ok_or_else(|| format!("Task {} not found", session.task_id))?;

    let (trust_result, repo_result) = tokio::join!(
        db::get_trust_level(pool.inner(), &session.task_id),
        db::get_repo_path_for_task(pool.inner(), &session.task_id),
    );
    let trust_str = trust_result?;
    let trust_level = crate::policy::TrustLevel::from_str(&trust_str);
    let repo_path = repo_result?;

    let refs = attachments.unwrap_or_default();
    let resolved = task::resolve_attachments(&refs, &app_data.0).await?;

    task::send_message(
        app,
        db_tx.inner(),
        active.inner().clone(),
        pending.inner().clone(),
        pending_meta.inner().clone(),
        pending_ctrl.inner().clone(),
        task::SendMessageParams {
            session_id,
            task_id: session.task_id.clone(),
            project_id: t.project_id,
            worktree_path: t.worktree_path,
            repo_path,
            port_offset: t.port_offset,
            trust_level,
            message,
            resume_session_id: session.resume_session_id,
            attachments: resolved,
            model,
            plan_mode: plan_mode.unwrap_or(false),
            thinking_mode: thinking_mode.unwrap_or(false),
            fast_mode: fast_mode.unwrap_or(false),
            task_name: t.name,
            agent_type: session.agent_type.clone(),
            account_id: session.account_id,
            external: false,
            wakeup_reason: None,
        },
    )
    .await
}

/// Pre-warm a persistent-agent session by spawning its CLI in the background
/// so the first `send_message` doesn't pay the boot cost. Best-effort: no-op
/// for non-persistent agents (Cursor/OpenCode), already-warm sessions, or
/// any failure — the normal spawn path will take over on the next send.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn prewarm_session(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    db_tx: State<'_, DbWriteTx>,
    active: State<'_, ActiveMap>,
    pending: State<'_, PendingApprovals>,
    pending_meta: State<'_, PendingApprovalMeta>,
    pending_ctrl: State<'_, PendingControlResponses>,
    session_id: String,
) -> Result<(), String> {
    let _session = task::lock_session(&session_id).await;
    let session = match db::get_session(pool.inner(), &session_id).await? {
        Some(s) => s,
        None => return Ok(()), // session closed or gone
    };

    let agent = crate::agent::AgentKind::parse(&session.agent_type).implementation();
    if !agent.persists_across_turns() {
        return Ok(());
    }
    if active.contains_key(&session_id) {
        return Ok(()); // already warm
    }
    // A terminal owns this session; a chat process warmed now would miss its
    // turns and fork the transcript on the next chat send.
    if app
        .try_state::<ClaudeTerminalMap>()
        .is_some_and(|ct| ct.contains_key(&session_id))
    {
        return Ok(());
    }

    let t = match db::get_task(pool.inner(), &session.task_id).await? {
        Some(t) => t,
        None => return Ok(()),
    };
    let (trust_result, repo_result) = tokio::join!(
        db::get_trust_level(pool.inner(), &session.task_id),
        db::get_repo_path_for_task(pool.inner(), &session.task_id),
    );
    let trust_level = crate::policy::TrustLevel::from_str(&trust_result?);
    let repo_path = repo_result?;

    task::spawn_session_process(
        app,
        db_tx.inner().clone(),
        active.inner().clone(),
        pending.inner().clone(),
        pending_meta.inner().clone(),
        pending_ctrl.inner().clone(),
        task::SpawnSessionParams {
            session_id,
            task_id: session.task_id.clone(),
            project_id: t.project_id,
            worktree_path: t.worktree_path,
            repo_path,
            port_offset: t.port_offset,
            trust_level,
            resume_session_id: session.resume_session_id,
            model: session.model,
            plan_mode: false,
            thinking_mode: false,
            fast_mode: false,
            agent_type: session.agent_type.clone(),
            account_id: session.account_id,
            account_env: None,
            message: String::new(),
            attachments: Vec::new(),
            prewarm: true,
        },
    )
    .await
}

#[tauri::command]
pub async fn update_session_model(
    db_tx: State<'_, DbWriteTx>,
    session_id: String,
    model: Option<String>,
) -> Result<(), String> {
    db_tx
        .send(db::DbWrite::UpdateSessionModel {
            id: session_id,
            model,
        })
        .await
        .map_err(|e| format!("DB write failed: {e}"))
}

#[tauri::command]
pub async fn rename_session(
    app: AppHandle,
    db_tx: State<'_, DbWriteTx>,
    session_id: String,
    name: String,
) -> Result<(), String> {
    let trimmed = name.trim().to_string();
    if trimmed.is_empty() {
        return Err("Session name cannot be empty".into());
    }
    db_tx
        .send(db::DbWrite::UpdateSessionName {
            id: session_id.clone(),
            name: trimmed.clone(),
        })
        .await
        .map_err(|e| format!("DB write failed: {e}"))?;
    let _ = app.emit(
        "session-name",
        crate::stream::SessionNameEvent {
            session_id,
            name: trimmed,
        },
    );
    Ok(())
}

/// Move an existing session into a brand-new task (preserving its history,
/// steps, and resume id). Spawns the project's setup hook when a fresh
/// worktree was created.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn move_session_to_new_task(
    app: AppHandle,
    active: State<'_, ActiveMap>,
    pool: State<'_, SqlitePool>,
    pty_map: State<'_, ActivePtyMap>,
    hook_pty_map: State<'_, HookPtyMap>,
    setup_in_progress: State<'_, SetupInProgress>,
    session_id: String,
) -> Result<TaskWithSession, String> {
    let (new_task, moved_session, setup_env) =
        task::move_session_to_new_task(&app, active.inner(), pool.inner(), session_id).await?;

    if !new_task.existing_directory {
        if let Some(project) = db::get_project(pool.inner(), &new_task.project_id).await? {
            task::spawn_setup_hook(
                &app,
                pty_map.inner(),
                hook_pty_map.inner(),
                setup_in_progress.inner(),
                &new_task.id,
                &new_task.worktree_path,
                &project.setup_hook,
                new_task.port_offset,
                &project.repo_path,
                setup_env,
            );
        }
    }

    Ok(TaskWithSession {
        task: new_task,
        session: moved_session,
    })
}

/// Close a session (hides from UI, persists in DB as 'closed')
#[tauri::command]
pub async fn close_session(
    app: AppHandle,
    active: State<'_, ActiveMap>,
    pool: State<'_, SqlitePool>,
    db_tx: State<'_, DbWriteTx>,
    session_id: String,
) -> Result<(), String> {
    // Persistent agents keep a live CLI across turns — kill it before DB close
    // so we don't leak a pid after the tab disappears.
    if let Some((_, mut proc)) = active.remove(&session_id) {
        task::graceful_shutdown(&mut proc.child, &proc.stdin).await;
    }
    let task_id = db::get_session(pool.inner(), &session_id)
        .await?
        .map(|s| s.task_id);
    db_tx
        .send(db::DbWrite::CloseSession {
            id: session_id.clone(),
            closed_at: task::epoch_ms(),
        })
        .await
        .map_err(|e| format!("DB write failed: {e}"))?;
    let _ = app.emit(
        "session-removed",
        serde_json::json!({ "sessionId": session_id, "taskId": task_id }),
    );
    Ok(())
}

/// Clear a session's Claude context (reset session_id + delete output lines)
#[tauri::command]
pub async fn clear_session(
    app: AppHandle,
    active: State<'_, ActiveMap>,
    db_tx: State<'_, DbWriteTx>,
    session_id: String,
) -> Result<(), String> {
    // If a persistent CLI is running on the old session, shut it down so the
    // next message starts fresh instead of resuming the old context.
    if let Some((_, mut proc)) = active.remove(&session_id) {
        task::graceful_shutdown(&mut proc.child, &proc.stdin).await;
    }

    // Clear the resume_session_id so next message starts fresh
    db_tx
        .send(db::DbWrite::SetResumeSessionId {
            id: session_id.clone(),
            resume_session_id: String::new(),
        })
        .await
        .map_err(|e| format!("DB write failed: {e}"))?;
    let _ = app.emit(
        "session-resume-id",
        crate::stream::SessionResumeIdEvent {
            session_id: session_id.clone(),
            resume_session_id: String::new(),
        },
    );

    // Clear persisted output lines
    db_tx
        .send(db::DbWrite::DeleteOutputLines { session_id })
        .await
        .map_err(|e| format!("DB write failed: {e}"))?;

    Ok(())
}

/// Abort a currently running message
#[tauri::command]
pub async fn abort_message(
    app: AppHandle,
    db_tx: State<'_, DbWriteTx>,
    active: State<'_, ActiveMap>,
    session_id: String,
) -> Result<(), String> {
    task::abort_message(&app, db_tx.inner(), active.inner(), &session_id).await
}

/// Send a `control_request` `interrupt` to a running claude CLI. Cancels the
/// current turn without killing the process, so the session can keep going on
/// the next message.
#[tauri::command]
pub async fn interrupt_session(
    active: State<'_, ActiveMap>,
    session_id: String,
) -> Result<(), String> {
    task::interrupt_session(active.inner(), &session_id).await
}

/// Ask the running claude CLI for its current context-window usage and wait
/// for the matching `control_response`.
#[tauri::command]
pub async fn get_session_context_usage(
    active: State<'_, ActiveMap>,
    pending_ctrl: State<'_, PendingControlResponses>,
    session_id: String,
) -> Result<serde_json::Value, String> {
    task::get_session_context_usage(active.inner(), pending_ctrl.inner(), &session_id).await
}

#[tauri::command]
pub async fn get_mcp_status(
    active: State<'_, ActiveMap>,
    pending_ctrl: State<'_, PendingControlResponses>,
    session_id: String,
) -> Result<Vec<crate::claude_control::McpServerStatus>, String> {
    task::get_mcp_status(active.inner(), pending_ctrl.inner(), &session_id).await
}

/// Start sign-in for an MCP server and open its authorization page in the
/// browser. The CLI completes the flow and reconnects the server.
#[tauri::command]
pub async fn authenticate_mcp_server(
    app: AppHandle,
    active: State<'_, ActiveMap>,
    pending_ctrl: State<'_, PendingControlResponses>,
    session_id: String,
    server_name: String,
) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let url =
        task::authenticate_mcp_server(active.inner(), pending_ctrl.inner(), &session_id, &server_name)
            .await?;
    if let Some(url) = url {
        app.opener()
            .open_url(url, None::<&str>)
            .map_err(|e| format!("open auth url: {e}"))?;
    }
    Ok(())
}

#[tauri::command]
pub async fn reconnect_mcp_server(
    active: State<'_, ActiveMap>,
    pending_ctrl: State<'_, PendingControlResponses>,
    session_id: String,
    server_name: String,
) -> Result<(), String> {
    task::reconnect_mcp_server(active.inner(), pending_ctrl.inner(), &session_id, &server_name).await
}

/// Ask Claude an ephemeral side question (`/btw`) while a turn is mid-stream.
/// Q/A are not persisted and never enter the conversation transcript.
/// Returns `Ok(None)` when the CLI couldn't answer (e.g. before the first
/// turn completes on a resumed session).
#[tauri::command]
pub async fn ask_side_question(
    active: State<'_, ActiveMap>,
    pending_ctrl: State<'_, PendingControlResponses>,
    session_id: String,
    question: String,
) -> Result<Option<task::SideQuestionResponse>, String> {
    task::send_side_question(active.inner(), pending_ctrl.inner(), &session_id, &question).await
}

/// Return session IDs that currently have an active process
#[tauri::command]
pub async fn get_active_sessions(active: State<'_, ActiveMap>) -> Result<Vec<String>, String> {
    Ok(task::get_active_session_ids(active.inner()))
}

/// Respond to a pending tool approval request.
/// For AskUserQuestion, pass `updated_input` with the original questions + answers map.
#[tauri::command]
pub async fn respond_to_approval(
    app: AppHandle,
    pending: State<'_, PendingApprovals>,
    pending_meta: State<'_, PendingApprovalMeta>,
    request_id: String,
    behavior: String,
    updated_input: Option<serde_json::Value>,
    message: Option<String>,
) -> Result<(), String> {
    if let Some((_, tx)) = pending.remove(&request_id) {
        let session_id = pending_meta
            .remove(&request_id)
            .map(|(_, entry)| entry.session_id);
        let _ = tx.send(ApprovalResponse {
            behavior,
            updated_input,
            message,
        });
        if let Some(session_id) = session_id {
            let _ = app.emit(
                "tool-approval-resolved",
                crate::stream::ToolApprovalResolvedEvent {
                    request_id,
                    session_id,
                },
            );
        }
        Ok(())
    } else {
        Err(format!("No pending approval with id {request_id}"))
    }
}

/// Get all currently pending approval requests (for re-emitting on frontend reload)
#[tauri::command]
pub async fn get_pending_approvals(
    pending_meta: State<'_, PendingApprovalMeta>,
) -> Result<Vec<PendingApprovalEntry>, String> {
    Ok(pending_meta
        .iter()
        .map(|entry| entry.value().clone())
        .collect())
}

#[tauri::command]
pub async fn list_sessions(
    pool: State<'_, SqlitePool>,
    active: State<'_, ActiveMap>,
    db_tx: State<'_, DbWriteTx>,
    task_id: String,
) -> Result<Vec<Session>, String> {
    let mut sessions = db::list_sessions_for_task(pool.inner(), &task_id).await?;
    task::reconcile_listed_sessions(active.inner(), db_tx.inner(), &mut sessions);
    Ok(sessions)
}

/// When each task was last active, for ordering tasks by recency.
#[tauri::command]
pub async fn task_last_active(
    pool: State<'_, SqlitePool>,
) -> Result<std::collections::HashMap<String, i64>, String> {
    Ok(db::task_last_active(pool.inner()).await?.into_iter().collect())
}

#[tauri::command]
pub async fn list_closed_sessions(
    pool: State<'_, SqlitePool>,
    task_id: String,
) -> Result<Vec<Session>, String> {
    db::list_closed_sessions_for_task(pool.inner(), &task_id).await
}

/// Reopen a closed session - flip its status back to 'idle' and broadcast
/// `session-created` so every window restores the tab.
/// The reserved project quick tasks live under, created on first use.
#[tauri::command]
pub async fn ensure_quick_project(
    pool: State<'_, SqlitePool>,
    db_tx: State<'_, DbWriteTx>,
) -> Result<Project, String> {
    crate::quick_tasks::ensure(pool.inner(), db_tx.inner()).await
}

#[tauri::command]
pub async fn list_outside_sessions(
    pool: State<'_, SqlitePool>,
    task_id: String,
) -> Result<Vec<crate::outside_sessions::OutsideSession>, String> {
    crate::outside_sessions::list_for_task(pool.inner(), &task_id).await
}

#[tauri::command]
pub async fn adopt_outside_session(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    db_tx: State<'_, DbWriteTx>,
    task_id: String,
    session: crate::outside_sessions::OutsideSession,
) -> Result<Session, String> {
    crate::outside_sessions::adopt(&app, pool.inner(), db_tx.inner(), &task_id, &session).await
}

#[tauri::command]
pub async fn lookup_session_by_id(
    pool: State<'_, SqlitePool>,
    id: String,
) -> Result<crate::outside_sessions::SessionLookupResult, String> {
    crate::outside_sessions::lookup_by_id(pool.inner(), &id).await
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn import_session_by_id(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    db_tx: State<'_, DbWriteTx>,
    pty_map: State<'_, ActivePtyMap>,
    hook_pty_map: State<'_, HookPtyMap>,
    setup_in_progress: State<'_, SetupInProgress>,
    input: crate::outside_sessions::ImportSessionByIdInput,
) -> Result<TaskWithSession, String> {
    let (task, session) = crate::outside_sessions::import_by_id(
        &app,
        pool.inner(),
        db_tx.inner(),
        pty_map.inner(),
        hook_pty_map.inner(),
        setup_in_progress.inner(),
        input,
    )
    .await?;
    Ok(TaskWithSession { task, session })
}

#[tauri::command]
pub async fn reopen_session(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    db_tx: State<'_, DbWriteTx>,
    session_id: String,
) -> Result<Session, String> {
    db_tx
        .send(db::DbWrite::ReopenSession {
            id: session_id.clone(),
        })
        .await
        .map_err(|e| format!("DB write failed: {e}"))?;
    let session = db::get_session(pool.inner(), &session_id)
        .await?
        .ok_or_else(|| format!("Session {session_id} not found"))?;
    let _ = app.emit("session-created", &session);
    Ok(session)
}

#[tauri::command]
pub async fn get_session(
    pool: State<'_, SqlitePool>,
    id: String,
) -> Result<Option<Session>, String> {
    db::get_session(pool.inner(), &id).await
}

#[tauri::command]
pub async fn get_output_lines(
    pool: State<'_, SqlitePool>,
    session_id: String,
    limit: Option<i64>,
    before_id: Option<i64>,
) -> Result<Vec<OutputLine>, String> {
    db::get_output_lines(pool.inner(), &session_id, limit, before_id).await
}

// ---------------------------------------------------------------------------
// Policy / Trust levels
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn set_trust_level(
    app: AppHandle,
    db_tx: State<'_, DbWriteTx>,
    active: State<'_, ActiveMap>,
    pending_ctrl: State<'_, PendingControlResponses>,
    task_id: String,
    trust_level: String,
) -> Result<(), String> {
    // Validate
    match trust_level.as_str() {
        "normal" | "full_auto" | "supervised" => {}
        _ => {
            return Err(format!(
                "Invalid trust level: {trust_level}. Must be normal, full_auto, or supervised"
            ))
        }
    }

    // Push into live sessions so in-flight turns see the new value on the
    // next tool-approval check — no need to wait for the next send_message.
    let parsed = crate::policy::TrustLevel::from_str(&trust_level);
    for entry in active.iter() {
        if entry.value().task_id == task_id {
            entry
                .value()
                .trust_level
                .store(parsed.to_u8(), std::sync::atomic::Ordering::Relaxed);
        }
    }

    db_tx
        .send(db::DbWrite::SetTrustLevel {
            task_id: task_id.clone(),
            trust_level,
            updated_at: crate::task::epoch_ms(),
        })
        .await
        .map_err(|e| format!("DB write failed: {e}"))?;

    // And switch their permission mode (Claude: auto <-> default), so a turn
    // already running follows the new tier. A session in Plan keeps it. The
    // CLI's answer can wait behind an open approval card, so nothing here
    // waits for it: a refused auto mode is reported whenever it's read.
    let switches =
        task::switch_live_permission_modes(active.inner(), pending_ctrl.inner(), &task_id, parsed)
            .await;
    for switch in switches {
        let (app, pending_ctrl) = (app.clone(), pending_ctrl.inner().clone());
        tauri::async_runtime::spawn(async move {
            let refusal = task::auto_mode_refusal(
                switch.mode,
                &switch.request_id,
                switch.answer,
                &pending_ctrl,
                task::MODE_SWITCH_ANSWER_LIMIT,
            )
            .await;
            if let Some(reason) = refusal {
                crate::stream::emit_auto_mode_unavailable(&app, &switch.session_id, Some(reason));
            }
        });
    }

    Ok(())
}

#[tauri::command]
pub async fn get_trust_level(
    pool: State<'_, SqlitePool>,
    task_id: String,
) -> Result<String, String> {
    db::get_trust_level(pool.inner(), &task_id).await
}

#[tauri::command]
pub async fn get_audit_log(
    pool: State<'_, SqlitePool>,
    task_id: String,
    limit: Option<i64>,
) -> Result<Vec<db::AuditEntry>, String> {
    db::get_audit_log(pool.inner(), &task_id, limit.unwrap_or(100)).await
}

// ---------------------------------------------------------------------------
// Git / Worktree
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn get_diff(pool: State<'_, SqlitePool>, task_id: String) -> Result<String, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    flatten_join(tokio::task::spawn_blocking(move || worktree::get_diff(&t.worktree_path)).await)
}

#[tauri::command]
pub async fn merge_branch(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    task_id: String,
    target_branch: String,
) -> Result<(), String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    if t.existing_directory {
        return Err("Merge branches from the existing repository directly".into());
    }
    let project = db::get_project(pool.inner(), &t.project_id)
        .await?
        .ok_or_else(|| format!("Project {} not found", t.project_id))?;

    let branch = t.branch.clone();
    flatten_join(
        tokio::task::spawn_blocking(move || {
            worktree::merge_branch(&project.repo_path, &branch, &target_branch)
        })
        .await,
    )?;
    emit_git_local_changed(&app, &task_id);
    Ok(())
}

#[tauri::command]
pub async fn get_branch_status(
    pool: State<'_, SqlitePool>,
    db_tx: State<'_, db::DbWriteTx>,
    task_id: String,
) -> Result<(u32, u32, u32), String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    let last_pushed = t.last_pushed_sha.clone();
    let status = flatten_join(
        tokio::task::spawn_blocking(move || {
            worktree::get_branch_status(&t.worktree_path, last_pushed.as_deref())
        })
        .await,
    )?;

    if let Some(sha) = status.tracking_sha {
        let _ = db_tx.try_send(db::DbWrite::SetLastPushedSha { id: task_id, sha });
    }

    Ok((status.ahead, status.behind, status.unpushed))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoInfo {
    pub root: String,
    pub current_branch: String,
    pub branches: Vec<String>,
}

#[tauri::command]
pub async fn get_repo_info(path: String) -> Result<RepoInfo, String> {
    flatten_join(
        tokio::task::spawn_blocking(move || {
            let root = worktree::get_repo_root(&path)?;

            // Remote branches first (stripped of origin/ prefix), then local-only branches
            let remote_output = std::process::Command::new("git")
                .current_dir(&root)
                .args(["branch", "-r", "--format=%(refname:short)"])
                .output()
                .map_err(|e| format!("Failed to list remote branches: {e}"))?;

            let mut branches: Vec<String> = Vec::new();
            let mut seen = std::collections::HashSet::new();

            // Add remote branches first (strip origin/ prefix, skip HEAD pointer and arrows)
            for line in String::from_utf8_lossy(&remote_output.stdout).lines() {
                if line.contains("->") || line == "origin" {
                    continue;
                }
                let name = line.strip_prefix("origin/").unwrap_or(line);
                if name == "HEAD" || name.is_empty() {
                    continue;
                }
                if seen.insert(name.to_string()) {
                    branches.push(name.to_string());
                }
            }

            // Then add local-only branches that don't have a remote
            let local_output = std::process::Command::new("git")
                .current_dir(&root)
                .args(["branch", "--format=%(refname:short)"])
                .output()
                .map_err(|e| format!("Failed to list local branches: {e}"))?;

            for line in String::from_utf8_lossy(&local_output.stdout).lines() {
                if seen.insert(line.to_string()) {
                    branches.push(line.to_string());
                }
            }

            let output = std::process::Command::new("git")
                .current_dir(&root)
                .args(["rev-parse", "--abbrev-ref", "HEAD"])
                .output()
                .map_err(|e| format!("Failed to get current branch: {e}"))?;

            let current_branch = String::from_utf8_lossy(&output.stdout).trim().to_string();

            Ok(RepoInfo {
                root,
                current_branch,
                branches,
            })
        })
        .await,
    )
}

// ---------------------------------------------------------------------------
// Git operations (structured status, diffs, stage, commit, push, pull)
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn get_git_status(
    pool: State<'_, SqlitePool>,
    task_id: String,
) -> Result<git_ops::GitStatus, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    flatten_join(
        tokio::task::spawn_blocking(move || git_ops::get_git_status(&t.worktree_path)).await,
    )
}

#[tauri::command]
pub async fn get_file_diff(
    pool: State<'_, SqlitePool>,
    task_id: String,
    file_path: String,
    context_lines: Option<u32>,
    ignore_whitespace: Option<bool>,
) -> Result<git_ops::FileDiff, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    flatten_join(
        tokio::task::spawn_blocking(move || {
            git_ops::get_file_diff(
                &t.worktree_path,
                &file_path,
                context_lines,
                ignore_whitespace,
            )
        })
        .await,
    )
}

#[tauri::command]
pub async fn get_file_context(
    pool: State<'_, SqlitePool>,
    task_id: String,
    file_path: String,
    start_line: u32,
    end_line: u32,
    version: String,
) -> Result<Vec<String>, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    flatten_join(
        tokio::task::spawn_blocking(move || {
            git_ops::get_file_context(&t.worktree_path, &file_path, start_line, end_line, &version)
        })
        .await,
    )
}

#[tauri::command]
pub async fn git_stage(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    task_id: String,
    paths: Vec<String>,
) -> Result<(), String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    flatten_join(
        tokio::task::spawn_blocking(move || {
            if paths.is_empty() {
                git_ops::stage_all(&t.worktree_path)
            } else {
                git_ops::stage_files(&t.worktree_path, &paths)
            }
        })
        .await,
    )?;
    emit_git_local_changed(&app, &task_id);
    Ok(())
}

#[tauri::command]
pub async fn git_unstage(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    task_id: String,
    paths: Vec<String>,
) -> Result<(), String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    flatten_join(
        tokio::task::spawn_blocking(move || git_ops::unstage_files(&t.worktree_path, &paths)).await,
    )?;
    emit_git_local_changed(&app, &task_id);
    Ok(())
}

#[tauri::command]
pub async fn git_commit(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    task_id: String,
    message: String,
) -> Result<String, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    let hash = flatten_join(
        tokio::task::spawn_blocking(move || git_ops::commit(&t.worktree_path, &message)).await,
    )?;
    emit_git_local_changed(&app, &task_id);
    Ok(hash)
}

#[tauri::command]
pub async fn git_push(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    db_tx: State<'_, db::DbWriteTx>,
    task_id: String,
) -> Result<(), String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    let wt = t.worktree_path.clone();
    let tid = t.id.clone();
    let tx = db_tx.inner().clone();
    flatten_join(
        tokio::task::spawn_blocking(move || {
            git_ops::push_branch(&wt)?;
            if let Ok(sha) = worktree::get_head_sha(&wt) {
                let _ = tx.try_send(db::DbWrite::SetLastPushedSha { id: tid, sha });
            }
            Ok(())
        })
        .await,
    )?;
    db::invalidate_github_cache(
        pool.inner(),
        &task_id,
        &["overview", "actions", "jobs", "logs"],
    )
    .await?;
    emit_git_local_changed(&app, &task_id);
    emit_github_remote_invalidated(&app, &task_id, &["overview", "actions"]);
    Ok(())
}

#[tauri::command]
pub async fn git_pull(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    task_id: String,
) -> Result<String, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    let output = flatten_join(
        tokio::task::spawn_blocking(move || git_ops::pull_branch(&t.worktree_path)).await,
    )?;
    db::invalidate_github_cache(
        pool.inner(),
        &task_id,
        &["overview", "actions", "jobs", "logs"],
    )
    .await?;
    emit_git_local_changed(&app, &task_id);
    emit_github_remote_invalidated(&app, &task_id, &["overview", "actions"]);
    Ok(output)
}

#[tauri::command]
pub async fn git_commit_and_push(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    task_id: String,
    message: String,
) -> Result<String, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    let hash = flatten_join(
        tokio::task::spawn_blocking(move || {
            // Stage all first
            git_ops::stage_all(&t.worktree_path)?;
            // Commit
            let hash = git_ops::commit(&t.worktree_path, &message)?;
            // Push
            git_ops::push_branch(&t.worktree_path)?;
            Ok(hash)
        })
        .await,
    )?;
    db::invalidate_github_cache(
        pool.inner(),
        &task_id,
        &["overview", "actions", "jobs", "logs"],
    )
    .await?;
    emit_git_local_changed(&app, &task_id);
    emit_github_remote_invalidated(&app, &task_id, &["overview", "actions"]);
    Ok(hash)
}

#[tauri::command]
pub async fn git_discard(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    task_id: String,
    paths: Vec<String>,
) -> Result<(), String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    flatten_join(
        tokio::task::spawn_blocking(move || git_ops::discard_files(&t.worktree_path, &paths)).await,
    )?;
    emit_git_local_changed(&app, &task_id);
    Ok(())
}

#[tauri::command]
pub async fn git_discard_all_unstaged(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    task_id: String,
) -> Result<(), String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    flatten_join(
        tokio::task::spawn_blocking(move || git_ops::discard_all_unstaged(&t.worktree_path)).await,
    )?;
    emit_git_local_changed(&app, &task_id);
    Ok(())
}

#[tauri::command]
pub async fn git_unstage_all(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    task_id: String,
) -> Result<(), String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    flatten_join(
        tokio::task::spawn_blocking(move || git_ops::unstage_all(&t.worktree_path)).await,
    )?;
    emit_git_local_changed(&app, &task_id);
    Ok(())
}

#[tauri::command]
pub async fn git_resolve_conflict(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    task_id: String,
    file_path: String,
    choice: String,
) -> Result<(), String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    flatten_join(
        tokio::task::spawn_blocking(move || {
            git_ops::resolve_conflict(&t.worktree_path, &file_path, &choice)
        })
        .await,
    )?;
    emit_git_local_changed(&app, &task_id);
    Ok(())
}

#[tauri::command]
pub async fn git_commit_amend(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    task_id: String,
    message: String,
) -> Result<String, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    let hash = flatten_join(
        tokio::task::spawn_blocking(move || git_ops::commit_amend(&t.worktree_path, &message))
            .await,
    )?;
    emit_git_local_changed(&app, &task_id);
    Ok(hash)
}

#[tauri::command]
pub async fn git_undo_last_commit(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    task_id: String,
) -> Result<(), String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    flatten_join(
        tokio::task::spawn_blocking(move || git_ops::undo_last_commit(&t.worktree_path)).await,
    )?;
    emit_git_local_changed(&app, &task_id);
    Ok(())
}

#[tauri::command]
pub async fn git_revert_commit(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    task_id: String,
    hash: String,
) -> Result<(), String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    flatten_join(
        tokio::task::spawn_blocking(move || git_ops::revert_commit(&t.worktree_path, &hash)).await,
    )?;
    emit_git_local_changed(&app, &task_id);
    Ok(())
}

#[tauri::command]
pub async fn get_staged_diff(
    pool: State<'_, SqlitePool>,
    task_id: String,
    file_path: String,
    context_lines: Option<u32>,
    ignore_whitespace: Option<bool>,
) -> Result<git_ops::FileDiff, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    flatten_join(
        tokio::task::spawn_blocking(move || {
            git_ops::get_staged_diff(
                &t.worktree_path,
                &file_path,
                context_lines,
                ignore_whitespace,
            )
        })
        .await,
    )
}

#[tauri::command]
pub async fn get_unstaged_diff(
    pool: State<'_, SqlitePool>,
    task_id: String,
    file_path: String,
    context_lines: Option<u32>,
    ignore_whitespace: Option<bool>,
) -> Result<git_ops::FileDiff, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    flatten_join(
        tokio::task::spawn_blocking(move || {
            git_ops::get_unstaged_diff(
                &t.worktree_path,
                &file_path,
                context_lines,
                ignore_whitespace,
            )
        })
        .await,
    )
}

#[tauri::command]
pub async fn get_staged_diff_contents(
    pool: State<'_, SqlitePool>,
    task_id: String,
    file_path: String,
) -> Result<git_ops::DiffContents, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    flatten_join(
        tokio::task::spawn_blocking(move || {
            git_ops::get_staged_diff_contents(&t.worktree_path, &file_path)
        })
        .await,
    )
}

#[tauri::command]
pub async fn get_unstaged_diff_contents(
    pool: State<'_, SqlitePool>,
    task_id: String,
    file_path: String,
) -> Result<git_ops::DiffContents, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    flatten_join(
        tokio::task::spawn_blocking(move || {
            git_ops::get_unstaged_diff_contents(&t.worktree_path, &file_path)
        })
        .await,
    )
}

// ---------------------------------------------------------------------------
// Branch commits
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn get_branch_commits(
    pool: State<'_, SqlitePool>,
    db_tx: State<'_, db::DbWriteTx>,
    task_id: String,
) -> Result<Vec<git_ops::BranchCommit>, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    let project = db::get_project(pool.inner(), &t.project_id)
        .await?
        .ok_or_else(|| format!("Project {} not found", t.project_id))?;

    let base = project.base_branch.clone();
    let cached = if t.existing_directory { None } else { t.merge_base_sha.clone() };
    let existing_directory = t.existing_directory;
    let wt = t.worktree_path.clone();
    let tid = t.id.clone();
    let tx = db_tx.inner().clone();

    flatten_join(
        tokio::task::spawn_blocking(move || {
            let base = if existing_directory { worktree::detect_base_branch(&wt) } else { base };
            // Compute + cache merge base on first call so it survives PR merges
            let merge_base = match cached {
                Some(ref sha) => sha.clone(),
                None => {
                    let sha = git_ops::find_merge_base(&wt, &base).unwrap_or_default();
                    if !sha.is_empty() && !existing_directory {
                        let _ = tx.try_send(db::DbWrite::SetMergeBaseSha {
                            id: tid,
                            sha: sha.clone(),
                        });
                    }
                    sha
                }
            };

            let cached_ref = if merge_base.is_empty() {
                None
            } else {
                Some(merge_base.as_str())
            };
            git_ops::get_branch_commits(&wt, &base, cached_ref)
        })
        .await,
    )
}

#[tauri::command]
pub async fn get_commit_files(
    pool: State<'_, SqlitePool>,
    task_id: String,
    commit_hash: String,
) -> Result<git_ops::GitStatus, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    flatten_join(
        tokio::task::spawn_blocking(move || {
            git_ops::get_commit_files(&t.worktree_path, &commit_hash)
        })
        .await,
    )
}

#[tauri::command]
pub async fn get_commit_file_diff(
    pool: State<'_, SqlitePool>,
    task_id: String,
    commit_hash: String,
    file_path: String,
    context_lines: Option<u32>,
    ignore_whitespace: Option<bool>,
) -> Result<git_ops::FileDiff, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    flatten_join(
        tokio::task::spawn_blocking(move || {
            git_ops::get_commit_file_diff(
                &t.worktree_path,
                &commit_hash,
                &file_path,
                context_lines,
                ignore_whitespace,
            )
        })
        .await,
    )
}

#[tauri::command]
pub async fn get_file_diff_contents(
    pool: State<'_, SqlitePool>,
    task_id: String,
    file_path: String,
) -> Result<git_ops::DiffContents, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    flatten_join(
        tokio::task::spawn_blocking(move || {
            git_ops::get_file_diff_contents(&t.worktree_path, &file_path)
        })
        .await,
    )
}

#[tauri::command]
pub async fn get_commit_file_contents(
    pool: State<'_, SqlitePool>,
    task_id: String,
    commit_hash: String,
    file_path: String,
) -> Result<git_ops::DiffContents, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    flatten_join(
        tokio::task::spawn_blocking(move || {
            git_ops::get_commit_file_contents(&t.worktree_path, &commit_hash, &file_path)
        })
        .await,
    )
}

// ---------------------------------------------------------------------------
// GitHub
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn check_github(
    pool: State<'_, SqlitePool>,
    task_id: String,
) -> Result<Option<github::GitHubRepo>, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    flatten_join(
        tokio::task::spawn_blocking(move || github::detect_github_repo(&t.worktree_path)).await,
    )
}

#[tauri::command]
pub async fn create_pull_request(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    task_id: String,
    title: String,
    body: String,
    base: String,
) -> Result<github::PrInfo, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    let pr = flatten_join(
        tokio::task::spawn_blocking(move || {
            github::create_pr(&t.worktree_path, &title, &body, &base)
        })
        .await,
    )?;
    db::invalidate_github_cache(pool.inner(), &task_id, &["overview"]).await?;
    emit_github_remote_invalidated(&app, &task_id, &["overview"]);
    Ok(pr)
}

#[tauri::command]
pub async fn mark_pr_ready(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    task_id: String,
) -> Result<(), String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    flatten_join(
        tokio::task::spawn_blocking(move || github::mark_pr_ready(&t.worktree_path)).await,
    )?;
    db::invalidate_github_cache(pool.inner(), &task_id, &["overview"]).await?;
    emit_github_remote_invalidated(&app, &task_id, &["overview"]);
    Ok(())
}

#[tauri::command]
pub async fn merge_pull_request(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    db_tx: State<'_, db::DbWriteTx>,
    task_id: String,
    force: Option<bool>,
    delete_branch: Option<bool>,
) -> Result<(), String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    let force = force.unwrap_or(false);
    let delete_branch = delete_branch.unwrap_or(false);
    let wt = t.worktree_path.clone();
    let tid = t.id.clone();
    let tx = db_tx.inner().clone();
    flatten_join(
        tokio::task::spawn_blocking(move || {
            if let Ok(sha) = worktree::get_head_sha(&wt) {
                let _ = tx.try_send(db::DbWrite::SetLastPushedSha { id: tid, sha });
            }
            github::merge_pr(&wt, force, delete_branch)
        })
        .await,
    )?;
    db::invalidate_github_cache(
        pool.inner(),
        &task_id,
        &["overview", "actions", "jobs", "logs"],
    )
    .await?;
    emit_git_local_changed(&app, &task_id);
    emit_github_remote_invalidated(&app, &task_id, &["overview", "actions"]);
    Ok(())
}

#[tauri::command]
pub async fn get_pull_request(
    pool: State<'_, SqlitePool>,
    task_id: String,
) -> Result<Option<github::PrInfo>, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    flatten_join(
        tokio::task::spawn_blocking(move || github::get_pr_for_branch(&t.worktree_path)).await,
    )
}

#[tauri::command]
pub async fn git_ship(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    task_id: String,
    commit_message: String,
    pr_title: String,
    pr_body: String,
    base: String,
) -> Result<github::PrInfo, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    let pr = flatten_join(
        tokio::task::spawn_blocking(move || {
            // Stage all
            git_ops::stage_all(&t.worktree_path)?;
            // Commit (may fail if nothing to commit, that's ok for ship)
            let _ = git_ops::commit(&t.worktree_path, &commit_message);
            // Push
            git_ops::push_branch(&t.worktree_path)?;
            // Create PR
            github::create_pr(&t.worktree_path, &pr_title, &pr_body, &base)
        })
        .await,
    )?;
    db::invalidate_github_cache(
        pool.inner(),
        &task_id,
        &["overview", "actions", "jobs", "logs"],
    )
    .await?;
    emit_git_local_changed(&app, &task_id);
    emit_github_remote_invalidated(&app, &task_id, &["overview", "actions"]);
    Ok(pr)
}

#[tauri::command]
pub async fn get_ci_checks(
    pool: State<'_, SqlitePool>,
    task_id: String,
) -> Result<Vec<github::CiCheck>, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    flatten_join(tokio::task::spawn_blocking(move || github::get_ci_checks(&t.worktree_path)).await)
}

#[tauri::command]
pub async fn get_branch_url(
    pool: State<'_, SqlitePool>,
    task_id: String,
) -> Result<Option<String>, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    flatten_join(
        tokio::task::spawn_blocking(move || github::get_branch_url(&t.worktree_path)).await,
    )
}

#[tauri::command]
pub async fn has_conflicts(pool: State<'_, SqlitePool>, task_id: String) -> Result<bool, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    flatten_join(tokio::task::spawn_blocking(move || github::has_conflicts(&t.worktree_path)).await)
}

#[tauri::command]
pub async fn get_github_overview(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    task_id: String,
    mode: Option<String>,
) -> Result<github_remote::GitHubOverviewSnapshot, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;
    let mode = github_remote::RemoteFetchMode::parse(mode.as_deref());

    github_remote::get_overview(
        pool.inner(),
        &task_id,
        &t.worktree_path,
        mode,
        Some(github_remote_invalidator(&app)),
        Some(github_remote_debugger(&app)),
    )
    .await
}

// ---------------------------------------------------------------------------
// GitHub Actions (workflow runs)
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn get_github_actions(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    task_id: String,
    limit: Option<u32>,
    mode: Option<String>,
) -> Result<github_remote::GitHubActionsSnapshot, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;
    let limit = limit.unwrap_or(25);
    let mode = github_remote::RemoteFetchMode::parse(mode.as_deref());

    github_remote::get_actions(
        pool.inner(),
        &task_id,
        &t.worktree_path,
        limit,
        mode,
        Some(github_remote_invalidator(&app)),
        Some(github_remote_debugger(&app)),
    )
    .await
}

#[tauri::command]
pub async fn get_github_workflow_jobs(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    task_id: String,
    run_id: u64,
    mode: Option<String>,
) -> Result<github_remote::WorkflowJobsSnapshot, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;
    let mode = github_remote::RemoteFetchMode::parse(mode.as_deref());

    github_remote::get_workflow_jobs(
        pool.inner(),
        &task_id,
        &t.worktree_path,
        run_id,
        mode,
        Some(github_remote_invalidator(&app)),
        Some(github_remote_debugger(&app)),
    )
    .await
}

#[tauri::command]
pub async fn get_github_workflow_log(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    task_id: String,
    job_id: u64,
    max_bytes: Option<u32>,
    mode: Option<String>,
) -> Result<github_remote::WorkflowLogSnapshot, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;
    let mode = github_remote::RemoteFetchMode::parse(mode.as_deref());

    github_remote::get_workflow_log(
        pool.inner(),
        &task_id,
        &t.worktree_path,
        job_id,
        max_bytes.unwrap_or(0) as usize,
        mode,
        Some(github_remote_invalidator(&app)),
        Some(github_remote_debugger(&app)),
    )
    .await
}

#[tauri::command]
pub async fn list_workflow_runs(
    pool: State<'_, SqlitePool>,
    task_id: String,
    limit: Option<u32>,
) -> Result<Vec<github::WorkflowRun>, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;
    let limit = limit.unwrap_or(25);

    flatten_join(
        tokio::task::spawn_blocking(move || {
            github::list_workflow_runs_for_branch(&t.worktree_path, limit)
        })
        .await,
    )
}

#[tauri::command]
pub async fn list_workflow_jobs(
    pool: State<'_, SqlitePool>,
    task_id: String,
    run_id: u64,
) -> Result<Vec<github::WorkflowJob>, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    flatten_join(
        tokio::task::spawn_blocking(move || github::list_jobs_for_run(&t.worktree_path, run_id))
            .await,
    )
}

#[tauri::command]
pub async fn get_workflow_failed_logs(
    pool: State<'_, SqlitePool>,
    task_id: String,
    _run_id: u64,
    job_id: u64,
    max_bytes: Option<u32>,
) -> Result<String, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;
    // Default 0 = "no truncation" (full log). Callers that need a tail (e.g. the
    // fix-prompt flow, which stuffs logs into a chat message) pass an explicit cap.
    let max_bytes = max_bytes.unwrap_or(0) as usize;

    flatten_join(
        tokio::task::spawn_blocking(move || {
            github::get_failed_step_logs(&t.worktree_path, job_id, max_bytes)
        })
        .await,
    )
}

#[tauri::command]
pub async fn rerun_workflow_run(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    task_id: String,
    run_id: u64,
    failed_only: Option<bool>,
) -> Result<(), String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;
    let failed_only = failed_only.unwrap_or(false);

    flatten_join(
        tokio::task::spawn_blocking(move || {
            github::rerun_workflow(&t.worktree_path, run_id, failed_only)
        })
        .await,
    )?;
    db::invalidate_github_cache(pool.inner(), &task_id, &["actions", "jobs", "logs"]).await?;
    emit_github_remote_invalidated(&app, &task_id, &["actions"]);
    Ok(())
}

#[tauri::command]
pub async fn rerun_workflow_job(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    task_id: String,
    job_id: u64,
) -> Result<(), String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    flatten_join(
        tokio::task::spawn_blocking(move || github::rerun_workflow_job(&t.worktree_path, job_id))
            .await,
    )?;
    db::invalidate_github_cache(pool.inner(), &task_id, &["actions", "jobs", "logs"]).await?;
    emit_github_remote_invalidated(&app, &task_id, &["actions"]);
    Ok(())
}

#[tauri::command]
pub async fn cancel_workflow_run(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    task_id: String,
    run_id: u64,
) -> Result<(), String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    flatten_join(
        tokio::task::spawn_blocking(move || github::cancel_workflow(&t.worktree_path, run_id))
            .await,
    )?;
    db::invalidate_github_cache(pool.inner(), &task_id, &["actions", "jobs", "logs"]).await?;
    emit_github_remote_invalidated(&app, &task_id, &["actions"]);
    Ok(())
}

// ---------------------------------------------------------------------------
// PTY / Terminal
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn pty_spawn(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    pty_map: State<'_, ActivePtyMap>,
    task_id: String,
    rows: u16,
    cols: u16,
    initial_command: Option<String>,
    direct_command: Option<bool>,
    is_start_command: Option<bool>,
) -> Result<pty::SpawnResult, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    let repo_path = db::get_repo_path_for_task(pool.inner(), &task_id).await?;
    // Shells and the start command run on the project's accounts, so `claude`
    // typed in a client's worktree uses the client's login.
    let project_env = task::project_account_env(&app, &t.project_id).await?;
    let env = worktree::task_env(t.port_offset, &repo_path, project_env);
    let map = pty_map.inner().clone();
    let direct = direct_command.unwrap_or(false);
    // Frontend sends is_start_command explicitly when spawning the project start
    // command. Fall back to `direct` for older callers that conflated the two.
    let start_cmd = is_start_command.unwrap_or(direct);
    let name_override = if start_cmd {
        Some("Dev Server".to_string())
    } else {
        None
    };
    flatten_join(
        tokio::task::spawn_blocking(move || {
            pty::spawn_pty(
                app,
                map,
                task_id,
                t.worktree_path,
                rows,
                cols,
                initial_command,
                env,
                direct,
                name_override,
                start_cmd,
                None,
            )
        })
        .await,
    )
}

#[tauri::command]
pub fn pty_listen(
    window: tauri::WebviewWindow,
    pty_map: State<'_, ActivePtyMap>,
    terminal_id: String,
    after_seq: u64,
) -> Result<(), String> {
    let handle = pty_map
        .get(&terminal_id)
        .ok_or_else(|| format!("Terminal {terminal_id} not found"))?;
    let redraw = handle.output.attach(window.label(), after_seq);
    drop(handle);
    if redraw {
        crate::pty::request_redraw(&pty_map, &terminal_id);
    }
    Ok(())
}

/// Stop streaming a terminal's output to this window (its xterm view was
/// unmounted). Output keeps accumulating in the bounded replay buffer;
/// `pty_listen` resumes from the xterm's checkpoint.
#[tauri::command]
pub fn pty_unlisten(
    window: tauri::WebviewWindow,
    pty_map: State<'_, ActivePtyMap>,
    terminal_id: String,
) {
    if let Some(handle) = pty_map.get(&terminal_id) {
        handle.output.detach(window.label());
    }
}

#[tauri::command]
pub fn pty_ack(
    window: tauri::WebviewWindow,
    pty_map: State<'_, ActivePtyMap>,
    terminal_id: String,
    sequence: u64,
) {
    if let Some(handle) = pty_map.get(&terminal_id) {
        handle.output.acknowledge(window.label(), sequence);
    }
}

#[tauri::command]
pub async fn pty_write(
    app: AppHandle,
    pty_map: State<'_, ActivePtyMap>,
    terminal_id: String,
    data: String,
) -> Result<(), String> {
    if data.contains('\u{3}') || data == "\u{1b}" {
        crate::activity::terminal_interrupt(&app, &terminal_id);
    }
    let map = pty_map.inner().clone();
    flatten_join(
        tokio::task::spawn_blocking(move || pty::write_pty(&map, &terminal_id, data.as_bytes()))
            .await,
    )
}

#[tauri::command]
pub async fn pty_resize(
    pty_map: State<'_, ActivePtyMap>,
    terminal_id: String,
    rows: u16,
    cols: u16,
) -> Result<(), String> {
    let map = pty_map.inner().clone();
    flatten_join(
        tokio::task::spawn_blocking(move || pty::resize_pty(&map, &terminal_id, rows, cols)).await,
    )
}

#[tauri::command]
pub async fn pty_close(
    pty_map: State<'_, ActivePtyMap>,
    terminal_id: String,
) -> Result<(), String> {
    let map = pty_map.inner().clone();
    flatten_join(tokio::task::spawn_blocking(move || pty::close_pty(&map, &terminal_id)).await)
}

/// Return all PTYs currently alive for a task, along with their replay buffers.
/// Called by a freshly-opened task window to hydrate its local terminal store
/// so the user sees existing shells (and their scrollback) instead of a new one
/// being spawned.
#[tauri::command]
pub async fn pty_list_for_task(
    pty_map: State<'_, ActivePtyMap>,
    ct_map: State<'_, ClaudeTerminalMap>,
    task_id: String,
) -> Result<Vec<pty::PtyListEntry>, String> {
    let map = pty_map.inner().clone();
    // A session's Claude terminal belongs to the session view, never the panel.
    let session_owned: std::collections::HashSet<String> =
        ct_map.iter().map(|e| e.value().terminal_id.clone()).collect();
    flatten_join(
        tokio::task::spawn_blocking(move || {
            Ok(pty::panel_terminals(pty::list_for_task(&map, &task_id), &session_owned))
        })
        .await,
    )
}

// ---------------------------------------------------------------------------
// Claude terminal mode
// ---------------------------------------------------------------------------

/// Open a Claude Code PTY for a session. Spawns `claude --resume <id>` in a
/// real terminal and starts tailing the on-disk JSONL so new messages still
/// reach the DB-backed UI view.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn claude_terminal_open(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    app_data: State<'_, crate::blob::AppDataDir>,
    db_tx: State<'_, DbWriteTx>,
    pty_map: State<'_, ActivePtyMap>,
    ct_map: State<'_, ClaudeTerminalMap>,
    session_id: String,
    rows: u16,
    cols: u16,
    initial_prompt: Option<String>,
) -> Result<OpenClaudeTerminalResult, String> {
    claude_terminal::open_claude_terminal(
        app,
        pool.inner(),
        app_data.0.clone(),
        db_tx.inner().clone(),
        pty_map.inner().clone(),
        ct_map.inner().clone(),
        session_id,
        rows,
        cols,
        initial_prompt,
    )
    .await
}

/// Close the Claude PTY for a session: kill the child process and stop the
/// transcript tailer. Idempotent.
#[tauri::command]
pub async fn claude_terminal_close(
    pty_map: State<'_, ActivePtyMap>,
    ct_map: State<'_, ClaudeTerminalMap>,
    session_id: String,
) -> Result<(), String> {
    claude_terminal::close_claude_terminal(
        pty_map.inner().clone(),
        ct_map.inner().clone(),
        session_id,
    )
    .await
}

// ---------------------------------------------------------------------------
// Clipboard
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn read_clipboard() -> Result<String, String> {
    flatten_join(
        tokio::task::spawn_blocking(|| {
            #[cfg(target_os = "macos")]
            let output = std::process::Command::new("pbpaste").output();
            #[cfg(target_os = "linux")]
            let output = std::process::Command::new("xclip")
                .args(["-selection", "clipboard", "-o"])
                .output();
            #[cfg(target_os = "windows")]
            let output = std::process::Command::new("powershell")
                .args(["-command", "Get-Clipboard"])
                .output();

            let output = output.map_err(|e| format!("Failed to read clipboard: {e}"))?;
            Ok(String::from_utf8_lossy(&output.stdout).to_string())
        })
        .await,
    )
}

/// Clipboard contents shaped for pasting: Finder files, an image saved to a
/// temp file, or text.
#[tauri::command]
pub async fn read_clipboard_paste() -> Result<crate::clipboard::ClipboardPaste, String> {
    crate::clipboard::read_paste().await
}

#[tauri::command]
pub async fn write_clipboard(text: String) -> Result<(), String> {
    crate::clipboard::write_text(text).await
}

fn ext_for_mime(mime_type: &str) -> &'static str {
    match mime_type {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => "png",
    }
}

fn request_bytes<'a>(request: &'a tauri::ipc::Request<'_>) -> Result<&'a [u8], String> {
    match request.body() {
        tauri::ipc::InvokeBody::Raw(bytes) => Ok(bytes.as_slice()),
        _ => Err("Expected raw binary body".to_string()),
    }
}

fn header_str(request: &tauri::ipc::Request<'_>, name: &str) -> Option<String> {
    request
        .headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
}

#[tauri::command]
pub async fn copy_image_to_clipboard(request: tauri::ipc::Request<'_>) -> Result<(), String> {
    let mime_type = header_str(&request, "mime-type").ok_or("Missing mime-type header")?;
    let bytes = request_bytes(&request)?;

    #[cfg(target_os = "macos")]
    {
        let ext = ext_for_mime(&mime_type);
        let owned = bytes.to_vec();
        flatten_join(
            tokio::task::spawn_blocking(move || {
                let tmp =
                    std::env::temp_dir().join(format!("verun-clip-{}.{}", Uuid::new_v4(), ext));
                std::fs::write(&tmp, &owned)
                    .map_err(|e| format!("Failed to write temp file: {e}"))?;
                let posix = tmp.to_string_lossy().replace('"', "\\\"");
                // PNGf is the universal pasteboard image flavor on macOS; AppKit will
                // accept jpeg/gif/webp bytes flagged this way for the standard image pasteboards
                // we whitelist on the frontend.
                let script = format!(
                    "set the clipboard to (read (POSIX file \"{}\") as «class PNGf»)",
                    posix
                );
                let result = std::process::Command::new("osascript")
                    .args(["-e", &script])
                    .output();
                let _ = std::fs::remove_file(&tmp);
                let output = result.map_err(|e| format!("Failed to run osascript: {e}"))?;
                if !output.status.success() {
                    return Err(format!(
                        "osascript failed: {}",
                        String::from_utf8_lossy(&output.stderr)
                    ));
                }
                Ok(())
            })
            .await,
        )
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (bytes, mime_type);
        Err("Image clipboard copy is only supported on macOS".to_string())
    }
}

#[tauri::command]
pub async fn write_binary_file(request: tauri::ipc::Request<'_>) -> Result<(), String> {
    let path = header_str(&request, "path").ok_or("Missing path header")?;
    let bytes = request_bytes(&request)?;
    tokio::fs::write(&path, bytes)
        .await
        .map_err(|e| format!("Failed to write file: {e}"))
}

// ---------------------------------------------------------------------------
// Accounts
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn list_accounts(pool: State<'_, SqlitePool>) -> Result<AccountsSnapshot, String> {
    let user_home = account_user_home().map_err(|e| e.to_ipc())?;
    accounts_manage::snapshot(pool.inner(), &user_home).await
}

#[tauri::command]
pub async fn create_account(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    db_tx: State<'_, DbWriteTx>,
    secrets: State<'_, crate::accounts::Secrets>,
    app_data: State<'_, crate::blob::AppDataDir>,
    input: NewAccountInput,
) -> Result<AccountsSnapshot, String> {
    let user_home = account_user_home().map_err(|e| e.to_ipc())?;
    let (_, turn) = accounts_manage::create_account(
        pool.inner(),
        db_tx.inner(),
        secrets.0.clone(),
        &app_data.0,
        &user_home,
        input,
        Uuid::new_v4().to_string(),
        task::epoch_ms(),
    )
    .await
    .map_err(|e| e.to_ipc())?;
    publish_accounts(&turn, &app, pool.inner(), &user_home).await
}

#[tauri::command]
pub async fn update_account(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    db_tx: State<'_, DbWriteTx>,
    secrets: State<'_, crate::accounts::Secrets>,
    input: UpdateAccountInput,
) -> Result<AccountsSnapshot, String> {
    let user_home = account_user_home().map_err(|e| e.to_ipc())?;
    let (_, turn) =
        accounts_manage::update_account(pool.inner(), db_tx.inner(), secrets.0.clone(), input)
            .await
            .map_err(|e| e.to_ipc())?;
    publish_accounts(&turn, &app, pool.inner(), &user_home).await
}

#[tauri::command]
pub async fn remove_account(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    db_tx: State<'_, DbWriteTx>,
    secrets: State<'_, crate::accounts::Secrets>,
    account_id: String,
    delete_dir: bool,
) -> Result<AccountsSnapshot, String> {
    let user_home = account_user_home().map_err(|e| e.to_ipc())?;
    let app_handle = &app;
    let turn = accounts_manage::remove_account(
        pool.inner(),
        db_tx.inner(),
        secrets.0.clone(),
        &account_id,
        delete_dir,
        task::epoch_ms(),
        |session_ids| async move {
            task::stop_sessions(
                app_handle.state::<ActiveMap>().inner(),
                app_handle.state::<ActivePtyMap>().inner(),
                app_handle.state::<ClaudeTerminalMap>().inner(),
                &session_ids,
            )
            .await;
        },
    )
    .await
    .map_err(|e| e.to_ipc())?;
    publish_accounts(&turn, &app, pool.inner(), &user_home).await
}

#[tauri::command]
pub async fn set_project_account(
    app: AppHandle,
    pool: State<'_, SqlitePool>,
    db_tx: State<'_, DbWriteTx>,
    project_id: String,
    agent_type: String,
    account_id: Option<String>,
) -> Result<AccountsSnapshot, String> {
    let user_home = account_user_home().map_err(|e| e.to_ipc())?;
    let turn = accounts_manage::set_project_account(
        pool.inner(),
        db_tx.inner(),
        &project_id,
        &agent_type,
        account_id,
    )
    .await
    .map_err(|e| e.to_ipc())?;
    publish_accounts(&turn, &app, pool.inner(), &user_home).await
}

/// Opens a PTY that runs the harness's own login or logout command on the
/// account. One at a time: a second start is refused while the first terminal's
/// process is still running. When the terminal ends, every window gets the
/// accounts as they are then (`accounts-changed`).
#[tauri::command]
pub async fn start_account_terminal(
    app: AppHandle,
    account_id: String,
    action: AccountTerminalAction,
    rows: u16,
    cols: u16,
) -> Result<AccountTerminal, String> {
    accounts_login::start(&app, &account_id, action, rows, cols)
        .await
        .map_err(|e| e.to_ipc())
}

// ---------------------------------------------------------------------------
// Utility
// ---------------------------------------------------------------------------

pub use crate::agent::AgentSkill;

#[tauri::command]
pub async fn list_agent_skills(
    pool: State<'_, SqlitePool>,
    agent_kind: String,
    scan_root: Option<String>,
    account_id: Option<String>,
) -> Result<Vec<AgentSkill>, String> {
    let kind = crate::agent::AgentKind::parse(&agent_kind);
    if !kind.implementation().supports_skills() {
        return Ok(vec![]);
    }
    let Some(agent_home) = skills_home(
        &pool,
        kind,
        account_id.as_deref(),
        claude_home::process_default(),
    )
    .await?
    else {
        return Ok(vec![]);
    };
    tokio::task::spawn_blocking(move || {
        let agent = kind.implementation();
        let root = scan_root.as_deref().map(std::path::Path::new);
        agent.discover_skills(root, &agent_home)
    })
    .await
    .map_err(|e| format!("skill discovery task failed: {e}"))
}

/// The config root `list_agent_skills` scans for harness `kind` on a session of
/// `account_id`. Claude's is the home of the session's account. No other
/// harness discovers skills yet, so those get the user's home. `None`: there
/// is no `$HOME` to look in, so no skills to list, as ever for the Default
/// account. Only an account that can't be found is an error.
///
/// `process_default` is `claude_home::process_default()`, passed in so tests
/// skip the process env.
async fn skills_home(
    pool: &SqlitePool,
    kind: crate::agent::AgentKind,
    account_id: Option<&str>,
    process_default: Option<ClaudeHome>,
) -> Result<Option<std::path::PathBuf>, String> {
    // Only a harness that lives in a Claude home has one to resolve, and its
    // account says which. Another harness's account is not a Claude account.
    if !kind.implementation().uses_claude_jsonl() {
        return Ok(std::env::var_os("HOME").map(std::path::PathBuf::from));
    }
    if account_id.is_none() && process_default.is_none() {
        return Ok(None);
    }
    let home = claude_home::for_account_with_default(pool, account_id, process_default).await?;
    Ok(Some(home.root().to_path_buf()))
}

#[tauri::command]
pub async fn reload_env_path() -> Result<(), String> {
    // Run on a blocking thread so we don't stall the tokio runtime — the
    // shell capture is ~50ms but a hostile .zshrc could take longer.
    tokio::task::spawn_blocking(crate::env_path::reload_now)
        .await
        .map_err(|e| format!("reload task failed: {e}"))
}

#[tauri::command]
pub async fn check_agent(agent_type: String) -> Result<String, String> {
    tokio::task::spawn_blocking(move || {
        let agent = crate::agent::AgentKind::parse(&agent_type).implementation();
        check_agent_impl(&*agent)
    })
    .await
    .map_err(|e| format!("spawn_blocking failed: {e}"))?
}

fn check_agent_impl(agent: &dyn crate::agent::Agent) -> Result<String, String> {
    let output = std::process::Command::new(agent.cli_binary())
        .args(agent.version_args())
        .output()
        .map_err(|_| {
            format!(
                "{} CLI not found. {}",
                agent.display_name(),
                agent.install_hint()
            )
        })?;
    if !output.status.success() {
        return Err(format!("{} CLI returned an error", agent.display_name()));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Cached agent detection result — populated once at startup, refreshed on demand.
pub type AgentCache = std::sync::Arc<std::sync::RwLock<Vec<AgentInfo>>>;

pub fn new_agent_cache() -> AgentCache {
    std::sync::Arc::new(std::sync::RwLock::new(Vec::new()))
}

/// Reload the user's shell PATH, then detect installed agents and store
/// the result in the cache. The ordering is load-bearing: GUI-launched
/// apps on macOS start with a stripped PATH, so running detection first
/// would mark agents installed in nvm/homebrew/~/.local/bin as missing.
pub async fn init_agents_cache<R, D>(cache: AgentCache, reload_path: R, detect: D) -> Vec<AgentInfo>
where
    R: FnOnce() + Send + 'static,
    D: FnOnce() -> Vec<AgentInfo> + Send + 'static,
{
    let agents = tokio::task::spawn_blocking(move || {
        reload_path();
        detect()
    })
    .await
    .unwrap_or_default();
    *cache.write().unwrap() = agents.clone();
    agents
}

/// Blocking detection of all agents — probes every harness in parallel via scoped threads.
pub fn detect_all_agents() -> Vec<AgentInfo> {
    std::thread::scope(|scope| {
        let handles: Vec<_> = crate::agent::AgentKind::all()
            .iter()
            .map(|&kind| {
                scope.spawn(move || {
                    let agent = kind.implementation();
                    let cli_version = check_agent_impl(&*agent).ok();
                    let installed = cli_version.is_some();

                    let models = if installed {
                        agent
                            .model_list_args()
                            .and_then(|args| {
                                std::process::Command::new(agent.cli_binary())
                                    .args(&args)
                                    .output()
                                    .ok()
                            })
                            .map(|out| {
                                agent.parse_model_list(&String::from_utf8_lossy(&out.stdout))
                            })
                            .filter(|v| !v.is_empty())
                            .unwrap_or_else(|| agent.available_models())
                    } else {
                        agent.available_models()
                    };

                    AgentInfo {
                        id: kind.as_str().to_string(),
                        name: agent.display_name().to_string(),
                        install_hint: agent.install_hint().to_string(),
                        update_hint: agent.update_hint().to_string(),
                        docs_url: agent.docs_url().to_string(),
                        models,
                        installed,
                        cli_version,
                        supports_streaming: agent.supports_streaming(),
                        supports_resume: agent.supports_resume(),
                        supports_plan_mode: agent.supports_plan_mode(),
                        supports_model_selection: agent.supports_model_selection(),
                        supports_effort: agent.supports_effort(),
                        supports_skills: agent.supports_skills(),
                        supports_attachments: agent.supports_attachments(),
                        supports_fork: agent.supports_fork(),
                        account_support: account_support_info(&*agent),
                    }
                })
            })
            .collect();
        handles
            .into_iter()
            .filter_map(|h| h.join().ok())
            .collect()
    })
}

#[tauri::command]
pub async fn list_available_agents(cache: State<'_, AgentCache>) -> Result<Vec<AgentInfo>, String> {
    Ok(cache.read().unwrap().clone())
}

/// Kick off a background re-detection and return immediately.
/// Results arrive via the `agents-updated` event.
#[tauri::command]
pub async fn refresh_agents(
    cache: State<'_, AgentCache>,
    app: tauri::AppHandle,
) -> Result<(), String> {
    let cache = std::sync::Arc::clone(&*cache);
    tauri::async_runtime::spawn(async move {
        let agents = init_agents_cache(cache, crate::env_path::reload_now, detect_all_agents).await;
        let _ = app.emit("agents-updated", agents);
    });
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentInfo {
    pub id: String,
    pub name: String,
    pub install_hint: String,
    pub update_hint: String,
    pub docs_url: String,
    pub models: Vec<crate::agent::ModelOption>,
    pub installed: bool,
    pub cli_version: Option<String>,
    pub supports_streaming: bool,
    pub supports_resume: bool,
    pub supports_plan_mode: bool,
    pub supports_model_selection: bool,
    pub supports_effort: bool,
    pub supports_skills: bool,
    pub supports_attachments: bool,
    pub supports_fork: bool,
    pub account_support: Option<AccountSupportInfo>,
}

/// What the UI needs to know about a harness's added accounts: which buttons
/// to offer and what to say beside them.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AccountSupportInfo {
    pub login: bool,
    pub logout: bool,
    pub existing_dir: bool,
    pub required_secret: Option<String>,
    pub login_hint: Option<String>,
    pub logout_hint: Option<String>,
    pub min_cli_version: Option<String>,
    pub blocked_reason: Option<String>,
}

/// The account support of `agent` as the UI sees it, or `None` for a harness
/// without added accounts.
pub fn account_support_info(agent: &dyn crate::agent::Agent) -> Option<AccountSupportInfo> {
    let profile = agent.account_profile()?;
    Some(AccountSupportInfo {
        login: profile.login_args.is_some(),
        logout: profile.logout_args.is_some(),
        existing_dir: profile.allows_existing_dir,
        required_secret: profile.required_secret.map(str::to_string),
        login_hint: profile.login_hint.map(str::to_string),
        logout_hint: profile.logout_hint.map(str::to_string),
        min_cli_version: profile.min_cli_version.map(str::to_string),
        blocked_reason: agent.account_blocked_reason(),
    })
}

#[tauri::command]
pub async fn list_worktree_files(
    pool: State<'_, SqlitePool>,
    task_id: String,
) -> Result<Vec<String>, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    flatten_join(
        tokio::task::spawn_blocking(move || {
            let output = std::process::Command::new("git")
                .current_dir(&t.worktree_path)
                .env_remove("GIT_DIR")
                .env_remove("GIT_INDEX_FILE")
                .env_remove("GIT_WORK_TREE")
                .args(["ls-files", "--cached", "--others", "--exclude-standard"])
                .output()
                .map_err(|e| format!("Failed to list files: {e}"))?;

            if !output.status.success() {
                return Err(format!(
                    "git ls-files failed: {}",
                    String::from_utf8_lossy(&output.stderr)
                ));
            }

            Ok(String::from_utf8_lossy(&output.stdout)
                .lines()
                .map(|l| l.to_string())
                .collect())
        })
        .await,
    )
}

/// Returns worktree-relative paths that `git check-ignore` reports as ignored.
/// Empty `paths` yields an empty set. Exit status 1 (nothing ignored) is normal.
fn git_check_ignore_matching(
    worktree_path: &str,
    paths: &[String],
) -> Result<std::collections::HashSet<String>, String> {
    use std::collections::HashSet;
    use std::io::Write;

    if paths.is_empty() {
        return Ok(HashSet::new());
    }

    let mut cmd = std::process::Command::new("git");
    cmd.current_dir(worktree_path)
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_WORK_TREE")
        .args(["check-ignore", "--stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to run git check-ignore: {e}"))?;
    {
        let stdin = child.stdin.as_mut().unwrap();
        for p in paths {
            writeln!(stdin, "{p}").ok();
        }
    }

    let output = child
        .wait_with_output()
        .map_err(|e| format!("git check-ignore failed: {e}"))?;

    // git check-ignore exits 1 if no paths are ignored — not an error
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|l| l.to_string())
        .collect())
}

#[tauri::command]
pub async fn check_gitignored(
    pool: State<'_, SqlitePool>,
    task_id: String,
    paths: Vec<String>,
) -> Result<Vec<String>, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    flatten_join(
        tokio::task::spawn_blocking(move || {
            git_check_ignore_matching(&t.worktree_path, &paths).map(|s| s.into_iter().collect())
        })
        .await,
    )
}

#[tauri::command]
pub async fn read_text_file(path: String) -> Result<String, String> {
    let expanded = crate::bts_scaffold::expand_tilde(&path)?;
    tokio::fs::read_to_string(&expanded)
        .await
        .map_err(|e| format!("Failed to read {path}: {e}"))
}

fn file_manager_command(
    path: &std::path::Path,
    is_dir: bool,
    reveal: bool,
) -> (&'static str, Vec<String>) {
    let reveal_item = reveal || !is_dir;
    let path_str = path.to_string_lossy().into_owned();

    #[cfg(target_os = "macos")]
    if reveal_item {
        ("open", vec!["-R".to_string(), path_str])
    } else {
        ("open", vec![path_str])
    }

    #[cfg(target_os = "linux")]
    if reveal_item {
        let target = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or(path_str);
        ("xdg-open", vec![target])
    } else {
        ("xdg-open", vec![path_str])
    }

    #[cfg(target_os = "windows")]
    if reveal_item {
        ("explorer", vec![format!("/select,{path_str}")])
    } else {
        ("explorer", vec![path_str])
    }
}

#[tauri::command]
pub async fn open_in_finder(path: String, reveal: Option<bool>) -> Result<(), String> {
    let is_dir = tokio::fs::metadata(&path)
        .await
        .map(|m| m.is_dir())
        .unwrap_or(false);
    let (program, args) =
        file_manager_command(std::path::Path::new(&path), is_dir, reveal.unwrap_or(false));

    std::process::Command::new(program)
        .args(args)
        .spawn()
        .map_err(|e| format!("Failed to open file manager: {e}"))?;
    Ok(())
}

#[tauri::command]
pub async fn open_in_app(path: String, app: String) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let result = std::process::Command::new("open")
        .arg("-a")
        .arg(&app)
        .arg(&path)
        .spawn();
    #[cfg(not(target_os = "macos"))]
    let result = std::process::Command::new(&app).arg(&path).spawn();

    result.map_err(|e| format!("Failed to open {app}: {e}"))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// File tree
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileEntry {
    pub name: String,
    pub relative_path: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size: Option<u64>,
    pub is_gitignored: bool,
}

/// Build a `FileEntry` for a single path, resolving symlinks so that a link
/// pointing at a directory is reported as a directory (letting the UI expand it).
/// Broken symlinks keep `is_symlink = true` and fall back to `is_dir = false`.
fn build_file_entry(
    entry_path: &std::path::Path,
    worktree: &std::path::Path,
) -> std::io::Result<FileEntry> {
    let link_meta = std::fs::symlink_metadata(entry_path)?;
    let is_symlink = link_meta.file_type().is_symlink();

    // For symlinks, resolve to decide whether the target is a directory.
    let target_meta = if is_symlink {
        std::fs::metadata(entry_path).ok()
    } else {
        Some(link_meta.clone())
    };

    let is_dir = target_meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
    let size = target_meta
        .as_ref()
        .and_then(|m| if m.is_file() { Some(m.len()) } else { None });

    let name = entry_path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let relative_path = entry_path
        .strip_prefix(worktree)
        .unwrap_or(entry_path)
        .to_string_lossy()
        .to_string();

    Ok(FileEntry {
        name,
        relative_path,
        is_dir,
        is_symlink,
        size,
        is_gitignored: false,
    })
}

#[tauri::command]
pub async fn list_directory(
    pool: State<'_, SqlitePool>,
    task_id: String,
    relative_path: String,
) -> Result<Vec<FileEntry>, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    flatten_join(
        tokio::task::spawn_blocking(move || {
            let base = std::path::Path::new(&t.worktree_path).join(&relative_path);
            if !base.is_dir() {
                return Err(format!("Directory not found: {relative_path}"));
            }

            let worktree_path = std::path::Path::new(&t.worktree_path);
            let mut entries = Vec::new();
            let read_dir =
                std::fs::read_dir(&base).map_err(|e| format!("Failed to read directory: {e}"))?;
            for result in read_dir {
                let dir_entry = result.map_err(|e| format!("Directory read error: {e}"))?;
                let path = dir_entry.path();
                let file_entry = build_file_entry(&path, worktree_path)
                    .map_err(|e| format!("Metadata error: {e}"))?;
                entries.push(file_entry);
            }

            // Sort: directories first, then alphabetical (case-insensitive)
            entries.sort_by(|a, b| {
                b.is_dir
                    .cmp(&a.is_dir)
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            });

            if t.is_git {
                let paths: Vec<String> = entries.iter().map(|e| e.relative_path.clone()).collect();
                if let Ok(ignored) = git_check_ignore_matching(&t.worktree_path, &paths) {
                    for e in &mut entries {
                        e.is_gitignored = ignored.contains(&e.relative_path);
                    }
                }
            }

            Ok(entries)
        })
        .await,
    )
}

#[tauri::command]
pub async fn read_worktree_file(
    pool: State<'_, SqlitePool>,
    task_id: String,
    relative_path: String,
    max_bytes: Option<u64>,
) -> Result<String, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    let full_path = std::path::Path::new(&t.worktree_path).join(&relative_path);

    // Safety: ensure the resolved path is within the worktree (async to avoid blocking tokio workers).
    let canonical_base = tokio::fs::canonicalize(&t.worktree_path)
        .await
        .map_err(|e| format!("Cannot resolve worktree: {e}"))?;
    if let Ok(canonical_file) = tokio::fs::canonicalize(&full_path).await {
        if !canonical_file.starts_with(&canonical_base) {
            return Err("Path escapes worktree boundary".into());
        }
    }

    let limit = max_bytes.unwrap_or(50_000) as usize;
    let file = tokio::fs::File::open(&full_path)
        .await
        .map_err(|e| format!("Failed to read {relative_path}: {e}"))?;
    let mut bytes = Vec::with_capacity(limit.min(65_536) + 1);
    tokio::io::AsyncReadExt::read_to_end(
        &mut tokio::io::AsyncReadExt::take(file, (limit + 1) as u64),
        &mut bytes,
    )
    .await
    .map_err(|e| format!("Failed to read {relative_path}: {e}"))?;

    let truncated = bytes.len() > limit;
    let slice = if truncated {
        // Walk back up to 3 bytes if slicing landed mid UTF-8 codepoint.
        let mut end = limit;
        while end > 0 && (bytes[end] & 0b1100_0000) == 0b1000_0000 {
            end -= 1;
        }
        &bytes[..end]
    } else {
        &bytes[..]
    };

    let text = String::from_utf8(slice.to_vec())
        .map_err(|_| "Binary file — preview not available".to_string())?;

    if truncated {
        Ok(format!("{text}\n… (truncated)"))
    } else {
        Ok(text)
    }
}

#[tauri::command]
pub async fn resolve_worktree_file_path(
    pool: State<'_, SqlitePool>,
    task_id: String,
    relative_path: String,
) -> Result<String, String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    let full_path = std::path::Path::new(&t.worktree_path).join(&relative_path);

    let canonical_base = std::fs::canonicalize(&t.worktree_path)
        .map_err(|e| format!("Cannot resolve worktree: {e}"))?;
    let canonical_file =
        std::fs::canonicalize(&full_path).map_err(|e| format!("Cannot resolve file: {e}"))?;

    if !canonical_file.starts_with(&canonical_base) {
        return Err("Path escapes worktree boundary".into());
    }

    Ok(canonical_file.to_string_lossy().into_owned())
}

#[tauri::command]
pub async fn write_text_file(
    pool: State<'_, SqlitePool>,
    task_id: String,
    relative_path: String,
    content: String,
) -> Result<(), String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    let full_path = std::path::Path::new(&t.worktree_path).join(&relative_path);

    // Safety: ensure the resolved path is within the worktree
    let canonical_base = std::fs::canonicalize(&t.worktree_path)
        .map_err(|e| format!("Cannot resolve worktree: {e}"))?;
    if let Ok(canonical_file) = std::fs::canonicalize(full_path.parent().unwrap_or(&full_path)) {
        if !canonical_file.starts_with(&canonical_base) {
            return Err("Path escapes worktree boundary".into());
        }
    }

    tokio::fs::write(&full_path, &content)
        .await
        .map_err(|e| format!("Failed to write {relative_path}: {e}"))
}

/// Save a session's plan after the user edited it in the plan review. Agents
/// keep plans in Claude's home or in the worktree, and nothing else may be
/// written through here.
#[tauri::command]
pub async fn write_plan_file(
    pool: State<'_, SqlitePool>,
    session_id: String,
    path: String,
    content: String,
) -> Result<(), String> {
    let session = db::get_session(pool.inner(), &session_id)
        .await?
        .ok_or_else(|| format!("Session {session_id} not found"))?;
    let task = db::get_task(pool.inner(), &session.task_id)
        .await?
        .ok_or_else(|| format!("Task {} not found", session.task_id))?;
    let mut dirs = vec![std::path::PathBuf::from(task.worktree_path)];
    if let Ok(home) =
        crate::claude_home::for_account(pool.inner(), session.account_id.as_deref()).await
    {
        dirs.push(home.root().join("plans"));
    }
    flatten_join(
        tokio::task::spawn_blocking(move || {
            let file = validate_plan_write_path(std::path::Path::new(&path), &dirs)?;
            std::fs::write(&file, content).map_err(|e| format!("Failed to write {path}: {e}"))
        })
        .await,
    )
}

/// The real path of an existing markdown file inside one of `dirs`.
fn validate_plan_write_path(
    path: &std::path::Path,
    dirs: &[std::path::PathBuf],
) -> Result<std::path::PathBuf, String> {
    let file = std::fs::canonicalize(path)
        .map_err(|e| format!("Cannot resolve {}: {e}", path.display()))?;
    let is_markdown = file
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "md" | "markdown"));
    let is_inside = dirs
        .iter()
        .filter_map(|dir| std::fs::canonicalize(dir).ok())
        .any(|dir| file.starts_with(dir));
    if is_markdown && is_inside {
        Ok(file)
    } else {
        Err(format!("{} is not a plan file", path.display()))
    }
}

#[tauri::command]
pub async fn watch_worktree(
    pool: State<'_, SqlitePool>,
    watchers: State<'_, FileWatcherMap>,
    app: AppHandle,
    task_id: String,
) -> Result<(), String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;

    let watchers_arc = watchers.inner().clone();
    let worktree_path = t.worktree_path;
    flatten_join(
        tokio::task::spawn_blocking(move || {
            crate::watcher::start_watching(&watchers_arc, app, task_id, worktree_path)
        })
        .await,
    )
}

#[tauri::command]
pub async fn unwatch_worktree(
    watchers: State<'_, FileWatcherMap>,
    task_id: String,
) -> Result<(), String> {
    watchers.remove(&task_id);
    Ok(())
}

// ---------------------------------------------------------------------------
// LSP
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn lsp_start(
    lsp_map: State<'_, LspMap>,
    app: AppHandle,
    task_id: String,
    worktree_path: String,
) -> Result<(), String> {
    crate::lsp::start_server(&lsp_map, app, task_id, worktree_path).await
}

#[tauri::command]
pub async fn lsp_send(
    lsp_map: State<'_, LspMap>,
    task_id: String,
    message: String,
) -> Result<(), String> {
    crate::lsp::send_message(&lsp_map, &task_id, &message).await
}

#[tauri::command]
pub async fn lsp_stop(lsp_map: State<'_, LspMap>, task_id: String) -> Result<(), String> {
    crate::lsp::stop_server(&lsp_map, &task_id).await;
    Ok(())
}

#[tauri::command]
pub async fn tsgo_check_run(
    map: State<'_, TsgoCheckMap>,
    app: AppHandle,
    task_id: String,
    worktree_path: String,
) -> Result<(), String> {
    let binary = crate::lsp::resolve_lsp_binary(&app)?;
    crate::tsgo_check::run_check(&map, app, binary, task_id, worktree_path).await
}

#[tauri::command]
pub async fn tsgo_check_cancel(
    map: State<'_, TsgoCheckMap>,
    task_id: String,
) -> Result<(), String> {
    crate::tsgo_check::cancel(&map, &task_id);
    Ok(())
}

#[tauri::command]
pub async fn workspace_search_start(
    pool: State<'_, SqlitePool>,
    map: State<'_, SearchMap>,
    app: AppHandle,
    task_id: String,
    query: String,
    opts: Option<SearchOpts>,
) -> Result<(), String> {
    let t = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task {task_id} not found"))?;
    crate::file_search::start(
        map.inner().clone(),
        app,
        task_id,
        t.worktree_path,
        query,
        opts.unwrap_or_default(),
    )
    .await
}

#[tauri::command]
pub async fn workspace_search_cancel(
    map: State<'_, SearchMap>,
    task_id: String,
) -> Result<(), String> {
    crate::file_search::cancel(&map, &task_id);
    Ok(())
}

#[tauri::command]
pub async fn quit_app(
    active: State<'_, ActiveMap>,
    pty_map: State<'_, ActivePtyMap>,
) -> Result<(), String> {
    stop_all_sessions(&active, &pty_map).await;
    std::process::exit(0);
}

/// Whether restarting for an update will keep every live session and terminal
/// running uninterrupted via detached `verun-shim` processes.
#[tauri::command]
pub fn can_preserve_sessions_on_restart(
    active: State<'_, ActiveMap>,
    pty_map: State<'_, ActivePtyMap>,
) -> bool {
    !task::has_unshimmed_running(&active) && !crate::pty::has_unshimmed_running(&pty_map)
}

/// Restart into an installed update: detach every shimmed session and PTY so
/// ongoing turns, Claude TUIs, shells, and dev servers continue untouched,
/// flush all queued SQLite writes, then relaunch into the updated bundle.
#[tauri::command]
pub async fn restart_for_update(
    app: AppHandle,
    active: State<'_, ActiveMap>,
    pty_map: State<'_, ActivePtyMap>,
    ct_map: State<'_, crate::claude_terminal::ClaudeTerminalMap>,
    activity: State<'_, crate::activity::ActivityStore>,
    app_data: State<'_, crate::blob::AppDataDir>,
    db_tx: State<'_, DbWriteTx>,
) -> Result<(), String> {
    #[cfg(unix)]
    crate::claude_terminal::save_detach_offsets(&ct_map, &activity, &app_data.0);
    #[cfg(not(unix))]
    let _ = (&ct_map, &activity, &app_data);
    tokio::join!(
        task::detach_all_sessions(&active),
        crate::pty::detach_all(&pty_map, std::time::Duration::from_secs(3)),
    );
    // Ensure every output line acked before detach is durably written to SQLite.
    let (flush_tx, flush_rx) = tokio::sync::oneshot::channel();
    if db_tx.send(db::DbWrite::Flush(flush_tx)).await.is_ok() {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(3), flush_rx).await;
    }
    crate::relaunch::relaunch(&app)
}

/// Let every agent save and exit before the app goes: chat CLIs get EOF then
/// SIGTERM, terminal ones a hang-up. Otherwise they die mid-write with the app.
async fn stop_all_sessions(active: &ActiveMap, pty_map: &ActivePtyMap) {
    let session_ids: Vec<String> = active.iter().map(|e| e.key().clone()).collect();
    let mut chats = tokio::task::JoinSet::new();
    for (_, mut proc) in session_ids.into_iter().filter_map(|sid| active.remove(&sid)) {
        chats.spawn(async move { task::graceful_shutdown(&mut proc.child, &proc.stdin).await });
    }
    tokio::join!(
        chats.join_all(),
        crate::pty::hang_up_all(pty_map, std::time::Duration::from_secs(3)),
    );
}

// ── Notifications ──────────────────────────────────────────────────────

/// Dev-only: directly emit the navigate-to-task event without going through
/// the notification system. Call from browser devtools to test click navigation:
///   await window.__TAURI_INTERNALS__.invoke('debug_navigate_to_task', { taskId: '...', sessionId: '...' })
#[cfg(debug_assertions)]
#[tauri::command]
pub async fn debug_navigate_to_task(
    app: AppHandle,
    task_id: String,
    session_id: String,
) -> Result<(), String> {
    #[derive(Clone, Serialize)]
    struct Payload {
        task_id: String,
        session_id: String,
    }
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.set_focus();
    }
    app.emit(
        "navigate-to-task",
        Payload {
            task_id,
            session_id,
        },
    )
    .map_err(|e| e.to_string())
}

// ── Steps ──────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn list_pending_wakeups(
    pool: State<'_, SqlitePool>,
) -> Result<Vec<db::ScheduledWakeup>, String> {
    db::list_pending_wakeups(pool.inner()).await
}

#[tauri::command]
pub async fn schedule_session_wakeup(
    app: AppHandle,
    db_tx: State<'_, DbWriteTx>,
    session_id: String,
    fire_at_ms: i64,
    prompt: String,
    reason: Option<String>,
) -> Result<db::ScheduledWakeup, String> {
    let prompt = prompt.trim().to_string();
    if prompt.is_empty() {
        return Err("Wakeup prompt cannot be empty".to_string());
    }
    let wakeup = crate::wakeup::build_wakeup_at(&session_id, fire_at_ms, &prompt, reason, epoch_ms());
    db_tx
        .send(db::DbWrite::CancelPendingWakeupsForSession {
            session_id: session_id.clone(),
        })
        .await
        .map_err(|e| format!("DB write failed: {e}"))?;
    db_tx
        .send(db::DbWrite::InsertScheduledWakeup(wakeup.clone()))
        .await
        .map_err(|e| format!("DB write failed: {e}"))?;
    let _ = app.emit(
        "wakeup-changed",
        crate::wakeup::WakeupChangedEvent {
            session_id,
            wakeup: Some(wakeup.clone()),
        },
    );
    Ok(wakeup)
}

#[tauri::command]
pub async fn cancel_session_wakeups(
    app: AppHandle,
    db_tx: State<'_, DbWriteTx>,
    session_id: String,
) -> Result<(), String> {
    db_tx
        .send(db::DbWrite::CancelPendingWakeupsForSession {
            session_id: session_id.clone(),
        })
        .await
        .map_err(|e| format!("DB write failed: {e}"))?;
    let _ = app.emit(
        "wakeup-changed",
        crate::wakeup::WakeupChangedEvent {
            session_id,
            wakeup: None,
        },
    );
    Ok(())
}

#[tauri::command]
pub async fn list_steps(
    pool: State<'_, SqlitePool>,
    session_id: String,
) -> Result<Vec<Step>, String> {
    db::list_steps(pool.inner(), &session_id).await
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn add_step(
    db_tx: State<'_, DbWriteTx>,
    id: String,
    session_id: String,
    message: String,
    attachments_json: Option<String>,
    armed: bool,
    model: Option<String>,
    plan_mode: Option<bool>,
    thinking_mode: Option<bool>,
    fast_mode: Option<bool>,
    sort_order: i64,
) -> Result<(), String> {
    db_tx
        .send(db::DbWrite::InsertStep(Step {
            id,
            session_id,
            message,
            attachments_json,
            armed,
            model,
            plan_mode,
            thinking_mode,
            fast_mode,
            sort_order,
            created_at: epoch_ms(),
        }))
        .await
        .map_err(|e| format!("DB write failed: {e}"))
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn update_step(
    db_tx: State<'_, DbWriteTx>,
    id: String,
    message: String,
    armed: bool,
    model: Option<String>,
    plan_mode: Option<bool>,
    thinking_mode: Option<bool>,
    fast_mode: Option<bool>,
    attachments_json: Option<String>,
) -> Result<(), String> {
    db_tx
        .send(db::DbWrite::UpdateStep {
            id,
            message,
            armed,
            model,
            plan_mode,
            thinking_mode,
            fast_mode,
            attachments_json,
        })
        .await
        .map_err(|e| format!("DB write failed: {e}"))
}

#[tauri::command]
pub async fn delete_step(db_tx: State<'_, DbWriteTx>, id: String) -> Result<(), String> {
    db_tx
        .send(db::DbWrite::DeleteStep { id })
        .await
        .map_err(|e| format!("DB write failed: {e}"))
}

#[tauri::command]
pub async fn reorder_steps(
    db_tx: State<'_, DbWriteTx>,
    session_id: String,
    ids: Vec<String>,
) -> Result<(), String> {
    db_tx
        .send(db::DbWrite::ReorderSteps { session_id, ids })
        .await
        .map_err(|e| format!("DB write failed: {e}"))
}

#[tauri::command]
pub async fn disarm_all_steps(
    db_tx: State<'_, DbWriteTx>,
    session_id: String,
) -> Result<(), String> {
    db_tx
        .send(db::DbWrite::DisarmAllSteps { session_id })
        .await
        .map_err(|e| format!("DB write failed: {e}"))
}

// ---------------------------------------------------------------------------
// Window management
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn open_task_window(
    app: AppHandle,
    task_id: String,
    task_name: Option<String>,
) -> Result<(), String> {
    show_task_window(&app, &task_id, task_name.as_deref(), None, true)
}

/// Open (or focus) the window for a task. `rect` is a remembered logical
/// position and size; it is used only if it still lands on a screen.
pub fn show_task_window(
    app: &AppHandle,
    task_id: &str,
    task_name: Option<&str>,
    rect: Option<crate::window_session::Rect>,
    focus: bool,
) -> Result<(), String> {
    let label = format!("task-{task_id}");

    if let Some(win) = app.get_webview_window(&label) {
        if focus {
            // unminimize + show first — set_focus alone is unreliable on macOS
            // when the window is minimized or behind another app.
            let _ = win.unminimize();
            let _ = win.show();
            win.set_focus()
                .map_err(|e| format!("Failed to focus window: {e}"))?;
        }
        let _ = app.emit(
            "task-window-changed",
            serde_json::json!({ "taskId": task_id, "open": true }),
        );
        return Ok(());
    }

    let title = task_name.unwrap_or("Task");
    let url = format!("index.html?windowType=task&taskId={task_id}&windowLabel={label}");

    let rect = rect.and_then(|r| crate::window_session::placement(r, &monitor_rects(app)));
    let mut builder =
        tauri::WebviewWindowBuilder::new(app, &label, tauri::WebviewUrl::App(url.into()))
            .title(title)
            .inner_size(1200.0, 800.0)
            .min_inner_size(800.0, 600.0)
            .visible(false);
    if let Some(r) = rect {
        builder = builder.position(r.x, r.y).inner_size(r.width, r.height);
    }
    #[cfg(target_os = "macos")]
    let builder = builder
        .hidden_title(true)
        .title_bar_style(tauri::TitleBarStyle::Overlay);
    builder
        .build()
        .map_err(|e| format!("Failed to create task window: {e}"))?;

    track_task_window(app, &label, task_id);
    let _ = app.emit(
        "task-window-changed",
        serde_json::json!({ "taskId": task_id, "open": true }),
    );

    Ok(())
}

/// Record that `label` shows `task_id`: the close handler needs it to tell the
/// main window, and the window session needs it to restore it on next launch.
pub fn track_task_window(app: &AppHandle, label: &str, task_id: &str) {
    if let Some(map) = app.try_state::<crate::WindowTaskMap>() {
        map.insert(label.to_string(), task_id.to_string());
    }
    if let Some(session) = app.try_state::<crate::window_session::WindowSession>() {
        session.opened(task_id);
    }
}

/// The user closed a task window: forget it for the next launch too.
pub fn untrack_task_window(app: &AppHandle, label: &str) -> Option<String> {
    let (_, task_id) = app.try_state::<crate::WindowTaskMap>()?.remove(label)?;
    if let Some(session) = app.try_state::<crate::window_session::WindowSession>() {
        session.closed(&task_id);
    }
    Some(task_id)
}

fn monitor_rects(app: &AppHandle) -> Vec<crate::window_session::Rect> {
    app.available_monitors()
        .unwrap_or_default()
        .iter()
        .map(|m| {
            let scale = m.scale_factor();
            let pos = m.position().to_logical::<f64>(scale);
            let size = m.size().to_logical::<f64>(scale);
            crate::window_session::Rect { x: pos.x, y: pos.y, width: size.width, height: size.height }
        })
        .collect()
}

/// Remember a task window's position and size after it moves or resizes.
pub fn remember_task_window_geometry(window: &tauri::Window) {
    let app = window.app_handle();
    let Some(task_id) = app
        .try_state::<crate::WindowTaskMap>()
        .and_then(|m| m.get(window.label()).map(|e| e.value().clone()))
    else {
        return;
    };
    // A minimized or fullscreen window has no useful geometry to restore.
    if window.is_minimized().unwrap_or(false) || window.is_fullscreen().unwrap_or(false) {
        return;
    }
    let (Ok(scale), Ok(pos), Ok(size)) = (window.scale_factor(), window.outer_position(), window.inner_size()) else {
        return;
    };
    let pos = pos.to_logical::<f64>(scale);
    let size = size.to_logical::<f64>(scale);
    if let Some(session) = app.try_state::<crate::window_session::WindowSession>() {
        session.moved(
            &task_id,
            crate::window_session::Rect { x: pos.x, y: pos.y, width: size.width, height: size.height },
        );
    }
}

/// Reopen the task windows that were open when Verun last quit, skipping
/// tasks that were deleted or archived since.
pub async fn restore_task_windows(app: AppHandle, pool: SqlitePool) {
    let Some(session) = app.try_state::<crate::window_session::WindowSession>() else { return };
    let saved = session.snapshot();
    let mut restorable = Vec::new();
    for w in saved.windows {
        if let Ok(Some(task)) = db::get_task(&pool, &w.task_id).await {
            if !task.archived {
                restorable.push((w, task.name));
            }
        }
    }
    let keep: std::collections::HashSet<String> = restorable.iter().map(|(w, _)| w.task_id.clone()).collect();
    session.retain(|id| keep.contains(id));
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        for (w, name) in restorable {
            if let Err(e) = show_task_window(&handle, &w.task_id, name.as_deref(), w.rect, false) {
                eprintln!("[verun] restoring task window failed: {e}");
            }
        }
    });
}

/// Bring the calling window to the front (used when a notification is clicked).
#[tauri::command]
pub async fn focus_current_window(window: tauri::WebviewWindow) -> Result<(), String> {
    // unminimize + show first — set_focus alone is unreliable on macOS
    // when the window is minimized or behind another app.
    let _ = window.unminimize();
    let _ = window.show();
    window
        .set_focus()
        .map_err(|e| format!("Failed to focus window: {e}"))
}

#[tauri::command]
pub async fn open_new_task_window(app: AppHandle, project_id: String) -> Result<(), String> {
    let id = Uuid::new_v4().to_string();
    let label = format!("task-new-{id}");
    let url = format!("index.html?windowType=task&projectId={project_id}&windowLabel={label}");

    let builder =
        tauri::WebviewWindowBuilder::new(&app, &label, tauri::WebviewUrl::App(url.into()))
            .title("New Task")
            .inner_size(1200.0, 800.0)
            .min_inner_size(800.0, 600.0)
            .visible(false);
    #[cfg(target_os = "macos")]
    let builder = builder
        .hidden_title(true)
        .title_bar_style(tauri::TitleBarStyle::Overlay);
    builder
        .build()
        .map_err(|e| format!("Failed to create new task window: {e}"))?;

    Ok(())
}

/// Force-close a task window, cleaning up the window-task map and notifying the main window.
/// Used when the user confirms closing while a setup hook is running.
#[tauri::command]
pub async fn force_close_task_window(
    app: AppHandle,
    window: tauri::WebviewWindow,
) -> Result<(), String> {
    if let Some(task_id) = untrack_task_window(&app, window.label()) {
        let _ = app.emit(
            "task-window-changed",
            serde_json::json!({ "taskId": task_id, "open": false }),
        );
    }
    window
        .destroy()
        .map_err(|e| format!("Failed to destroy window: {e}"))
}

// ---------------------------------------------------------------------------
// Blob store (attachments)
// ---------------------------------------------------------------------------

use crate::blob::{self, AppDataDir, BlobRef, StorageStats};

/// Upload bytes into the content-addressed blob store. Returns a ref the
/// frontend can persist in a Step / OutputItem instead of inlining base64.
/// Idempotent: identical bytes yield the same hash and reuse the on-disk file.
#[tauri::command]
pub async fn upload_attachment(
    pool: State<'_, SqlitePool>,
    app_data: State<'_, AppDataDir>,
    mime: String,
    data: Vec<u8>,
) -> Result<BlobRef, String> {
    blob::write_blob(pool.inner(), &app_data.0, &mime, &data).await
}

/// Upload an image file by path — native file drops only carry paths, never
/// bytes, so the composer can't read them from JS.
#[tauri::command]
pub async fn upload_attachment_from_path(
    pool: State<'_, SqlitePool>,
    app_data: State<'_, AppDataDir>,
    path: String,
) -> Result<BlobRef, String> {
    const MAX_ATTACHMENT_BYTES: u64 = 10 * 1024 * 1024;
    let mime = crate::clipboard::image_mime_for_path(&path).ok_or("Unsupported image type")?;
    let meta = tokio::fs::metadata(&path)
        .await
        .map_err(|e| format!("Failed to stat {path}: {e}"))?;
    if meta.len() > MAX_ATTACHMENT_BYTES {
        return Err("Image is larger than 10 MB".into());
    }
    let data = tokio::fs::read(&path)
        .await
        .map_err(|e| format!("Failed to read {path}: {e}"))?;
    blob::write_blob(pool.inner(), &app_data.0, mime, &data).await
}

/// Read bytes back from the blob store. The frontend calls this lazily when
/// rendering an attached image so the chat-view restore path doesn't load
/// every blob up front.
///
/// Returns a raw IPC body so the webview gets an `ArrayBuffer` instead of a
/// JSON array of numbers (a 2 MB screenshot was ~7 MB of JSON to parse).
#[tauri::command]
pub async fn get_blob(
    app_data: State<'_, AppDataDir>,
    hash: String,
) -> Result<tauri::ipc::Response, String> {
    blob::read_blob_bytes(&app_data.0, &hash)
        .await
        .map(tauri::ipc::Response::new)
}

/// Aggregate counts and byte totals for the Storage Breakdown UI.
#[tauri::command]
pub async fn get_storage_stats(pool: State<'_, SqlitePool>) -> Result<StorageStats, String> {
    blob::get_storage_stats(pool.inner()).await
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GcReport {
    pub reclaimed_unreferenced: u64,
    pub reclaimed_capped: u64,
}

/// Run the blob GC sweep. `ttl_ms <= 0` skips the TTL pass; `max_bytes <= 0`
/// skips the cap pass. Returns counts so the UI can show a toast with what
/// was reclaimed.
#[tauri::command]
pub async fn run_blob_gc(
    pool: State<'_, SqlitePool>,
    app_data: State<'_, AppDataDir>,
    ttl_ms: i64,
    max_bytes: i64,
) -> Result<GcReport, String> {
    let reclaimed_unreferenced = blob::gc_unreferenced(pool.inner(), &app_data.0, ttl_ms).await?;
    let reclaimed_capped = blob::enforce_storage_cap(pool.inner(), &app_data.0, max_bytes).await?;
    Ok(GcReport {
        reclaimed_unreferenced,
        reclaimed_capped,
    })
}

/// One-shot rewrite of legacy base64 attachments into blob refs. Idempotent
/// via an `app_meta` sentinel — safe to call on every startup.
#[tauri::command]
pub async fn migrate_legacy_attachments(
    pool: State<'_, SqlitePool>,
    app_data: State<'_, AppDataDir>,
) -> Result<blob::MigrationReport, String> {
    blob::migrate_legacy_attachments(pool.inner(), &app_data.0).await
}

// Resource monitor: toggle the live sampler's cadence (idle vs overlay-open)
// from the frontend. Cheap; just flips two atomics.
#[tauri::command]
pub async fn set_resource_monitor_overlay_open(
    sampler: State<'_, std::sync::Arc<crate::resource_monitor::ResourceSampler>>,
    open: bool,
) -> Result<(), String> {
    sampler.set_overlay_open(open);
    Ok(())
}

// Resource monitor: produce a sample on demand so the overlay's first paint
// isn't blank for up to one tick. `sample_now` awaits a 100ms CPU-delta sleep
// and the DB lookup natively, so this collapses to a single `.await`.
#[tauri::command]
pub async fn get_resource_usage_now(
    pool: State<'_, SqlitePool>,
    active: State<'_, crate::task::ActiveMap>,
    lsp_map: State<'_, crate::lsp::LspMap>,
    pty_map: State<'_, crate::pty::ActivePtyMap>,
) -> Result<crate::resource_monitor::Sample, String> {
    Ok(crate::resource_monitor::sample_now(
        active.inner(),
        lsp_map.inner(),
        pty_map.inner(),
        pool.inner(),
    )
    .await)
}

// ---------------------------------------------------------------------------
// Voice dictation. Each command runs on a blocking thread: they touch the
// microphone, the key listener and the models directory.
// ---------------------------------------------------------------------------

use crate::voice::catalog::{Language, ModelId};
use crate::voice::hold::HoldKey;
use crate::voice::runtime::VoiceService;
use crate::voice::service::{MicPermission, VoiceStatus};
use crate::voice::session::VoiceError;

async fn voice_blocking<T: Send + 'static>(
    app: AppHandle,
    f: impl FnOnce(&VoiceService) -> T + Send + 'static,
) -> Result<T, VoiceError> {
    tauri::async_runtime::spawn_blocking(move || f(&app.state::<VoiceService>()))
        .await
        .map_err(|e| VoiceError::Engine(format!("voice command failed: {e}")))
}

#[tauri::command]
pub async fn voice_status(app: AppHandle) -> Result<VoiceStatus, VoiceError> {
    voice_blocking(app, VoiceService::status).await
}

#[tauri::command]
pub async fn voice_set_enabled(app: AppHandle, enabled: bool) -> Result<VoiceStatus, VoiceError> {
    voice_blocking(app, move |v| v.set_enabled(enabled)).await
}

#[tauri::command]
pub async fn voice_set_global_enabled(
    app: AppHandle,
    enabled: bool,
) -> Result<VoiceStatus, VoiceError> {
    voice_blocking(app, move |v| v.set_global_enabled(enabled)).await
}

#[tauri::command]
pub async fn voice_set_language(
    app: AppHandle,
    language: Language,
) -> Result<VoiceStatus, VoiceError> {
    voice_blocking(app, move |v| v.set_language(language)).await
}

#[tauri::command]
pub async fn voice_set_hold_key(app: AppHandle, key: HoldKey) -> Result<VoiceStatus, VoiceError> {
    voice_blocking(app, move |v| v.set_hold_key(key)).await
}

#[tauri::command]
pub async fn voice_begin(
    app: AppHandle,
    window: String,
    draft: Option<String>,
) -> Result<(), VoiceError> {
    voice_blocking(app, move |v| v.begin(window, draft)).await?
}

/// Sync, so it runs on the main thread in the order the window sent it; it
/// only takes a short lock that nothing holds for long.
#[tauri::command]
pub fn voice_set_target(app: AppHandle, window: String, draft: Option<String>) {
    app.state::<VoiceService>().set_target(&window, draft);
}

#[tauri::command]
pub async fn voice_end(app: AppHandle) -> Result<(), VoiceError> {
    voice_blocking(app, VoiceService::end).await
}

#[tauri::command]
pub async fn voice_cancel(app: AppHandle) -> Result<(), VoiceError> {
    voice_blocking(app, VoiceService::cancel).await
}

#[tauri::command]
pub async fn voice_download_model(app: AppHandle, model: ModelId) -> Result<(), VoiceError> {
    let handle = app.clone();
    voice_blocking(app, move |v| v.download(&handle, model)).await
}

#[tauri::command]
pub async fn voice_cancel_download(app: AppHandle, model: ModelId) -> Result<(), VoiceError> {
    voice_blocking(app, move |v| v.cancel_download(model)).await
}

#[tauri::command]
pub async fn voice_delete_model(app: AppHandle, model: ModelId) -> Result<VoiceStatus, VoiceError> {
    voice_blocking(app, move |v| v.delete_model(model)).await
}

#[tauri::command]
pub async fn voice_request_microphone(app: AppHandle) -> Result<MicPermission, VoiceError> {
    let permission = app.state::<VoiceService>().request_microphone().await;
    voice_blocking(app, VoiceService::notify_status_changed).await?;
    Ok(permission)
}

#[tauri::command]
pub async fn voice_open_accessibility_settings(app: AppHandle) -> Result<(), VoiceError> {
    voice_blocking(app, VoiceService::open_accessibility_settings).await
}

// ---------------------------------------------------------------------------
// Mobile companion
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanionQr {
    pub url: String,
    pub svg: String,
    pub pair_session_id: String,
    pub expires_at: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanionStatus {
    pub enabled: bool,
    pub connected: bool,
    pub paired_count: usize,
    pub device_id: String,
    pub relay_url: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanionIdentityStatus {
    pub status: String,
    pub signing_pk_b64: String,
}

#[tauri::command]
pub async fn companion_start_pairing(
    state: State<'_, crate::companion::CompanionState>,
) -> Result<CompanionQr, String> {
    let (raw_code, display_code, commit_b64) = crate::companion::pair::generate_pairing_code();
    let relay_url = state.relay_url.read().await.clone();
    let keys = state.keys.read().await.clone();
    let client = RelayClient::for_keys(relay_url.clone(), &keys);

    // Ensure our Ed25519 identity is registered on the relay before calling
    // X-Verun-Auth signed `/pair/init` (idempotent).
    crate::companion::identity::register(&client, &keys, None)
        .await
        .map_err(|e| e.to_string())?;

    let init = client
        .pair_init(&commit_b64)
        .await
        .map_err(|e| e.to_string())?;

    let pending = crate::companion::pair::PendingPair::new(
        keys.device_id.clone(),
        raw_code,
        init.pair_session_id.clone(),
        init.expires_at,
        &keys,
    )?;
    state
        .pending_pairs
        .lock()
        .await
        .insert(init.pair_session_id.clone(), pending);

    let qr = crate::companion::pair::QrPayload {
        relay: relay_url,
        desktop_device_id: keys.device_id.clone(),
        desktop_static_pk: keys.x_public,
        desktop_signing_pk: keys.ed_public,
        pairing_code: display_code,
        pair_session_id: init.pair_session_id.clone(),
        expires_at: init.expires_at,
    };
    let url = qr.url();
    let code = qrcode::QrCode::new(url.as_bytes()).map_err(|e| e.to_string())?;
    let svg = code
        .render::<qrcode::render::svg::Color>()
        .quiet_zone(false)
        .dark_color(qrcode::render::svg::Color("#111114"))
        .light_color(qrcode::render::svg::Color("#ffffff"))
        .build();
    Ok(CompanionQr {
        url,
        svg,
        pair_session_id: init.pair_session_id,
        expires_at: init.expires_at,
    })
}

#[tauri::command]
pub async fn companion_cancel_pairing(
    state: State<'_, crate::companion::CompanionState>,
    pair_session_id: String,
) -> Result<(), String> {
    state.pending_pairs.lock().await.remove(&pair_session_id);
    Ok(())
}

#[tauri::command]
pub async fn companion_poll_pairing(
    app: AppHandle,
    state: State<'_, crate::companion::CompanionState>,
    pool: State<'_, SqlitePool>,
    pair_session_id: String,
) -> Result<Option<crate::companion::paired::PairedDevice>, String> {
    let relay_url = state.relay_url.read().await.clone();
    let keys = state.keys.read().await.clone();
    let client = RelayClient::for_keys(relay_url, &keys);

    let fetch = client
        .pair_fetch(&pair_session_id)
        .await
        .map_err(|e| e.to_string())?;
    let Some(handshake_b64) = fetch.handshake else {
        return Ok(None);
    };
    let phone_did = fetch
        .phone_device_id
        .ok_or_else(|| "missing_phone_device_id".to_string())?;
    let msg1 = base64::Engine::decode(
        &base64::engine::general_purpose::STANDARD,
        handshake_b64.as_bytes(),
    )
    .map_err(|e| format!("handshake_b64: {e}"))?;

    let mut pending = match state.pending_pairs.lock().await.remove(&pair_session_id) {
        Some(p) => p,
        None => return Err("pair_session_unknown".to_string()),
    };
    if pending.expires_at != 0 && pending.expires_at < task::epoch_ms() {
        return Err("pair_session_expired".to_string());
    }

    let completion = pending.finalize(&msg1)?;

    if completion.phone_device_id != phone_did {
        return Err("phone_device_id_mismatch".to_string());
    }

    client
        .pair_complete(&pair_session_id, &phone_did, &completion.msg2)
        .await
        .map_err(|e| e.to_string())?;

    crate::companion::paired::insert(
        &pool,
        &completion.phone_device_id,
        &completion.name,
        &completion.platform,
        &completion.static_pk,
        &completion.signing_pk,
        task::epoch_ms(),
        completion.push_token.as_deref(),
    )
    .await
    .map_err(|e| e.to_string())?;

    let devices = crate::companion::paired::list(&pool)
        .await
        .map_err(|e| e.to_string())?;
    crate::companion::events::emit(&app).await;
    Ok(devices
        .into_iter()
        .find(|d| d.id == completion.phone_device_id))
}

#[tauri::command]
pub async fn companion_list_devices(
    pool: State<'_, SqlitePool>,
) -> Result<Vec<crate::companion::paired::PairedDevice>, String> {
    crate::companion::paired::list(&pool)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn companion_revoke_device(
    app: AppHandle,
    state: State<'_, crate::companion::CompanionState>,
    pool: State<'_, SqlitePool>,
    id: String,
) -> Result<(), String> {
    state.revoke_device(&pool, &id).await?;
    crate::companion::events::emit(&app).await;
    Ok(())
}

#[tauri::command]
pub async fn companion_get_status(
    state: State<'_, crate::companion::CompanionState>,
    pool: State<'_, SqlitePool>,
) -> Result<CompanionStatus, String> {
    let status = state.status.read().await.clone();
    let devices = crate::companion::paired::list(&pool)
        .await
        .map_err(|e| e.to_string())?;
    let relay_url = state.relay_url.read().await.clone();
    let device_id = state.keys.read().await.device_id.clone();
    Ok(CompanionStatus {
        enabled: status.enabled,
        connected: status.connected,
        paired_count: devices.len(),
        device_id,
        relay_url,
    })
}

#[tauri::command]
pub async fn companion_set_enabled(
    app: AppHandle,
    state: State<'_, crate::companion::CompanionState>,
    pool: State<'_, SqlitePool>,
    enabled: bool,
) -> Result<(), String> {
    state.status.write().await.enabled = enabled;
    let _ = crate::db::write_meta(
        pool.inner(),
        "companion.enabled",
        if enabled { "1" } else { "0" },
    )
    .await;
    let mut slot = state.runtime.lock().await;
    if enabled {
        if slot.is_none() {
            *slot = crate::companion::runtime::start(&app, state.inner()).await;
        }
    } else if let Some(rt) = slot.take() {
        rt.shutdown().await;
        state.status.write().await.connected = false;
    }
    drop(slot);
    crate::companion::events::emit(&app).await;
    Ok(())
}

#[tauri::command]
pub async fn companion_set_relay_url(
    app: AppHandle,
    state: State<'_, crate::companion::CompanionState>,
    pool: State<'_, SqlitePool>,
    url: String,
) -> Result<(), String> {
    *state.relay_url.write().await = url.clone();
    let _ = crate::db::write_meta(pool.inner(), "companion.relay_url", &url).await;
    crate::companion::runtime::restart_if_running(&app, state.inner()).await;
    crate::companion::events::emit(&app).await;
    Ok(())
}

#[tauri::command]
pub async fn companion_register_identity(
    state: State<'_, crate::companion::CompanionState>,
) -> Result<CompanionIdentityStatus, String> {
    use base64::engine::general_purpose::STANDARD as B64;
    use base64::Engine;
    let relay_url = state.relay_url.read().await.clone();
    let keys = state.keys.read().await.clone();
    let client = RelayClient::for_keys(relay_url, &keys);
    let res = crate::companion::identity::register(&client, &keys, None)
        .await
        .map_err(|e| e.to_string())?;
    Ok(CompanionIdentityStatus {
        status: res.status,
        signing_pk_b64: B64.encode(keys.ed_public),
    })
}

#[tauri::command]
pub async fn companion_rotate_identity(
    app: AppHandle,
    state: State<'_, crate::companion::CompanionState>,
    pool: State<'_, SqlitePool>,
) -> Result<CompanionIdentityStatus, String> {
    use base64::engine::general_purpose::STANDARD as B64;
    use base64::Engine;
    let relay_url = state.relay_url.read().await.clone();
    let current = state.keys.read().await.clone();
    let client = RelayClient::for_keys(relay_url, &current);
    let new_keys = crate::companion::identity::rotate(&client, &pool, &current).await?;
    let signing_pk_b64 = B64.encode(new_keys.ed_public);
    *state.keys.write().await = new_keys;
    crate::companion::runtime::restart_if_running(&app, state.inner()).await;
    Ok(CompanionIdentityStatus {
        status: "rotated".into(),
        signing_pk_b64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::AgentKind;
    use crate::db::tests::{make_account, test_pool, upsert_account_confirmed};
    use std::path::PathBuf;

    #[test]
    fn derive_dir_name_handles_https_url() {
        assert_eq!(
            derive_dir_name_from_url("https://github.com/alice/cool-app.git"),
            "cool-app"
        );
        assert_eq!(
            derive_dir_name_from_url("https://github.com/alice/cool-app"),
            "cool-app"
        );
        assert_eq!(
            derive_dir_name_from_url("https://github.com/alice/cool-app/"),
            "cool-app"
        );
    }

    #[test]
    fn derive_dir_name_handles_ssh_url() {
        assert_eq!(
            derive_dir_name_from_url("git@github.com:alice/cool-app.git"),
            "cool-app"
        );
        assert_eq!(
            derive_dir_name_from_url("git@github.com:alice/cool-app"),
            "cool-app"
        );
    }

    #[test]
    fn derive_dir_name_falls_back_when_url_is_bare() {
        assert_eq!(derive_dir_name_from_url(""), "repo");
    }

    #[test]
    fn repo_info_serializes_as_camel_case() {
        let info = RepoInfo {
            root: "/tmp/repo".into(),
            current_branch: "main".into(),
            branches: vec!["main".into(), "dev".into()],
        };
        let json = serde_json::to_value(&info).unwrap();
        assert!(json.get("currentBranch").is_some());
    }

    #[cfg(unix)]
    #[test]
    fn build_file_entry_treats_symlinked_directory_as_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let target = root.join("real_dir");
        std::fs::create_dir(&target).unwrap();
        let link = root.join("linked");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let entry = build_file_entry(&link, root).unwrap();
        assert_eq!(entry.name, "linked");
        assert_eq!(entry.relative_path, "linked");
        assert!(entry.is_symlink, "entry should be flagged as a symlink");
        assert!(
            entry.is_dir,
            "symlinked directory should be reported as a directory so the UI can expand it"
        );
        assert!(entry.size.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn build_file_entry_handles_broken_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let link = root.join("dangling");
        std::os::unix::fs::symlink(root.join("does_not_exist"), &link).unwrap();

        let entry = build_file_entry(&link, root).unwrap();
        assert!(entry.is_symlink);
        assert!(!entry.is_dir, "broken symlink is not a directory");
        assert!(entry.size.is_none());
    }

    #[test]
    fn resolve_config_path_uses_repo_root_when_no_task() {
        let p = resolve_config_path("/tmp/repo", None);
        assert_eq!(p, "/tmp/repo/.verun.json");
    }

    #[test]
    fn resolve_config_path_uses_worktree_when_task_given() {
        let p = resolve_config_path(
            "/tmp/repo",
            Some("/tmp/repo/.verun/worktrees/silly-penguin"),
        );
        assert_eq!(p, "/tmp/repo/.verun/worktrees/silly-penguin/.verun.json");
    }

    #[test]
    fn build_file_entry_reports_regular_file_size() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let file = root.join("hello.txt");
        std::fs::write(&file, b"hi").unwrap();

        let entry = build_file_entry(&file, root).unwrap();
        assert!(!entry.is_dir);
        assert!(!entry.is_symlink);
        assert_eq!(entry.size, Some(2));
        assert!(!entry.is_gitignored);
    }

    #[test]
    fn git_check_ignore_matching_detects_ignored_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_string_lossy().to_string();
        std::process::Command::new("git")
            .args(["init"])
            .current_dir(&root)
            .output()
            .expect("git init");
        std::fs::write(format!("{root}/.gitignore"), "secret.txt\nbuild/\n").unwrap();
        std::fs::write(format!("{root}/secret.txt"), "x").unwrap();
        std::fs::write(format!("{root}/readme.md"), "x").unwrap();
        std::fs::create_dir(format!("{root}/build")).unwrap();
        std::fs::write(format!("{root}/build/out.bin"), "x").unwrap();

        let paths = vec![
            "secret.txt".into(),
            "readme.md".into(),
            "build".into(),
            "build/out.bin".into(),
        ];
        let m = git_check_ignore_matching(&root, &paths).unwrap();
        assert!(m.contains("secret.txt"));
        assert!(m.contains("build"));
        assert!(m.contains("build/out.bin"));
        assert!(!m.contains("readme.md"));
    }

    /// `list_directory` must not use `ignore::WalkBuilder` defaults: with
    /// `git_ignore(false)` alone, `.ignore` and other matchers still hid paths.
    #[test]
    fn read_dir_lists_paths_that_ignore_files_would_exclude() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::write(root.join(".gitignore"), "gitignored.txt\n").unwrap();
        std::fs::write(root.join(".ignore"), "dot_ignored.txt\n").unwrap();
        std::fs::write(root.join("gitignored.txt"), "").unwrap();
        std::fs::write(root.join("dot_ignored.txt"), "").unwrap();
        std::fs::write(root.join("visible.txt"), "").unwrap();

        let names: std::collections::HashSet<String> = std::fs::read_dir(root)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();

        assert!(names.contains("gitignored.txt"));
        assert!(names.contains("dot_ignored.txt"));
        assert!(names.contains("visible.txt"));
    }

    #[test]
    fn file_entry_serializes_is_gitignored_camel_case() {
        let e = FileEntry {
            name: "a".into(),
            relative_path: "a".into(),
            is_dir: false,
            is_symlink: false,
            size: None,
            is_gitignored: true,
        };
        let v = serde_json::to_value(&e).unwrap();
        assert_eq!(v.get("isGitignored"), Some(&serde_json::Value::Bool(true)));
    }

    /// Regression: GUI-launched apps on macOS inherit a stripped PATH.
    /// If agent detection ran before env_path::reload_now finished, every
    /// installed agent looked missing and the startup toast lied. Ordering
    /// must be: reload PATH, then detect.
    #[tokio::test]
    async fn init_agents_cache_reloads_path_before_detecting() {
        use std::sync::{Arc, Mutex};

        let order: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
        let o_reload = Arc::clone(&order);
        let o_detect = Arc::clone(&order);

        let cache = new_agent_cache();

        init_agents_cache(
            Arc::clone(&cache),
            move || {
                o_reload.lock().unwrap().push("reload");
            },
            move || {
                o_detect.lock().unwrap().push("detect");
                Vec::new()
            },
        )
        .await;

        assert_eq!(
            *order.lock().unwrap(),
            vec!["reload", "detect"],
            "PATH reload must complete before agent detection runs"
        );
    }

    #[tokio::test]
    async fn init_agents_cache_stores_detected_agents() {
        use std::sync::Arc;
        let cache = new_agent_cache();
        let sample = vec![AgentInfo {
            id: "claude".into(),
            name: "Claude".into(),
            install_hint: "".into(),
            update_hint: "".into(),
            docs_url: "".into(),
            models: Vec::new(),
            installed: true,
            cli_version: Some("1.0.0".into()),
            supports_streaming: true,
            supports_resume: true,
            supports_plan_mode: true,
            supports_model_selection: true,
            supports_effort: false,
            supports_skills: false,
            supports_attachments: true,
            supports_fork: true,
            account_support: None,
        }];
        let sample_clone = sample.clone();

        let returned =
            init_agents_cache(Arc::clone(&cache), || {}, move || sample_clone.clone()).await;

        assert_eq!(returned.len(), 1);
        assert_eq!(cache.read().unwrap().len(), 1);
        assert_eq!(cache.read().unwrap()[0].id, "claude");
    }

    #[test]
    fn account_support_info_only_for_supporting_harnesses() {
        // Claude has login and logout commands, takes a folder the user already
        // logged in from, and needs nothing explained.
        let plain_support = AccountSupportInfo {
            login: true,
            logout: true,
            existing_dir: true,
            required_secret: None,
            login_hint: None,
            logout_hint: None,
            min_cli_version: None,
            blocked_reason: None,
        };
        assert_eq!(
            account_support_info(&crate::agent::Claude),
            Some(plain_support.clone())
        );
        // Codex is the same, plus a hint for the API key login that its login
        // terminal does not offer.
        assert_eq!(
            account_support_info(&crate::agent::Codex),
            Some(AccountSupportInfo {
                login_hint: Some(
                    "To use an API key instead, run `codex login --with-api-key` in a task shell of a project that uses this account."
                        .into()
                ),
                ..plain_support.clone()
            })
        );
        // Cursor takes API-key accounts only: no login or logout terminal, no
        // existing folder, and the key is required.
        assert_eq!(
            account_support_info(&crate::agent::Cursor),
            Some(AccountSupportInfo {
                login: false,
                logout: false,
                existing_dir: false,
                required_secret: Some("CURSOR_API_KEY".into()),
                ..plain_support
            })
        );
    }

    /// A harness that sets every optional field of the profile and is blocked,
    /// to check that each one reaches the summary.
    struct FullySpecifiedAgent;

    impl crate::agent::Agent for FullySpecifiedAgent {
        fn kind(&self) -> crate::agent::AgentKind {
            crate::agent::AgentKind::Antigravity
        }
        fn display_name(&self) -> &'static str {
            "Fake"
        }
        fn cli_binary(&self) -> &'static str {
            "fake"
        }
        fn input_mode(&self) -> crate::agent::InputMode {
            crate::agent::InputMode::PositionalOrStdin
        }
        fn build_session_args(&self, _args: &crate::agent::SessionArgs<'_>) -> Vec<String> {
            Vec::new()
        }
        fn install_hint(&self) -> &'static str {
            ""
        }
        fn available_models(&self) -> Vec<crate::agent::ModelOption> {
            Vec::new()
        }
        fn account_profile(&self) -> Option<crate::agent::AccountProfile> {
            Some(crate::agent::AccountProfile {
                scrub_vars: &["FAKE_HOME"],
                fixed_env: &[("FAKE_NO_UPDATE", "1")],
                api_key_vars: &["FAKE_API_KEY"],
                // The bare CLI is a login command; no logout command at all.
                login_args: Some(&[]),
                logout_args: None,
                login_hint: Some("Sign in, then type /quit."),
                logout_hint: Some("Type /signout."),
                allows_existing_dir: false,
                required_secret: Some("FAKE_API_KEY"),
                in_project_env: false,
                min_cli_version: Some("0.25.0"),
            })
        }
        fn account_blocked_reason(&self) -> Option<String> {
            Some("Installed through npm.".to_string())
        }
    }

    #[test]
    fn account_support_info_maps_the_profile_fields_the_ui_shows() {
        assert_eq!(
            account_support_info(&FullySpecifiedAgent),
            Some(AccountSupportInfo {
                login: true,
                logout: false,
                existing_dir: false,
                required_secret: Some("FAKE_API_KEY".into()),
                login_hint: Some("Sign in, then type /quit.".into()),
                logout_hint: Some("Type /signout.".into()),
                min_cli_version: Some("0.25.0".into()),
                blocked_reason: Some("Installed through npm.".into()),
            })
        );
    }

    #[test]
    fn account_support_serializes_with_the_keys_of_the_frontend_type() {
        // The keys of `AccountSupport` in src/types/index.ts.
        let json = serde_json::to_value(account_support_info(&FullySpecifiedAgent)).unwrap();
        let mut keys: Vec<&str> = json
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "blockedReason",
                "existingDir",
                "login",
                "loginHint",
                "logout",
                "logoutHint",
                "minCliVersion",
                "requiredSecret",
            ]
        );
        assert_eq!(json["existingDir"], false);
        assert_eq!(json["minCliVersion"], "0.25.0");
    }

    // -- list_agent_skills: which home is scanned --

    fn default_home() -> ClaudeHome {
        ClaudeHome::default_home(std::path::Path::new("/Users/me"), None)
    }

    #[tokio::test]
    async fn claude_skills_come_from_the_sessions_account_home() {
        let pool = test_pool().await;
        upsert_account_confirmed(&pool, make_account("a1", 1))
            .await
            .unwrap();

        // An added account: its dir, as stored. The Default home is not used.
        assert_eq!(
            skills_home(&pool, AgentKind::Claude, Some("a1"), Some(default_home())).await,
            Ok(Some(PathBuf::from("/tmp/verun-accounts/a1")))
        );
        // The Default account: the process default's root.
        assert_eq!(
            skills_home(&pool, AgentKind::Claude, None, Some(default_home())).await,
            Ok(Some(PathBuf::from("/Users/me/.claude")))
        );
    }

    #[tokio::test]
    async fn claude_skills_of_a_missing_account_are_an_error_not_the_default() {
        let pool = test_pool().await;
        let err = skills_home(&pool, AgentKind::Claude, Some("nope"), Some(default_home()))
            .await
            .unwrap_err();
        assert!(err.contains("nope"), "got: {err}");
    }

    #[tokio::test]
    async fn default_skills_without_a_home_are_simply_none() {
        // No account and no $HOME to look in: nothing to list, and no error.
        let pool = test_pool().await;
        assert_eq!(
            skills_home(&pool, AgentKind::Claude, None, None).await,
            Ok(None)
        );
    }

    #[tokio::test]
    async fn other_harnesses_get_the_user_home_and_no_account_lookup() {
        // The account here is not a Claude account and no row exists for it:
        // looking it up must not be what decides their (empty) skill list.
        let pool = test_pool().await;
        assert_eq!(
            skills_home(&pool, AgentKind::Codex, Some("codex-account"), None).await,
            Ok(std::env::var_os("HOME").map(PathBuf::from))
        );
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalFile {
    task_id: String,
    relative_path: String,
}

#[tauri::command]
pub async fn resolve_terminal_file(
    pool: State<'_, SqlitePool>,
    pty_map: State<'_, ActivePtyMap>,
    terminal_id: String,
    path: String,
) -> Result<TerminalFile, String> {
    let (task_id, pid, initial_cwd) = {
        let handle = pty_map
            .get(&terminal_id)
            .ok_or("Terminal is no longer available")?;
        (handle.task_id.clone(), handle.pid, handle.cwd.clone())
    };
    let task = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or("Task not found")?;
    flatten_join(
        tokio::task::spawn_blocking(move || {
            let cwd = if std::path::Path::new(&path).is_absolute() || path.starts_with("~/") {
                std::path::PathBuf::from(initial_cwd)
            } else {
                crate::terminal_links::process_cwd(pid.ok_or("Terminal process unavailable")?)?
            };
            let relative_path = crate::terminal_links::resolve_file(
                std::path::Path::new(&task.worktree_path),
                &cwd,
                &path,
            )?;
            Ok(TerminalFile {
                task_id,
                relative_path,
            })
        })
        .await,
    )
}

#[tauri::command]
pub async fn inspect_task_directory(
    path: String,
) -> Result<crate::workspace::DirectoryInfo, String> {
    tokio::task::spawn_blocking(move || crate::workspace::inspect_directory(&path))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod finder_tests {
    use super::file_manager_command;

    #[test]
    fn reveal_in_finder_selects_files_and_folders_instead_of_opening_files() {
        let file = std::path::Path::new("/tmp/repo/src/App.tsx");
        let dir = std::path::Path::new("/tmp/repo/src");

        #[cfg(target_os = "macos")]
        {
            // Explicit reveal on a file or folder uses `open -R`
            assert_eq!(
                file_manager_command(file, false, true),
                ("open", vec!["-R".into(), "/tmp/repo/src/App.tsx".into()])
            );
            assert_eq!(
                file_manager_command(dir, true, true),
                ("open", vec!["-R".into(), "/tmp/repo/src".into()])
            );
            // Even with reveal=false, a file still reveals in Finder rather than launching its editor
            assert_eq!(
                file_manager_command(file, false, false),
                ("open", vec!["-R".into(), "/tmp/repo/src/App.tsx".into()])
            );
            // Opening a directory with reveal=false opens into the directory
            assert_eq!(
                file_manager_command(dir, true, false),
                ("open", vec!["/tmp/repo/src".into()])
            );
        }

        #[cfg(target_os = "linux")]
        {
            assert_eq!(
                file_manager_command(file, false, true),
                ("xdg-open", vec!["/tmp/repo/src".into()])
            );
            assert_eq!(
                file_manager_command(dir, true, true),
                ("xdg-open", vec!["/tmp/repo".into()])
            );
            assert_eq!(
                file_manager_command(dir, true, false),
                ("xdg-open", vec!["/tmp/repo/src".into()])
            );
        }

        #[cfg(target_os = "windows")]
        {
            assert_eq!(
                file_manager_command(file, false, true),
                ("explorer", vec!["/select,/tmp/repo/src/App.tsx".into()])
            );
            assert_eq!(
                file_manager_command(dir, true, false),
                ("explorer", vec!["/tmp/repo/src".into()])
            );
        }
    }
}

#[cfg(test)]
mod plan_file_tests {
    use super::validate_plan_write_path;

    #[test]
    fn allows_markdown_files_inside_claude_plans_or_account_plans() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let app_data = dir.path().join("appdata");
        let claude_plans = home.join(".claude").join("plans");
        let account_plans = app_data.join("accounts").join("acc-1").join("plans");
        std::fs::create_dir_all(&claude_plans).unwrap();
        std::fs::create_dir_all(&account_plans).unwrap();

        let p1 = claude_plans.join("my-plan.md");
        std::fs::write(&p1, "# plan").unwrap();
        assert_eq!(
            validate_plan_write_path(&p1, &[claude_plans.clone(), account_plans.clone()]).unwrap(),
            std::fs::canonicalize(&p1).unwrap()
        );

        let p2 = account_plans.join("other-plan.markdown");
        std::fs::write(&p2, "# plan").unwrap();
        assert!(
            validate_plan_write_path(&p2, &[claude_plans.clone(), account_plans.clone()]).is_ok()
        );

        // Rejects non-markdown file inside plans dir
        let bad_ext = claude_plans.join("evil.sh");
        std::fs::write(&bad_ext, "echo hi").unwrap();
        assert!(validate_plan_write_path(&bad_ext, &[claude_plans.clone()]).is_err());

        // Rejects path traversal escaping plans dir
        let outside = home.join("secret.md");
        std::fs::write(&outside, "secret").unwrap();
        let traversal = claude_plans.join("..").join("..").join("secret.md");
        assert!(validate_plan_write_path(&traversal, &[claude_plans.clone()]).is_err());

        // Rejects unrelated directory
        assert!(validate_plan_write_path(&outside, &[claude_plans]).is_err());
    }
}
