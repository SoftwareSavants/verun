use serde::Serialize;
use std::process::Command;

/// Create a git Command isolated from ambient git environment variables.
fn git(cwd: &str) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(cwd)
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_WORK_TREE");
    cmd
}

/// Create a read-only git Command that avoids optional index writes.
fn git_read_only(cwd: &str) -> Command {
    let mut cmd = git(cwd);
    cmd.arg("--no-optional-locks");
    cmd
}

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ConflictKind {
    BothModified,    // UU
    BothAdded,       // AA
    BothDeleted,     // DD
    AddedByUs,       // AU
    AddedByThem,     // UA
    DeletedByUs,     // DU
    DeletedByThem,   // UD
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileStatus {
    pub path: String,
    /// Raw porcelain index byte: ' ', 'M', 'A', 'D', 'R', 'C', 'U', '?'.
    pub index_status: char,
    /// Raw porcelain worktree byte: ' ', 'M', 'D', 'U', '?'.
    pub worktree_status: char,
    /// Set when the pair represents a merge conflict.
    pub conflict: Option<ConflictKind>,
    pub old_path: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileDiffStats {
    pub path: String,
    pub insertions: u32,
    pub deletions: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitStatus {
    pub files: Vec<FileStatus>,
    pub stats: Vec<FileDiffStats>,
    pub total_insertions: u32,
    pub total_deletions: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffLine {
    pub kind: String,
    pub content: String,
    pub old_line_number: Option<u32>,
    pub new_line_number: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffHunk {
    pub old_start: u32,
    pub old_count: u32,
    pub new_start: u32,
    pub new_count: u32,
    pub header: String,
    pub lines: Vec<DiffLine>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileDiff {
    pub path: String,
    pub status: String,
    pub hunks: Vec<DiffHunk>,
    pub stats: FileDiffStats,
    pub total_lines: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffContents {
    pub path: String,
    pub status: String,
    pub old_text: String,
    pub new_text: String,
    pub binary: bool,
}

// ---------------------------------------------------------------------------
// Git status
// ---------------------------------------------------------------------------

/// Get structured git status for a worktree: file list + diff stats.
pub fn get_git_status(worktree_path: &str) -> Result<GitStatus, String> {
    let files = parse_porcelain_status(worktree_path)?;
    let stats = parse_numstat(worktree_path)?;

    let total_insertions = stats.iter().map(|s| s.insertions).sum();
    let total_deletions = stats.iter().map(|s| s.deletions).sum();

    Ok(GitStatus {
        files,
        stats,
        total_insertions,
        total_deletions,
    })
}

fn parse_porcelain_status(worktree_path: &str) -> Result<Vec<FileStatus>, String> {
    let output = git_read_only(worktree_path)
        .args(["status", "--porcelain"])
        .output()
        .map_err(|e| format!("Failed to run git status: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("git status failed: {stderr}"));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut files = Vec::new();
    for line in stdout.lines() {
        if let Some(fs) = parse_porcelain_status_line(line) {
            // Skip directory entries (untracked dirs end with '/')
            if fs.path.ends_with('/') {
                continue;
            }
            files.push(fs);
        }
    }
    Ok(files)
}

/// Parse one line of `git status --porcelain` output into a FileStatus.
/// Public-in-crate so tests can call it directly without forging a real conflict.
pub(crate) fn parse_porcelain_status_line(line: &str) -> Option<FileStatus> {
    if line.len() < 4 {
        return None;
    }
    let bytes = line.as_bytes();
    let xy = (bytes[0] as char, bytes[1] as char);
    let path_part = &line[3..];

    // Renames: "R  old -> new" or "C  old -> new"
    let (path, old_path) = if path_part.contains(" -> ") {
        let parts: Vec<&str> = path_part.splitn(2, " -> ").collect();
        (parts[1].to_string(), Some(parts[0].to_string()))
    } else {
        (path_part.to_string(), None)
    };

    let conflict = match xy {
        ('U', 'U') => Some(ConflictKind::BothModified),
        ('A', 'A') => Some(ConflictKind::BothAdded),
        ('D', 'D') => Some(ConflictKind::BothDeleted),
        ('A', 'U') => Some(ConflictKind::AddedByUs),
        ('U', 'A') => Some(ConflictKind::AddedByThem),
        ('D', 'U') => Some(ConflictKind::DeletedByUs),
        ('U', 'D') => Some(ConflictKind::DeletedByThem),
        _ => None,
    };

    Some(FileStatus {
        path,
        index_status: xy.0,
        worktree_status: xy.1,
        conflict,
        old_path,
    })
}

const UNTRACKED_LINE_CAP: usize = 50_000;

fn parse_numstat(worktree_path: &str) -> Result<Vec<FileDiffStats>, String> {
    let mut stats = parse_tracked_numstat(worktree_path)?;
    stats.extend(parse_untracked_numstat(worktree_path)?);
    Ok(stats)
}

fn parse_tracked_numstat(worktree_path: &str) -> Result<Vec<FileDiffStats>, String> {
    let output = git_read_only(worktree_path)
        .args(["diff", "HEAD", "--numstat"])
        .output()
        .map_err(|e| format!("Failed to run git diff --numstat: {e}"))?;

    let stdout = if !output.status.success() {
        // HEAD might not exist yet (no commits) — fall back to staged diff
        let fallback = git_read_only(worktree_path)
            .args(["diff", "--cached", "--numstat"])
            .output()
            .map_err(|e| format!("Failed to run git diff --cached --numstat: {e}"))?;
        String::from_utf8_lossy(&fallback.stdout).to_string()
    } else {
        String::from_utf8_lossy(&output.stdout).to_string()
    };

    let mut stats = Vec::new();
    for line in stdout.lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < 3 {
            continue;
        }
        // Binary files show "-" — treat as 0/0.
        let insertions = parts[0].parse::<u32>().unwrap_or(0);
        let deletions = parts[1].parse::<u32>().unwrap_or(0);
        stats.push(FileDiffStats {
            path: parts[2].to_string(),
            insertions,
            deletions,
        });
    }
    Ok(stats)
}

fn parse_untracked_numstat(worktree_path: &str) -> Result<Vec<FileDiffStats>, String> {
    let output = git_read_only(worktree_path)
        .args(["ls-files", "--others", "--exclude-standard", "-z"])
        .output()
        .map_err(|e| format!("Failed to run git ls-files --others: {e}"))?;

    if !output.status.success() {
        return Ok(Vec::new());
    }

    let mut stats = Vec::new();
    let raw = output.stdout;
    for chunk in raw.split(|b| *b == 0u8) {
        if chunk.is_empty() {
            continue;
        }
        let path = match std::str::from_utf8(chunk) {
            Ok(s) => s.to_string(),
            Err(_) => continue,
        };
        let full = std::path::Path::new(worktree_path).join(&path);
        // Bounded read: skip oversize files (> 2MB) and stop counting once past UNTRACKED_LINE_CAP.
        let insertions = count_untracked_lines(&full);
        stats.push(FileDiffStats {
            path,
            insertions,
            deletions: 0,
        });
    }
    Ok(stats)
}

const UNTRACKED_MAX_BYTES: u64 = 2 * 1024 * 1024;

fn count_untracked_lines(path: &std::path::Path) -> u32 {
    use std::io::{BufRead, BufReader};

    let Ok(meta) = std::fs::metadata(path) else {
        return 0;
    };
    if !meta.is_file() || meta.len() > UNTRACKED_MAX_BYTES {
        return 0;
    }
    let Ok(file) = std::fs::File::open(path) else {
        return 0;
    };
    let mut reader = BufReader::new(file);
    let mut buf = Vec::new();
    let mut lines: usize = 0;
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) => break,
            Ok(_) => {
                if buf.contains(&0) || std::str::from_utf8(&buf).is_err() {
                    return 0;
                }
                lines += 1;
                if lines > UNTRACKED_LINE_CAP {
                    return 0;
                }
            }
            Err(_) => return 0,
        }
    }
    lines as u32
}

// ---------------------------------------------------------------------------
// Per-file diff
// ---------------------------------------------------------------------------

/// Get a structured diff for a single file.
/// `context_lines` controls how many surrounding lines to include (default 3, like git).
pub fn get_file_diff(
    worktree_path: &str,
    file_path: &str,
    context_lines: Option<u32>,
    ignore_whitespace: Option<bool>,
) -> Result<FileDiff, String> {
    let ctx_flag = format!("-U{}", context_lines.unwrap_or(3));

    let mut args = vec!["diff", &ctx_flag];
    if ignore_whitespace.unwrap_or(false) {
        args.push("-w");
    }
    args.extend(["HEAD", "--", file_path]);

    let output = git_read_only(worktree_path)
        .args(&args)
        .output()
        .map_err(|e| format!("Failed to get file diff: {e}"))?;

    // Fall back to --cached if HEAD doesn't exist
    let raw_diff = if !output.status.success() {
        let mut fallback_args = vec!["diff", &ctx_flag];
        if ignore_whitespace.unwrap_or(false) {
            fallback_args.push("-w");
        }
        fallback_args.extend(["--cached", "--", file_path]);

        let fallback = git_read_only(worktree_path)
            .args(&fallback_args)
            .output()
            .map_err(|e| format!("Failed to get file diff: {e}"))?;
        String::from_utf8_lossy(&fallback.stdout).to_string()
    } else {
        String::from_utf8_lossy(&output.stdout).to_string()
    };

    // If empty, try showing untracked file content as a full-add diff
    let raw_diff = if raw_diff.is_empty() {
        generate_untracked_diff(worktree_path, file_path)?
    } else {
        raw_diff
    };

    let hunks = parse_unified_diff(&raw_diff);

    // Compute stats from hunks
    let mut insertions: u32 = 0;
    let mut deletions: u32 = 0;
    for hunk in &hunks {
        for line in &hunk.lines {
            match line.kind.as_str() {
                "add" => insertions += 1,
                "delete" => deletions += 1,
                _ => {}
            }
        }
    }

    // Detect status from the diff header
    let status = if raw_diff.contains("new file mode") {
        "A"
    } else if raw_diff.contains("deleted file mode") {
        "D"
    } else {
        "M"
    };

    // Count total lines in the current file
    let full_path = std::path::Path::new(worktree_path).join(file_path);
    let total_lines = if full_path.exists() {
        std::fs::read_to_string(&full_path)
            .map(|c| c.lines().count() as u32)
            .unwrap_or(0)
    } else {
        0
    };

    Ok(FileDiff {
        path: file_path.to_string(),
        status: status.to_string(),
        hunks,
        stats: FileDiffStats {
            path: file_path.to_string(),
            insertions,
            deletions,
        },
        total_lines,
    })
}

/// Read lines from a file in the worktree (new version) or from HEAD (old version).
/// Returns the requested line range (1-indexed, inclusive).
pub fn get_file_context(
    worktree_path: &str,
    file_path: &str,
    start_line: u32,
    end_line: u32,
    version: &str,
) -> Result<Vec<String>, String> {
    let content = if version == "old" {
        // Read from HEAD
        let output = git_read_only(worktree_path)
            .args(["show", &format!("HEAD:{file_path}")])
            .output()
            .map_err(|e| format!("Failed to read file from HEAD: {e}"))?;

        if !output.status.success() {
            return Ok(Vec::new()); // File doesn't exist in HEAD (new file)
        }
        String::from_utf8_lossy(&output.stdout).to_string()
    } else {
        // Read from worktree (current version)
        let full_path = std::path::Path::new(worktree_path).join(file_path);
        std::fs::read_to_string(&full_path).map_err(|e| format!("Failed to read file: {e}"))?
    };

    let lines: Vec<String> = content.lines().map(|l| l.to_string()).collect();
    let start = (start_line as usize).saturating_sub(1);
    let end = (end_line as usize).min(lines.len());

    Ok(lines[start..end].to_vec())
}

/// Generate a synthetic diff for an untracked file (shows all lines as additions).
fn generate_untracked_diff(worktree_path: &str, file_path: &str) -> Result<String, String> {
    let full_path = std::path::Path::new(worktree_path).join(file_path);
    if !full_path.exists() {
        return Ok(String::new());
    }

    let content = std::fs::read_to_string(&full_path).map_err(|_| "Binary file".to_string())?;

    let line_count = content.lines().count();
    let mut diff = format!("--- /dev/null\n+++ b/{file_path}\n@@ -0,0 +1,{line_count} @@\n");
    for line in content.lines() {
        diff.push('+');
        diff.push_str(line);
        diff.push('\n');
    }
    Ok(diff)
}

// ---------------------------------------------------------------------------
// Unified diff parser
// ---------------------------------------------------------------------------

/// Parse a unified diff string into structured hunks.
pub fn parse_unified_diff(diff: &str) -> Vec<DiffHunk> {
    let mut hunks = Vec::new();
    let mut current_hunk: Option<DiffHunk> = None;
    let mut old_line: u32 = 0;
    let mut new_line: u32 = 0;

    for line in diff.lines() {
        // Hunk header: @@ -old_start,old_count +new_start,new_count @@
        if line.starts_with("@@ ") {
            if let Some(hunk) = current_hunk.take() {
                hunks.push(hunk);
            }

            if let Some(parsed) = parse_hunk_header(line) {
                old_line = parsed.old_start;
                new_line = parsed.new_start;
                current_hunk = Some(parsed);
            }
            continue;
        }

        // Skip diff metadata lines (before any hunk)
        if current_hunk.is_none() {
            continue;
        }

        let hunk = current_hunk.as_mut().unwrap();

        if let Some(content) = line.strip_prefix('+') {
            hunk.lines.push(DiffLine {
                kind: "add".to_string(),
                content: content.to_string(),
                old_line_number: None,
                new_line_number: Some(new_line),
            });
            new_line += 1;
        } else if let Some(content) = line.strip_prefix('-') {
            hunk.lines.push(DiffLine {
                kind: "delete".to_string(),
                content: content.to_string(),
                old_line_number: Some(old_line),
                new_line_number: None,
            });
            old_line += 1;
        } else if line.starts_with(' ') || line.is_empty() {
            let content = if line.is_empty() {
                String::new()
            } else {
                line[1..].to_string()
            };
            hunk.lines.push(DiffLine {
                kind: "context".to_string(),
                content,
                old_line_number: Some(old_line),
                new_line_number: Some(new_line),
            });
            old_line += 1;
            new_line += 1;
        } else if line == "\\ No newline at end of file" {
            // Skip this marker
        }
    }

    if let Some(hunk) = current_hunk {
        hunks.push(hunk);
    }

    hunks
}

fn parse_hunk_header(line: &str) -> Option<DiffHunk> {
    // @@ -old_start,old_count +new_start,new_count @@ optional context
    let line = line.strip_prefix("@@ ")?;
    let end = line.find(" @@")?;
    let range_part = &line[..end];
    let header_suffix = line[end + 3..].trim().to_string();

    let parts: Vec<&str> = range_part.split(' ').collect();
    if parts.len() != 2 {
        return None;
    }

    let old = parts[0].strip_prefix('-')?;
    let new = parts[1].strip_prefix('+')?;

    let (old_start, old_count) = parse_range(old);
    let (new_start, new_count) = parse_range(new);

    Some(DiffHunk {
        old_start,
        old_count,
        new_start,
        new_count,
        header: header_suffix,
        lines: Vec::new(),
    })
}

fn parse_range(s: &str) -> (u32, u32) {
    if let Some((start, count)) = s.split_once(',') {
        (start.parse().unwrap_or(1), count.parse().unwrap_or(1))
    } else {
        (s.parse().unwrap_or(1), 1)
    }
}

// ---------------------------------------------------------------------------
// Branch commits
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchCommit {
    pub hash: String,
    pub short_hash: String,
    pub message: String,
    pub author: String,
    pub timestamp: i64,
    pub files_changed: u32,
    pub insertions: u32,
    pub deletions: u32,
}

/// Compute the merge-base SHA between HEAD and the base branch.
/// Prefers `origin/<base>`, falls back to local `<base>`.
/// Returns `None` if no merge-base can be found.
pub fn find_merge_base(worktree_path: &str, base_branch: &str) -> Option<String> {
    let remote = format!("origin/{base_branch}");
    let remote_out = git_read_only(worktree_path)
        .args(["merge-base", &remote, "HEAD"])
        .output()
        .ok()?;

    if remote_out.status.success() {
        return Some(
            String::from_utf8_lossy(&remote_out.stdout)
                .trim()
                .to_string(),
        );
    }

    let local = git_read_only(worktree_path)
        .args(["merge-base", base_branch, "HEAD"])
        .output()
        .ok()?;

    if local.status.success() {
        Some(String::from_utf8_lossy(&local.stdout).trim().to_string())
    } else {
        None
    }
}

/// List commits on the current branch that are not on the base branch.
/// If `cached_merge_base` is provided, uses that instead of recomputing
/// (important for merged branches where the live merge-base shifts to HEAD).
pub fn get_branch_commits(
    worktree_path: &str,
    base_branch: &str,
    cached_merge_base: Option<&str>,
) -> Result<Vec<BranchCommit>, String> {
    let merge_base = match cached_merge_base {
        Some(sha) => sha.to_string(),
        None => match find_merge_base(worktree_path, base_branch) {
            Some(sha) => sha,
            None => return get_all_commits(worktree_path),
        },
    };

    let output = git_read_only(worktree_path)
        .args([
            "log",
            &format!("{merge_base}..HEAD"),
            "--format=%H%n%h%n%s%n%an%n%at",
            "--shortstat",
        ])
        .output()
        .map_err(|e| format!("Failed to get branch commits: {e}"))?;

    if !output.status.success() {
        return Ok(Vec::new());
    }

    parse_log_output(&String::from_utf8_lossy(&output.stdout))
}

/// Get files changed in a specific commit (as a GitStatus-like structure).
pub fn get_commit_files(worktree_path: &str, commit_hash: &str) -> Result<GitStatus, String> {
    // Get file list with status
    let output = git_read_only(worktree_path)
        .args([
            "diff-tree",
            "--no-commit-id",
            "-r",
            "--name-status",
            commit_hash,
        ])
        .output()
        .map_err(|e| format!("Failed to get commit files: {e}"))?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut files = Vec::new();

    for line in stdout.lines() {
        let parts: Vec<&str> = line.splitn(2, '\t').collect();
        if parts.len() != 2 {
            continue;
        }
        let index_ch = parts[0].chars().next().unwrap_or('M');
        files.push(FileStatus {
            path: parts[1].to_string(),
            index_status: index_ch,
            worktree_status: ' ',
            conflict: None,
            old_path: None,
        });
    }

    // Get stats
    let stat_output = git_read_only(worktree_path)
        .args([
            "diff-tree",
            "--no-commit-id",
            "-r",
            "--numstat",
            commit_hash,
        ])
        .output()
        .map_err(|e| format!("Failed to get commit stats: {e}"))?;

    let stat_stdout = String::from_utf8_lossy(&stat_output.stdout);
    let mut stats = Vec::new();
    let mut total_ins: u32 = 0;
    let mut total_del: u32 = 0;

    for line in stat_stdout.lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() != 3 {
            continue;
        }
        let ins = parts[0].parse::<u32>().unwrap_or(0);
        let del = parts[1].parse::<u32>().unwrap_or(0);
        total_ins += ins;
        total_del += del;
        stats.push(FileDiffStats {
            path: parts[2].to_string(),
            insertions: ins,
            deletions: del,
        });
    }

    Ok(GitStatus {
        files,
        stats,
        total_insertions: total_ins,
        total_deletions: total_del,
    })
}

/// Get the diff for a specific file in a specific commit.
pub fn get_commit_file_diff(
    worktree_path: &str,
    commit_hash: &str,
    file_path: &str,
    context_lines: Option<u32>,
    ignore_whitespace: Option<bool>,
) -> Result<FileDiff, String> {
    let ctx_flag = format!("-U{}", context_lines.unwrap_or(3));

    let mut args = vec!["diff-tree", "-p", "--no-commit-id", &ctx_flag];
    if ignore_whitespace.unwrap_or(false) {
        args.push("-w");
    }
    args.extend([commit_hash, "--", file_path]);

    let output = git_read_only(worktree_path)
        .args(&args)
        .output()
        .map_err(|e| format!("Failed to get commit file diff: {e}"))?;

    let raw_diff = String::from_utf8_lossy(&output.stdout).to_string();
    let hunks = parse_unified_diff(&raw_diff);

    let mut insertions: u32 = 0;
    let mut deletions: u32 = 0;
    for hunk in &hunks {
        for line in &hunk.lines {
            match line.kind.as_str() {
                "add" => insertions += 1,
                "delete" => deletions += 1,
                _ => {}
            }
        }
    }

    let status = if raw_diff.contains("new file mode") {
        "A"
    } else if raw_diff.contains("deleted file mode") {
        "D"
    } else {
        "M"
    };

    // For commit diffs, total_lines is less meaningful but we can approximate
    let full_path = std::path::Path::new(worktree_path).join(file_path);
    let total_lines = if full_path.exists() {
        std::fs::read_to_string(&full_path)
            .map(|c| c.lines().count() as u32)
            .unwrap_or(0)
    } else {
        0
    };

    Ok(FileDiff {
        path: file_path.to_string(),
        status: status.to_string(),
        hunks,
        stats: FileDiffStats {
            path: file_path.to_string(),
            insertions,
            deletions,
        },
        total_lines,
    })
}

// ---------------------------------------------------------------------------
// Raw old/new file contents — used by the side-by-side diff editor
// ---------------------------------------------------------------------------

/// Read a file from a git revision via `git show <rev>:<path>`.
/// Returns `(text, exists)`. Missing files are returned as empty + false.
fn read_at_rev(worktree_path: &str, rev: &str, file_path: &str) -> (String, bool) {
    let output = match git_read_only(worktree_path)
        .args(["show", &format!("{rev}:{file_path}")])
        .output()
    {
        Ok(o) => o,
        Err(_) => return (String::new(), false),
    };
    if !output.status.success() {
        return (String::new(), false);
    }
    (String::from_utf8_lossy(&output.stdout).to_string(), true)
}

/// Quick binary check — git's own --numstat marker is "-\t-".
fn is_binary_diff(worktree_path: &str, args: &[&str]) -> bool {
    let output = match git_read_only(worktree_path).args(args).output() {
        Ok(o) => o,
        Err(_) => return false,
    };
    let s = String::from_utf8_lossy(&output.stdout);
    s.lines().next().is_some_and(|l| l.starts_with("-\t-\t"))
}

/// Get full old + new text for a working-tree file (uncommitted changes vs HEAD).
pub fn get_file_diff_contents(
    worktree_path: &str,
    file_path: &str,
) -> Result<DiffContents, String> {
    if is_binary_diff(
        worktree_path,
        &["diff", "--numstat", "HEAD", "--", file_path],
    ) {
        return Ok(DiffContents {
            path: file_path.to_string(),
            status: "M".to_string(),
            old_text: String::new(),
            new_text: String::new(),
            binary: true,
        });
    }

    let (old_text, old_exists) = read_at_rev(worktree_path, "HEAD", file_path);

    let full_path = std::path::Path::new(worktree_path).join(file_path);
    let (new_text, new_exists) = match std::fs::read_to_string(&full_path) {
        Ok(s) => (s, true),
        Err(_) => (String::new(), false),
    };

    let status = if !old_exists && new_exists {
        "A"
    } else if old_exists && !new_exists {
        "D"
    } else {
        "M"
    };

    Ok(DiffContents {
        path: file_path.to_string(),
        status: status.to_string(),
        old_text,
        new_text,
        binary: false,
    })
}

/// Get full old + new text for a file at a specific commit (parent vs commit).
pub fn get_commit_file_contents(
    worktree_path: &str,
    commit_hash: &str,
    file_path: &str,
) -> Result<DiffContents, String> {
    if is_binary_diff(
        worktree_path,
        &[
            "diff-tree",
            "-p",
            "--numstat",
            "--no-commit-id",
            commit_hash,
            "--",
            file_path,
        ],
    ) {
        return Ok(DiffContents {
            path: file_path.to_string(),
            status: "M".to_string(),
            old_text: String::new(),
            new_text: String::new(),
            binary: true,
        });
    }

    let parent = format!("{commit_hash}^");
    let (old_text, old_exists) = read_at_rev(worktree_path, &parent, file_path);
    let (new_text, new_exists) = read_at_rev(worktree_path, commit_hash, file_path);

    let status = if !old_exists && new_exists {
        "A"
    } else if old_exists && !new_exists {
        "D"
    } else {
        "M"
    };

    Ok(DiffContents {
        path: file_path.to_string(),
        status: status.to_string(),
        old_text,
        new_text,
        binary: false,
    })
}

fn get_all_commits(worktree_path: &str) -> Result<Vec<BranchCommit>, String> {
    let output = git_read_only(worktree_path)
        .args(["log", "--format=%H%n%h%n%s%n%an%n%at", "--shortstat"])
        .output()
        .map_err(|e| format!("Failed to get commits: {e}"))?;

    if !output.status.success() {
        return Ok(Vec::new());
    }

    parse_log_output(&String::from_utf8_lossy(&output.stdout))
}

fn parse_log_output(text: &str) -> Result<Vec<BranchCommit>, String> {
    let mut commits = Vec::new();
    let mut lines = text.lines().peekable();

    while lines.peek().is_some() {
        // Skip blank lines between entries
        while lines.peek().is_some_and(|l| l.is_empty()) {
            lines.next();
        }

        let hash = match lines.next() {
            Some(h) if !h.is_empty() => h.to_string(),
            _ => break,
        };
        let short_hash = lines.next().unwrap_or("").to_string();
        let message = lines.next().unwrap_or("").to_string();
        let author = lines.next().unwrap_or("").to_string();
        let timestamp: i64 = lines.next().unwrap_or("0").parse().unwrap_or(0);

        // Next line might be a blank line, then the shortstat, or just a blank line
        let mut files_changed: u32 = 0;
        let mut insertions: u32 = 0;
        let mut deletions: u32 = 0;

        // Skip blank lines and look for the stat line
        while lines.peek().is_some_and(|l| l.is_empty()) {
            lines.next();
        }

        if let Some(stat_line) = lines.peek() {
            if stat_line.contains("file") && stat_line.contains("changed") {
                let stat = lines.next().unwrap();
                // Parse "N file(s) changed, N insertion(s)(+), N deletion(s)(-)"
                for part in stat.split(',') {
                    let part = part.trim();
                    if part.contains("changed") {
                        files_changed = part
                            .split_whitespace()
                            .next()
                            .and_then(|n| n.parse().ok())
                            .unwrap_or(0);
                    } else if part.contains("insertion") {
                        insertions = part
                            .split_whitespace()
                            .next()
                            .and_then(|n| n.parse().ok())
                            .unwrap_or(0);
                    } else if part.contains("deletion") {
                        deletions = part
                            .split_whitespace()
                            .next()
                            .and_then(|n| n.parse().ok())
                            .unwrap_or(0);
                    }
                }
            }
        }

        commits.push(BranchCommit {
            hash,
            short_hash,
            message,
            author,
            timestamp,
            files_changed,
            insertions,
            deletions,
        });
    }

    Ok(commits)
}

// ---------------------------------------------------------------------------
// Git actions (Phase 2)
// ---------------------------------------------------------------------------

/// Stage specific files.
pub fn stage_files(worktree_path: &str, paths: &[String]) -> Result<(), String> {
    let mut cmd = git(worktree_path);
    cmd.arg("add").arg("--");
    for p in paths {
        cmd.arg(p);
    }

    let output = cmd
        .output()
        .map_err(|e| format!("Failed to stage files: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("git add failed: {stderr}"));
    }
    Ok(())
}

/// Stage all changes.
pub fn stage_all(worktree_path: &str) -> Result<(), String> {
    let output = git(worktree_path)
        .args(["add", "-A"])
        .output()
        .map_err(|e| format!("Failed to stage all: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("git add -A failed: {stderr}"));
    }
    Ok(())
}

/// Unstage specific files.
pub fn unstage_files(worktree_path: &str, paths: &[String]) -> Result<(), String> {
    let mut cmd = git(worktree_path);
    cmd.args(["restore", "--staged", "--"]);
    for p in paths {
        cmd.arg(p);
    }

    let output = cmd
        .output()
        .map_err(|e| format!("Failed to unstage files: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("git restore --staged failed: {stderr}"));
    }
    Ok(())
}

/// Commit staged changes. Returns the commit hash.
pub fn commit(worktree_path: &str, message: &str) -> Result<String, String> {
    let output = git(worktree_path)
        .args(["commit", "-m", message])
        .output()
        .map_err(|e| format!("Failed to commit: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("git commit failed: {stderr}"));
    }

    // Get the commit hash
    let hash_output = git_read_only(worktree_path)
        .args(["rev-parse", "HEAD"])
        .output()
        .map_err(|e| format!("Failed to get commit hash: {e}"))?;

    Ok(String::from_utf8_lossy(&hash_output.stdout)
        .trim()
        .to_string())
}

/// Push branch to remote. Uses -u to set upstream on first push.
pub fn push_branch(worktree_path: &str) -> Result<(), String> {
    // Get current branch name
    let output = git_read_only(worktree_path)
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .output()
        .map_err(|e| format!("Failed to get branch: {e}"))?;

    let branch = String::from_utf8_lossy(&output.stdout).trim().to_string();

    let output = git(worktree_path)
        .args(["push", "-u", "origin", &branch])
        .output()
        .map_err(|e| format!("Failed to push: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("git push failed: {stderr}"));
    }
    Ok(())
}

/// Pull with rebase.
pub fn pull_branch(worktree_path: &str) -> Result<String, String> {
    let output = git(worktree_path)
        .args(["pull", "--rebase"])
        .output()
        .map_err(|e| format!("Failed to pull: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("git pull failed: {stderr}"));
    }

    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Discard a list of paths.
/// - Tracked files are reverted via `git checkout HEAD -- <paths>`.
/// - Untracked files are removed from disk.
pub fn discard_files(worktree_path: &str, paths: &[String]) -> Result<(), String> {
    if paths.is_empty() {
        return Ok(());
    }

    // Classify: ask git which of the given paths are tracked.
    let mut tracked = Vec::new();
    let mut untracked = Vec::new();
    for p in paths {
        let out = git_read_only(worktree_path)
            .args(["ls-files", "--error-unmatch", "--", p])
            .output()
            .map_err(|e| format!("Failed to classify path: {e}"))?;
        if out.status.success() {
            tracked.push(p.clone());
        } else {
            untracked.push(p.clone());
        }
    }

    if !tracked.is_empty() {
        let mut cmd = git(worktree_path);
        cmd.args(["checkout", "HEAD", "--"]);
        for p in &tracked {
            cmd.arg(p);
        }
        let out = cmd.output().map_err(|e| format!("Failed to discard: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "git checkout HEAD failed: {}",
                String::from_utf8_lossy(&out.stderr)
            ));
        }
    }

    for p in &untracked {
        let full = std::path::Path::new(worktree_path).join(p);
        if full.is_file() {
            std::fs::remove_file(&full).map_err(|e| format!("Failed to remove {p}: {e}"))?;
        }
    }
    Ok(())
}

/// Discard every unstaged change: revert tracked, clean untracked.
pub fn discard_all_unstaged(worktree_path: &str) -> Result<(), String> {
    let out = git(worktree_path)
        .args(["checkout", "HEAD", "--", "."])
        .output()
        .map_err(|e| format!("Failed to checkout: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git checkout HEAD failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }

    let out = git(worktree_path)
        .args(["clean", "-fd"])
        .output()
        .map_err(|e| format!("Failed to clean: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git clean -fd failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(())
}

/// Unstage everything in the index (equivalent to `git reset HEAD --`).
pub fn unstage_all(worktree_path: &str) -> Result<(), String> {
    let out = git(worktree_path)
        .args(["reset", "HEAD", "--"])
        .output()
        .map_err(|e| format!("Failed to reset: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git reset HEAD failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(())
}

/// Amend the last commit with a new message (and any currently staged changes).
pub fn commit_amend(worktree_path: &str, message: &str) -> Result<String, String> {
    let out = git(worktree_path)
        .args(["commit", "--amend", "-m", message])
        .output()
        .map_err(|e| format!("Failed to amend: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git commit --amend failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let hash_out = git_read_only(worktree_path)
        .args(["rev-parse", "HEAD"])
        .output()
        .map_err(|e| format!("Failed to read HEAD: {e}"))?;
    Ok(String::from_utf8_lossy(&hash_out.stdout).trim().to_string())
}

/// Undo the last commit, keeping its changes staged (`git reset --soft HEAD~1`).
pub fn undo_last_commit(worktree_path: &str) -> Result<(), String> {
    let out = git(worktree_path)
        .args(["reset", "--soft", "HEAD~1"])
        .output()
        .map_err(|e| format!("Failed to undo last commit: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git reset --soft HEAD~1 failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(())
}

/// Revert a commit by creating a new commit that inverts its changes
/// (`git revert --no-edit <hash>`). May produce conflicts that the user must
/// resolve in the Changes pane before the revert commit is finalized.
pub fn revert_commit(worktree_path: &str, hash: &str) -> Result<(), String> {
    let out = git(worktree_path)
        .args(["revert", "--no-edit", hash])
        .output()
        .map_err(|e| format!("Failed to revert commit: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git revert failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(())
}

/// Resolve a conflict by taking either side, then stage the file.
/// `choice` must be "ours" or "theirs".
pub fn resolve_conflict(
    worktree_path: &str,
    file_path: &str,
    choice: &str,
) -> Result<(), String> {
    let flag = match choice {
        "ours" => "--ours",
        "theirs" => "--theirs",
        other => return Err(format!("Invalid choice '{other}': expected 'ours' or 'theirs'")),
    };

    let out = git(worktree_path)
        .args(["checkout", flag, "--", file_path])
        .output()
        .map_err(|e| format!("Failed to checkout {flag}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git checkout {flag} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }

    let out = git(worktree_path)
        .args(["add", "--", file_path])
        .output()
        .map_err(|e| format!("Failed to stage resolved file: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git add failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(())
}

/// Diff between HEAD and the staging index for a file.
pub fn get_staged_diff(
    worktree_path: &str,
    file_path: &str,
    context_lines: Option<u32>,
    ignore_whitespace: Option<bool>,
) -> Result<FileDiff, String> {
    scoped_diff(worktree_path, file_path, context_lines, ignore_whitespace, &["--cached"])
}

/// Diff between the staging index and the worktree for a file.
pub fn get_unstaged_diff(
    worktree_path: &str,
    file_path: &str,
    context_lines: Option<u32>,
    ignore_whitespace: Option<bool>,
) -> Result<FileDiff, String> {
    scoped_diff(worktree_path, file_path, context_lines, ignore_whitespace, &[])
}

fn scoped_diff(
    worktree_path: &str,
    file_path: &str,
    context_lines: Option<u32>,
    ignore_whitespace: Option<bool>,
    extra: &[&str],
) -> Result<FileDiff, String> {
    let ctx_flag = format!("-U{}", context_lines.unwrap_or(3));
    let mut args = vec!["diff", &ctx_flag];
    if ignore_whitespace.unwrap_or(false) {
        args.push("-w");
    }
    args.extend(extra);
    args.extend(["--", file_path]);

    let output = git_read_only(worktree_path)
        .args(&args)
        .output()
        .map_err(|e| format!("Failed to get scoped diff: {e}"))?;

    let raw_diff = String::from_utf8_lossy(&output.stdout).to_string();
    let hunks = parse_unified_diff(&raw_diff);

    let mut insertions: u32 = 0;
    let mut deletions: u32 = 0;
    for h in &hunks {
        for l in &h.lines {
            match l.kind.as_str() {
                "add" => insertions += 1,
                "delete" => deletions += 1,
                _ => {}
            }
        }
    }

    let status = if raw_diff.contains("new file mode") {
        "A"
    } else if raw_diff.contains("deleted file mode") {
        "D"
    } else {
        "M"
    };

    let full_path = std::path::Path::new(worktree_path).join(file_path);
    let total_lines = if full_path.exists() {
        std::fs::read_to_string(&full_path)
            .map(|c| c.lines().count() as u32)
            .unwrap_or(0)
    } else {
        0
    };

    Ok(FileDiff {
        path: file_path.to_string(),
        status: status.to_string(),
        hunks,
        stats: FileDiffStats {
            path: file_path.to_string(),
            insertions,
            deletions,
        },
        total_lines,
    })
}

/// Side-by-side: HEAD text vs index text for a file.
pub fn get_staged_diff_contents(
    worktree_path: &str,
    file_path: &str,
) -> Result<DiffContents, String> {
    if is_binary_diff(
        worktree_path,
        &["diff", "--numstat", "--cached", "--", file_path],
    ) {
        return Ok(DiffContents {
            path: file_path.to_string(),
            status: "M".to_string(),
            old_text: String::new(),
            new_text: String::new(),
            binary: true,
        });
    }
    let (old_text, old_exists) = read_at_rev(worktree_path, "HEAD", file_path);

    let out = git_read_only(worktree_path)
        .args(["show", &format!(":{file_path}")])
        .output();
    let (new_text, new_exists) = match out {
        Ok(o) if o.status.success() => (String::from_utf8_lossy(&o.stdout).to_string(), true),
        _ => (String::new(), false),
    };

    let status = if !old_exists && new_exists {
        "A"
    } else if old_exists && !new_exists {
        "D"
    } else {
        "M"
    };
    Ok(DiffContents {
        path: file_path.to_string(),
        status: status.to_string(),
        old_text,
        new_text,
        binary: false,
    })
}

/// Side-by-side: index text vs worktree file for a file.
pub fn get_unstaged_diff_contents(
    worktree_path: &str,
    file_path: &str,
) -> Result<DiffContents, String> {
    if is_binary_diff(
        worktree_path,
        &["diff", "--numstat", "--", file_path],
    ) {
        return Ok(DiffContents {
            path: file_path.to_string(),
            status: "M".to_string(),
            old_text: String::new(),
            new_text: String::new(),
            binary: true,
        });
    }
    let out = git_read_only(worktree_path)
        .args(["show", &format!(":{file_path}")])
        .output();
    let (old_text, old_exists) = match out {
        Ok(o) if o.status.success() => (String::from_utf8_lossy(&o.stdout).to_string(), true),
        _ => (String::new(), false),
    };

    let full_path = std::path::Path::new(worktree_path).join(file_path);
    let (new_text, new_exists) = match std::fs::read_to_string(&full_path) {
        Ok(s) => (s, true),
        Err(_) => (String::new(), false),
    };

    let status = if !old_exists && new_exists {
        "A"
    } else if old_exists && !new_exists {
        "D"
    } else {
        "M"
    };
    Ok(DiffContents {
        path: file_path.to_string(),
        status: status.to_string(),
        old_text,
        new_text,
        binary: false,
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{Duration, SystemTime};

    fn init_test_repo() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        let repo_path = dir.path().join("repo");
        fs::create_dir(&repo_path).unwrap();

        let rp = repo_path.to_str().unwrap();
        git(rp).args(["init"]).output().unwrap();
        git(rp)
            .args(["config", "user.email", "test@test.com"])
            .output()
            .unwrap();
        git(rp)
            .args(["config", "user.name", "Test"])
            .output()
            .unwrap();

        fs::write(repo_path.join("README.md"), "# test\n").unwrap();
        git(rp).args(["add", "."]).output().unwrap();
        git(rp).args(["commit", "-m", "init"]).output().unwrap();

        (dir, rp.to_string())
    }

    fn index_mtime(repo_path: &str) -> SystemTime {
        fs::metadata(format!("{repo_path}/.git/index"))
            .unwrap()
            .modified()
            .unwrap()
    }

    #[test]
    fn status_clean_repo() {
        let (_dir, rp) = init_test_repo();
        let status = get_git_status(&rp).unwrap();
        assert!(status.files.is_empty());
        assert_eq!(status.total_insertions, 0);
        assert_eq!(status.total_deletions, 0);
    }

    #[test]
    fn status_with_changes() {
        let (_dir, rp) = init_test_repo();

        fs::write(format!("{rp}/new.txt"), "hello\nworld\n").unwrap();
        fs::write(format!("{rp}/README.md"), "# updated\n").unwrap();

        let status = get_git_status(&rp).unwrap();
        assert!(!status.files.is_empty());
        // Should have at least the untracked new.txt and modified README.md
        assert!(status.files.iter().any(|f| f.path == "new.txt"));
        assert!(status.files.iter().any(|f| f.path == "README.md"));
    }

    #[test]
    fn status_staged_file() {
        let (_dir, rp) = init_test_repo();

        fs::write(format!("{rp}/staged.txt"), "staged content\n").unwrap();
        git(&rp).args(["add", "staged.txt"]).output().unwrap();

        let status = get_git_status(&rp).unwrap();
        let staged = status
            .files
            .iter()
            .find(|f| f.path == "staged.txt")
            .unwrap();
        assert_eq!(staged.index_status, 'A');
        assert_eq!(staged.worktree_status, ' ');
        assert_eq!(staged.conflict, None);
    }

    #[test]
    fn get_git_status_does_not_touch_git_index() {
        let (_dir, rp) = init_test_repo();

        fs::write(format!("{rp}/README.md"), "# updated\n").unwrap();
        let before = index_mtime(&rp);

        std::thread::sleep(Duration::from_secs(1));
        get_git_status(&rp).unwrap();
        let after = index_mtime(&rp);

        assert_eq!(after, before);
    }

    #[test]
    fn file_diff_modified() {
        let (_dir, rp) = init_test_repo();

        fs::write(format!("{rp}/README.md"), "# updated\nline 2\n").unwrap();

        let diff = get_file_diff(&rp, "README.md", None, None).unwrap();
        assert_eq!(diff.path, "README.md");
        assert_eq!(diff.status, "M");
        assert!(!diff.hunks.is_empty());
        assert!(diff.stats.insertions > 0 || diff.stats.deletions > 0);
    }

    #[test]
    fn file_diff_new_file() {
        let (_dir, rp) = init_test_repo();

        fs::write(format!("{rp}/brand-new.txt"), "line one\nline two\n").unwrap();
        git(&rp).args(["add", "brand-new.txt"]).output().unwrap();

        let diff = get_file_diff(&rp, "brand-new.txt", None, None).unwrap();
        assert_eq!(diff.status, "A");
        assert_eq!(diff.stats.insertions, 2);
        assert_eq!(diff.stats.deletions, 0);
    }

    #[test]
    fn file_diff_untracked() {
        let (_dir, rp) = init_test_repo();

        fs::write(format!("{rp}/untracked.txt"), "hello\n").unwrap();

        let diff = get_file_diff(&rp, "untracked.txt", None, None).unwrap();
        assert!(!diff.hunks.is_empty());
        assert_eq!(diff.stats.insertions, 1);
    }

    #[test]
    fn parse_hunk_header_basic() {
        let hunk = parse_hunk_header("@@ -1,5 +1,7 @@ fn main()").unwrap();
        assert_eq!(hunk.old_start, 1);
        assert_eq!(hunk.old_count, 5);
        assert_eq!(hunk.new_start, 1);
        assert_eq!(hunk.new_count, 7);
        assert_eq!(hunk.header, "fn main()");
    }

    #[test]
    fn parse_hunk_header_single_line() {
        let hunk = parse_hunk_header("@@ -1 +1 @@").unwrap();
        assert_eq!(hunk.old_start, 1);
        assert_eq!(hunk.old_count, 1);
        assert_eq!(hunk.new_start, 1);
        assert_eq!(hunk.new_count, 1);
    }

    #[test]
    fn parse_unified_diff_basic() {
        let diff = "\
--- a/file.txt
+++ b/file.txt
@@ -1,3 +1,4 @@
 line 1
-old line 2
+new line 2
+added line
 line 3
";
        let hunks = parse_unified_diff(diff);
        assert_eq!(hunks.len(), 1);
        let h = &hunks[0];
        assert_eq!(h.lines.len(), 5);
        assert_eq!(h.lines[0].kind, "context");
        assert_eq!(h.lines[1].kind, "delete");
        assert_eq!(h.lines[2].kind, "add");
        assert_eq!(h.lines[3].kind, "add");
        assert_eq!(h.lines[4].kind, "context");
    }

    #[test]
    fn parse_unified_diff_line_numbers() {
        let diff = "\
--- a/file.txt
+++ b/file.txt
@@ -5,3 +5,3 @@
 context
-removed
+added
 context
";
        let hunks = parse_unified_diff(diff);
        let h = &hunks[0];

        // Context line at old:5, new:5
        assert_eq!(h.lines[0].old_line_number, Some(5));
        assert_eq!(h.lines[0].new_line_number, Some(5));

        // Deleted line at old:6
        assert_eq!(h.lines[1].old_line_number, Some(6));
        assert_eq!(h.lines[1].new_line_number, None);

        // Added line at new:6
        assert_eq!(h.lines[2].old_line_number, None);
        assert_eq!(h.lines[2].new_line_number, Some(6));
    }

    #[test]
    fn stage_and_commit() {
        let (_dir, rp) = init_test_repo();

        fs::write(format!("{rp}/commit-me.txt"), "content\n").unwrap();
        stage_files(&rp, &["commit-me.txt".to_string()]).unwrap();

        let hash = commit(&rp, "test commit").unwrap();
        assert!(!hash.is_empty());
        assert!(hash.len() >= 7); // at least short hash

        let status = get_git_status(&rp).unwrap();
        assert!(status.files.is_empty());
    }

    #[test]
    fn stage_all_and_unstage() {
        let (_dir, rp) = init_test_repo();

        fs::write(format!("{rp}/a.txt"), "a\n").unwrap();
        fs::write(format!("{rp}/b.txt"), "b\n").unwrap();

        stage_all(&rp).unwrap();
        let status = get_git_status(&rp).unwrap();
        assert!(status.files.iter().all(|f| f.index_status != ' ' && f.index_status != '?'));

        unstage_files(&rp, &["a.txt".to_string()]).unwrap();
        let status = get_git_status(&rp).unwrap();
        let a = status.files.iter().find(|f| f.path == "a.txt").unwrap();
        assert_eq!(a.index_status, '?');
    }

    #[test]
    fn status_classifies_all_conflict_pairs() {
        let uu = parse_porcelain_status_line("UU file.txt").expect("parses");
        assert_eq!(uu.conflict, Some(ConflictKind::BothModified));
        assert_eq!(uu.path, "file.txt");

        let aa = parse_porcelain_status_line("AA file.txt").expect("parses");
        assert_eq!(aa.conflict, Some(ConflictKind::BothAdded));

        let dd = parse_porcelain_status_line("DD file.txt").expect("parses");
        assert_eq!(dd.conflict, Some(ConflictKind::BothDeleted));

        let au = parse_porcelain_status_line("AU file.txt").expect("parses");
        assert_eq!(au.conflict, Some(ConflictKind::AddedByUs));

        let ua = parse_porcelain_status_line("UA file.txt").expect("parses");
        assert_eq!(ua.conflict, Some(ConflictKind::AddedByThem));

        let du = parse_porcelain_status_line("DU file.txt").expect("parses");
        assert_eq!(du.conflict, Some(ConflictKind::DeletedByUs));

        let ud = parse_porcelain_status_line("UD file.txt").expect("parses");
        assert_eq!(ud.conflict, Some(ConflictKind::DeletedByThem));
    }

    #[test]
    fn numstat_includes_untracked_line_counts() {
        let (_dir, rp) = init_test_repo();
        fs::write(format!("{rp}/new.txt"), "line1\nline2\nline3\n").unwrap();

        let status = get_git_status(&rp).unwrap();
        let new_stats = status.stats.iter().find(|s| s.path == "new.txt").unwrap();
        assert_eq!(new_stats.insertions, 3);
        assert_eq!(new_stats.deletions, 0);
        assert_eq!(status.total_insertions >= 3, true);
    }

    #[test]
    fn numstat_caps_pathological_untracked_files() {
        let (_dir, rp) = init_test_repo();
        let big = "x\n".repeat(60_000);
        fs::write(format!("{rp}/big.txt"), big).unwrap();

        let status = get_git_status(&rp).unwrap();
        let big_stats = status.stats.iter().find(|s| s.path == "big.txt").unwrap();
        assert_eq!(big_stats.insertions, 0);
        assert_eq!(big_stats.deletions, 0);
    }

    // -------------------------------------------------------------------------
    // discard tests
    // -------------------------------------------------------------------------

    #[test]
    fn discard_files_reverts_modified_and_removes_untracked() {
        let (_dir, rp) = init_test_repo();

        // Modified tracked file
        fs::write(format!("{rp}/README.md"), "# changed\n").unwrap();
        // Untracked file
        fs::write(format!("{rp}/scratch.txt"), "junk\n").unwrap();

        discard_files(&rp, &["README.md".to_string(), "scratch.txt".to_string()]).unwrap();

        // README reverted
        let readme = fs::read_to_string(format!("{rp}/README.md")).unwrap();
        assert_eq!(readme, "# test\n");
        // scratch removed
        assert!(!std::path::Path::new(&format!("{rp}/scratch.txt")).exists());
    }

    #[test]
    fn discard_all_unstaged_reverts_and_cleans() {
        let (_dir, rp) = init_test_repo();
        fs::write(format!("{rp}/README.md"), "# changed\n").unwrap();
        fs::write(format!("{rp}/scratch.txt"), "junk\n").unwrap();
        fs::create_dir_all(format!("{rp}/sub")).unwrap();
        fs::write(format!("{rp}/sub/file.txt"), "junk\n").unwrap();

        discard_all_unstaged(&rp).unwrap();

        let readme = fs::read_to_string(format!("{rp}/README.md")).unwrap();
        assert_eq!(readme, "# test\n");
        assert!(!std::path::Path::new(&format!("{rp}/scratch.txt")).exists());
        assert!(!std::path::Path::new(&format!("{rp}/sub")).exists());
    }

    // -------------------------------------------------------------------------
    // unstage_all test
    // -------------------------------------------------------------------------

    #[test]
    fn unstage_all_clears_index() {
        let (_dir, rp) = init_test_repo();
        fs::write(format!("{rp}/a.txt"), "a\n").unwrap();
        fs::write(format!("{rp}/b.txt"), "b\n").unwrap();
        git(&rp).args(["add", "."]).output().unwrap();

        let before = get_git_status(&rp).unwrap();
        assert!(before.files.iter().all(|f| f.index_status != ' ' && f.index_status != '?'));

        unstage_all(&rp).unwrap();

        let after = get_git_status(&rp).unwrap();
        // After reset, both should now be untracked again (?? state).
        assert!(after.files.iter().all(|f| f.index_status == '?' && f.worktree_status == '?'));
    }

    // -------------------------------------------------------------------------
    // commit_amend test
    // -------------------------------------------------------------------------

    #[test]
    fn commit_amend_rewrites_last_commit_message() {
        let (_dir, rp) = init_test_repo();
        let original_hash = git_read_only(&rp)
            .args(["rev-parse", "HEAD"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap();

        // Stage a tweak so amend has new content.
        fs::write(format!("{rp}/README.md"), "# amended\n").unwrap();
        git(&rp).args(["add", "README.md"]).output().unwrap();

        let new_hash = commit_amend(&rp, "init (amended)").unwrap();
        assert_ne!(new_hash, original_hash);

        let msg = git_read_only(&rp)
            .args(["log", "-1", "--format=%s"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap();
        assert_eq!(msg, "init (amended)");
    }

    // -------------------------------------------------------------------------
    // resolve_conflict tests
    // -------------------------------------------------------------------------

    fn forge_conflict(rp: &str) {
        // Capture the initial branch name (could be "main" or "master").
        let initial_branch = git_read_only(rp)
            .args(["branch", "--show-current"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap();

        // Branch A with "ours" content.
        git(rp).args(["checkout", "-b", "branch-a"]).output().unwrap();
        fs::write(format!("{rp}/conflict.txt"), "ours-line\n").unwrap();
        git(rp).args(["add", "."]).output().unwrap();
        git(rp).args(["commit", "-m", "ours"]).output().unwrap();

        // Branch B with "theirs" content.
        git(rp).args(["checkout", &initial_branch]).output().unwrap();
        git(rp).args(["checkout", "-b", "branch-b"]).output().unwrap();
        fs::write(format!("{rp}/conflict.txt"), "theirs-line\n").unwrap();
        git(rp).args(["add", "."]).output().unwrap();
        git(rp).args(["commit", "-m", "theirs"]).output().unwrap();

        // Try to merge branch-a into branch-b; conflict expected.
        let _ = git(rp).args(["merge", "branch-a", "--no-edit"]).output();
    }

    #[test]
    fn resolve_conflict_ours_keeps_our_content() {
        let (_dir, rp) = init_test_repo();
        forge_conflict(&rp);

        resolve_conflict(&rp, "conflict.txt", "ours").unwrap();

        let content = fs::read_to_string(format!("{rp}/conflict.txt")).unwrap();
        // 'ours' from the perspective of branch-b is branch-b's line.
        assert_eq!(content, "theirs-line\n");

        let status = get_git_status(&rp).unwrap();
        let f = status.files.iter().find(|f| f.path == "conflict.txt");
        // After resolve + add, the file should no longer be in conflict (or absent).
        assert!(f.map(|f| f.conflict.is_none()).unwrap_or(true));
    }

    #[test]
    fn resolve_conflict_theirs_takes_other_content() {
        let (_dir, rp) = init_test_repo();
        forge_conflict(&rp);

        resolve_conflict(&rp, "conflict.txt", "theirs").unwrap();

        let content = fs::read_to_string(format!("{rp}/conflict.txt")).unwrap();
        // 'theirs' from the perspective of branch-b is branch-a's line.
        assert_eq!(content, "ours-line\n");
    }

    #[test]
    fn resolve_conflict_rejects_invalid_choice() {
        let (_dir, rp) = init_test_repo();
        let err = resolve_conflict(&rp, "any.txt", "neither").unwrap_err();
        assert!(err.contains("ours") || err.contains("theirs"));
    }

    #[test]
    fn undo_last_commit_keeps_changes_staged() {
        let (_dir, rp) = init_test_repo();

        let head_before = git_read_only(&rp).args(["rev-parse", "HEAD"]).output().unwrap();
        let hash_before = String::from_utf8_lossy(&head_before.stdout).trim().to_string();

        fs::write(format!("{rp}/new.txt"), "hello\n").unwrap();
        git(&rp).args(["add", "new.txt"]).output().unwrap();
        git(&rp).args(["commit", "-m", "add new"]).output().unwrap();

        let head_committed = git_read_only(&rp).args(["rev-parse", "HEAD"]).output().unwrap();
        let hash_committed = String::from_utf8_lossy(&head_committed.stdout).trim().to_string();
        assert_ne!(hash_committed, hash_before);

        undo_last_commit(&rp).unwrap();

        let head_after = git_read_only(&rp).args(["rev-parse", "HEAD"]).output().unwrap();
        let hash_after = String::from_utf8_lossy(&head_after.stdout).trim().to_string();
        assert_eq!(hash_after, hash_before, "HEAD should move back to the parent");

        // The file should still exist AND be staged (index_status='A')
        assert!(std::path::Path::new(&format!("{rp}/new.txt")).exists());
        let status = get_git_status(&rp).unwrap();
        let f = status.files.iter().find(|f| f.path == "new.txt").expect("new.txt should still be tracked");
        assert_eq!(f.index_status, 'A');
        assert_eq!(f.worktree_status, ' ');
    }

    #[test]
    fn revert_commit_creates_inverse_commit() {
        let (_dir, rp) = init_test_repo();

        // Make a commit that adds a file
        fs::write(format!("{rp}/added.txt"), "added\n").unwrap();
        git(&rp).args(["add", "added.txt"]).output().unwrap();
        git(&rp).args(["commit", "-m", "add added.txt"]).output().unwrap();

        let target_hash = String::from_utf8_lossy(
            &git_read_only(&rp).args(["rev-parse", "HEAD"]).output().unwrap().stdout
        ).trim().to_string();

        revert_commit(&rp, &target_hash).unwrap();

        // After revert, the file should be gone (the inverse was applied + auto-committed)
        assert!(!std::path::Path::new(&format!("{rp}/added.txt")).exists());

        // A new commit should be on top
        let new_head = String::from_utf8_lossy(
            &git_read_only(&rp).args(["rev-parse", "HEAD"]).output().unwrap().stdout
        ).trim().to_string();
        assert_ne!(new_head, target_hash, "HEAD should be a new commit, not the reverted one");

        let log_msg = String::from_utf8_lossy(
            &git_read_only(&rp).args(["log", "-1", "--format=%s"]).output().unwrap().stdout
        ).trim().to_string();
        assert!(log_msg.contains("Revert"), "Commit message should mark this as a revert");
    }

    // -------------------------------------------------------------------------
    // scoped diff tests
    // -------------------------------------------------------------------------

    #[test]
    fn staged_diff_returns_index_vs_head() {
        let (_dir, rp) = init_test_repo();
        fs::write(format!("{rp}/README.md"), "# v2\n").unwrap();
        git(&rp).args(["add", "README.md"]).output().unwrap();
        // Now modify worktree again so MM state.
        fs::write(format!("{rp}/README.md"), "# v3\n").unwrap();

        let staged = get_staged_diff(&rp, "README.md", None, None).unwrap();
        let staged_text: String = staged
            .hunks
            .iter()
            .flat_map(|h| h.lines.iter())
            .filter(|l| l.kind == "add")
            .map(|l| l.content.clone())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(staged_text.contains("# v2"));
        assert!(!staged_text.contains("# v3"));

        let unstaged = get_unstaged_diff(&rp, "README.md", None, None).unwrap();
        let unstaged_text: String = unstaged
            .hunks
            .iter()
            .flat_map(|h| h.lines.iter())
            .filter(|l| l.kind == "add")
            .map(|l| l.content.clone())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(unstaged_text.contains("# v3"));
    }

    #[test]
    fn staged_diff_contents_returns_head_vs_index_strings() {
        let (_dir, rp) = init_test_repo();
        fs::write(format!("{rp}/README.md"), "# v2\n").unwrap();
        git(&rp).args(["add", "README.md"]).output().unwrap();
        fs::write(format!("{rp}/README.md"), "# v3\n").unwrap();

        let dc = get_staged_diff_contents(&rp, "README.md").unwrap();
        assert_eq!(dc.old_text, "# test\n");
        assert_eq!(dc.new_text, "# v2\n");

        let ud = get_unstaged_diff_contents(&rp, "README.md").unwrap();
        assert_eq!(ud.old_text, "# v2\n");
        assert_eq!(ud.new_text, "# v3\n");
    }

    #[test]
    fn status_separates_index_and_worktree_dimensions() {
        let mm = parse_porcelain_status_line("MM file.txt").unwrap();
        assert_eq!(mm.index_status, 'M');
        assert_eq!(mm.worktree_status, 'M');
        assert_eq!(mm.conflict, None);

        let m_space = parse_porcelain_status_line("M  file.txt").unwrap();
        assert_eq!(m_space.index_status, 'M');
        assert_eq!(m_space.worktree_status, ' ');

        let space_m = parse_porcelain_status_line(" M file.txt").unwrap();
        assert_eq!(space_m.index_status, ' ');
        assert_eq!(space_m.worktree_status, 'M');

        let untracked = parse_porcelain_status_line("?? file.txt").unwrap();
        assert_eq!(untracked.index_status, '?');
        assert_eq!(untracked.worktree_status, '?');

        let renamed = parse_porcelain_status_line("R  old.txt -> new.txt").unwrap();
        assert_eq!(renamed.index_status, 'R');
        assert_eq!(renamed.path, "new.txt");
        assert_eq!(renamed.old_path.as_deref(), Some("old.txt"));
    }
}
