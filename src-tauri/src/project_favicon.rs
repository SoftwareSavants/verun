//! Discover a project's local favicon / app icon and encode it as a small
//! `data:` URI for the sidebar. Pure local filesystem lookup (no network I/O),
//! called inside `spawn_blocking` from `ipc::get_project_favicons`.

use base64::Engine;
use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Hard cap so oversized unoptimized icons never bloat IPC or memory.
const MAX_FAVICON_BYTES: u64 = 256 * 1024;
/// Cap on how much of `index.html` we scan for `<link rel="icon">`.
const MAX_HTML_SCAN_BYTES: usize = 32 * 1024;

/// Relative paths checked inside a project root (or a monorepo app dir),
/// ordered to prefer crisp SVGs and PNGs over `.ico` fallbacks.
const CANDIDATE_PATHS: &[&str] = &[
    // Next.js App Router
    "app/icon.svg",
    "app/icon.png",
    "src/app/icon.svg",
    "src/app/icon.png",
    "app/favicon.ico",
    "src/app/favicon.ico",
    // Standard web public/
    "public/favicon.svg",
    "public/favicon.png",
    "public/favicon-32x32.png",
    "public/favicon-16x16.png",
    "public/icon.svg",
    "public/icon.png",
    "public/apple-touch-icon.png",
    "public/favicon.ico",
    // SvelteKit / Hugo / static/
    "static/favicon.svg",
    "static/favicon.png",
    "static/favicon.ico",
    // Shopify themes & general assets/
    "assets/favicon.svg",
    "assets/favicon.png",
    "assets/favicon.ico",
    "src/assets/favicon.svg",
    "src/assets/favicon.png",
    "src/assets/icon.svg",
    "src/assets/icon.png",
    // Repo root
    "favicon.svg",
    "favicon.png",
    "favicon.ico",
    // Tauri desktop apps
    "src-tauri/icons/32x32.png",
    "src-tauri/icons/128x128.png",
    "src-tauri/icons/icon.png",
    // Flutter web / mobile
    "web/favicon.png",
    "web/icons/Icon-192.png",
    // Electron
    "resources/icon.png",
    "build/icon.png",
];

/// Monorepo app directory names checked first when scanning `apps/*`.
const PREFERRED_APP_DIRS: &[&str] = &[
    "web",
    "app",
    "site",
    "frontend",
    "client",
    "dashboard",
    "www",
    "storefront",
];

/// Top-level subdirectory fallbacks (outside `apps/*`).
const FALLBACK_SUBDIRS: &[&str] = &["web", "frontend", "client", "packages/web"];

fn mime_for_path(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "svg" => Some("image/svg+xml"),
        "png" => Some("image/png"),
        "ico" => Some("image/x-icon"),
        "webp" => Some("image/webp"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        _ => None,
    }
}

fn encode_favicon_file(path: &Path) -> Option<String> {
    let mime = mime_for_path(path)?;
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_FAVICON_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_FAVICON_BYTES {
        return None;
    }
    let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Some(format!("data:{mime};base64,{encoded}"))
}

/// Extract an `href` from `<link ... rel="...icon..." ... href="...">` in `html`.
fn extract_icon_href_from_html(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let mut cursor = 0;
    while let Some(rel_start) = lower[cursor..].find("<link") {
        let tag_start = cursor + rel_start;
        let rest_lower = &lower[tag_start..];
        let Some(tag_end_rel) = rest_lower.find('>') else {
            break;
        };
        let tag_orig = &html[tag_start..tag_start + tag_end_rel + 1];
        let tag_low = &rest_lower[..tag_end_rel + 1];
        cursor = tag_start + tag_end_rel + 1;

        let Some(rel_val) = extract_attr(tag_orig, tag_low, "rel") else {
            continue;
        };
        let rel_low = rel_val.to_ascii_lowercase();
        let is_icon = rel_low
            .split_whitespace()
            .any(|tok| tok == "icon" || tok == "apple-touch-icon");
        if !is_icon {
            continue;
        }
        if let Some(href) = extract_attr(tag_orig, tag_low, "href") {
            let trimmed = href.trim();
            if !trimmed.is_empty()
                && !trimmed.starts_with("http://")
                && !trimmed.starts_with("https://")
                && !trimmed.starts_with("data:")
                && !trimmed.starts_with("//")
            {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn extract_attr(orig: &str, low: &str, name: &str) -> Option<String> {
    let bytes = low.as_bytes();
    let needle = format!("{name}=");
    let mut search_from = 0;
    while let Some(pos) = low[search_from..].find(&needle) {
        let abs = search_from + pos;
        // Require attribute boundary before `name=`.
        if abs > 0 && !bytes[abs - 1].is_ascii_whitespace() {
            search_from = abs + needle.len();
            continue;
        }
        let val_start = abs + needle.len();
        let rest = orig.get(val_start..)?;
        let mut chars = rest.chars();
        let first = chars.next()?;
        if first == '"' || first == '\'' {
            let after_quote = &rest[first.len_utf8()..];
            let end = after_quote.find(first)?;
            return Some(after_quote[..end].to_string());
        } else {
            let end = rest
                .find(|c: char| c.is_ascii_whitespace() || c == '>' || c == '/')
                .unwrap_or(rest.len());
            return Some(rest[..end].to_string());
        }
    }
    None
}

/// Resolve a relative/root-anchored HTML `href` safely inside `base_dir`
/// (blocking `..` traversal outside `base_dir`).
fn resolve_href_in_dir(base_dir: &Path, href: &str) -> Option<PathBuf> {
    let clean = href.split(['?', '#']).next().unwrap_or(href).trim();
    let rel_str = clean.trim_start_matches('/').trim_start_matches("./");
    if rel_str.is_empty() {
        return None;
    }
    let rel = Path::new(rel_str);
    if rel
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_)))
    {
        return None;
    }
    // Try `public/<href>` first (Vite / Next / CRA root-anchored assets), then `<base>/<href>`.
    for prefix in [base_dir.join("public"), base_dir.to_path_buf(), base_dir.join("static")] {
        let candidate = prefix.join(rel);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn find_in_dir(dir: &Path) -> Option<String> {
    for rel in CANDIDATE_PATHS {
        let path = dir.join(rel);
        if let Some(uri) = encode_favicon_file(&path) {
            return Some(uri);
        }
    }
    for html_rel in ["index.html", "public/index.html", "src/index.html"] {
        let html_path = dir.join(html_rel);
        let Ok(bytes) = fs::read(&html_path) else {
            continue;
        };
        let slice = &bytes[..bytes.len().min(MAX_HTML_SCAN_BYTES)];
        let html = String::from_utf8_lossy(slice);
        if let Some(href) = extract_icon_href_from_html(&html) {
            if let Some(resolved) = resolve_href_in_dir(dir, &href) {
                if let Some(uri) = encode_favicon_file(&resolved) {
                    return Some(uri);
                }
            }
        }
    }
    None
}

fn monorepo_app_dirs(repo_path: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let apps_dir = repo_path.join("apps");
    if let Ok(entries) = fs::read_dir(&apps_dir) {
        let mut preferred = Vec::new();
        let mut others = Vec::new();
        let mut docs = Vec::new();
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if name.starts_with('.') {
                continue;
            }
            if let Some(rank) = PREFERRED_APP_DIRS.iter().position(|&d| d == name) {
                preferred.push((rank, p));
            } else if name.contains("doc") {
                docs.push(p);
            } else {
                others.push(p);
            }
        }
        preferred.sort_by_key(|(rank, _)| *rank);
        others.sort();
        docs.sort();
        dirs.extend(preferred.into_iter().map(|(_, p)| p));
        dirs.extend(others);
        dirs.extend(docs);
    }
    for sub in FALLBACK_SUBDIRS {
        let p = repo_path.join(sub);
        if p.is_dir() && !dirs.contains(&p) {
            dirs.push(p);
        }
    }
    dirs
}

pub fn find_project_favicon(repo_path: &Path) -> Option<String> {
    if !repo_path.is_dir() {
        return None;
    }
    if let Some(uri) = find_in_dir(repo_path) {
        return Some(uri);
    }
    for sub in monorepo_app_dirs(repo_path) {
        if let Some(uri) = find_in_dir(&sub) {
            return Some(uri);
        }
    }
    None
}

pub fn find_project_favicons(repo_paths: &[String]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for raw in repo_paths {
        if raw.is_empty() || out.contains_key(raw) {
            continue;
        }
        if let Some(uri) = find_project_favicon(Path::new(raw)) {
            out.insert(raw.clone(), uri);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    const TINY_PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00];
    const TINY_SVG: &[u8] = b"<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 16 16\"/>";

    #[test]
    fn finds_root_public_favicon_svg_over_ico() {
        let dir = tempdir().unwrap();
        fs::create_dir_all(dir.path().join("public")).unwrap();
        fs::write(dir.path().join("public/favicon.ico"), b"ico").unwrap();
        fs::write(dir.path().join("public/favicon.svg"), TINY_SVG).unwrap();

        let uri = find_project_favicon(dir.path()).expect("should find svg favicon");
        assert!(uri.starts_with("data:image/svg+xml;base64,"), "got {uri}");
    }

    #[test]
    fn finds_nextjs_app_icon_and_tauri_icons() {
        let next_dir = tempdir().unwrap();
        fs::create_dir_all(next_dir.path().join("src/app")).unwrap();
        fs::write(next_dir.path().join("src/app/icon.png"), TINY_PNG).unwrap();
        let next_uri = find_project_favicon(next_dir.path()).expect("should find src/app/icon.png");
        assert!(next_uri.starts_with("data:image/png;base64,"));

        let tauri_dir = tempdir().unwrap();
        fs::create_dir_all(tauri_dir.path().join("src-tauri/icons")).unwrap();
        fs::write(tauri_dir.path().join("src-tauri/icons/32x32.png"), TINY_PNG).unwrap();
        let tauri_uri = find_project_favicon(tauri_dir.path()).expect("should find tauri 32x32 icon");
        assert!(tauri_uri.starts_with("data:image/png;base64,"));
    }

    #[test]
    fn parses_index_html_link_rel_icon_and_blocks_traversal() {
        let dir = tempdir().unwrap();
        fs::create_dir_all(dir.path().join("public/brand")).unwrap();
        fs::write(dir.path().join("public/brand/mark.svg"), TINY_SVG).unwrap();
        fs::write(
            dir.path().join("index.html"),
            r#"<html><head><link rel="icon" type="image/svg+xml" href="/brand/mark.svg"></head></html>"#,
        )
        .unwrap();

        let uri = find_project_favicon(dir.path()).expect("should resolve href from index.html");
        assert!(uri.starts_with("data:image/svg+xml;base64,"));

        // Path traversal outside repo root must be rejected.
        let evil_dir = tempdir().unwrap();
        fs::write(
            evil_dir.path().join("index.html"),
            r#"<link rel="icon" href="../../etc/passwd.png">"#,
        )
        .unwrap();
        assert!(find_project_favicon(evil_dir.path()).is_none());
    }

    #[test]
    fn finds_favicon_in_monorepo_apps_preferring_web_over_docs() {
        let dir = tempdir().unwrap();
        fs::create_dir_all(dir.path().join("apps/docs/public")).unwrap();
        fs::create_dir_all(dir.path().join("apps/web/public")).unwrap();
        fs::write(dir.path().join("apps/docs/public/favicon.ico"), b"docs").unwrap();
        fs::write(dir.path().join("apps/web/public/favicon.svg"), TINY_SVG).unwrap();

        let uri = find_project_favicon(dir.path()).expect("should find apps/web favicon");
        assert!(uri.starts_with("data:image/svg+xml;base64,"));
    }

    #[test]
    fn skips_oversized_or_empty_files() {
        let dir = tempdir().unwrap();
        fs::create_dir_all(dir.path().join("public")).unwrap();
        fs::write(dir.path().join("public/favicon.png"), vec![0u8; 300 * 1024]).unwrap();
        assert!(find_project_favicon(dir.path()).is_none());

        fs::write(dir.path().join("public/favicon.png"), b"").unwrap();
        assert!(find_project_favicon(dir.path()).is_none());
    }
}
