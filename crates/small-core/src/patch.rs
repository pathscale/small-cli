//! Minimal, zero-dependency `apply_patch` engine supporting `*** Begin Patch`
//! (`*** Add File:`, `*** Update File:`, `*** Delete File:`).

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::{Error, Result};

pub fn apply_patch(cwd: &str, patch_text: &str) -> Result<String> {
    let lines: Vec<&str> = patch_text.lines().collect();
    let mut i = 0usize;
    let mut summary = Vec::new();

    while i < lines.len() {
        let line = lines[i].trim_end();
        if line == "*** Begin Patch" || line.is_empty() {
            i += 1;
            continue;
        }
        if line == "*** End Patch" {
            break;
        }
        if let Some(rel) = line.strip_prefix("*** Add File: ") {
            let path = resolve_path(cwd, rel.trim());
            i += 1;
            let mut body = Vec::new();
            while i < lines.len() && !lines[i].starts_with("*** ") {
                let l = lines[i];
                body.push(l.strip_prefix('+').unwrap_or(l));
                i += 1;
            }
            if let Some(parent) = parent_dir(&path) {
                let _ = eko::file::create_dir_all(parent);
            }
            let mut content = body.join("\n");
            if !content.is_empty() {
                content.push('\n');
            }
            eko::file::write(&path, content.as_bytes())
                .map_err(|e| Error::Tool(format!("add {path}: {e}")))?;
            summary.push(format!("A {rel}"));
            continue;
        }
        if let Some(rel) = line.strip_prefix("*** Delete File: ") {
            let path = resolve_path(cwd, rel.trim());
            let _ = eko::file::remove_file(&path);
            summary.push(format!("D {rel}"));
            i += 1;
            continue;
        }
        if let Some(rel) = line.strip_prefix("*** Update File: ") {
            let path = resolve_path(cwd, rel.trim());
            i += 1;
            let mut move_to: Option<String> = None;
            if i < lines.len() {
                if let Some(dest) = lines[i].strip_prefix("*** Move to: ") {
                    move_to = Some(resolve_path(cwd, dest.trim()));
                    i += 1;
                }
            }
            let mut hunks: Vec<(Vec<String>, Vec<String>)> = Vec::new();
            while i < lines.len() && !lines[i].starts_with("*** ") {
                if lines[i].starts_with("@@") {
                    i += 1;
                    let mut old_block = Vec::new();
                    let mut new_block = Vec::new();
                    while i < lines.len()
                        && !lines[i].starts_with("@@")
                        && !lines[i].starts_with("*** ")
                    {
                        let l = lines[i];
                        if let Some(rest) = l.strip_prefix('-') {
                            old_block.push(rest.to_string());
                        } else if let Some(rest) = l.strip_prefix('+') {
                            new_block.push(rest.to_string());
                        } else if let Some(rest) = l.strip_prefix(' ') {
                            old_block.push(rest.to_string());
                            new_block.push(rest.to_string());
                        } else if l == "\\ No newline at end of file" {
                            // ignore
                        } else {
                            old_block.push(l.to_string());
                            new_block.push(l.to_string());
                        }
                        i += 1;
                    }
                    hunks.push((old_block, new_block));
                } else {
                    i += 1;
                }
            }

            let raw = eko::file::read_to_string(&path)
                .map_err(|e| Error::Tool(format!("read {path}: {e}")))?;
            let trailing_nl = raw.ends_with('\n');
            let mut file_lines: Vec<String> = raw.lines().map(String::from).collect();

            for (old_block, new_block) in hunks {
                if old_block.is_empty() {
                    file_lines.extend(new_block);
                    continue;
                }
                let pos = find_subslice(&file_lines, &old_block).ok_or_else(|| {
                    Error::Tool(format!(
                        "hunk target not found in {rel} (first line: {:?})",
                        old_block.first()
                    ))
                })?;
                file_lines.splice(pos..pos + old_block.len(), new_block);
            }

            let mut updated = file_lines.join("\n");
            if trailing_nl && !updated.is_empty() {
                updated.push('\n');
            }
            let target_path = move_to.as_deref().unwrap_or(&path);
            if let Some(parent) = parent_dir(target_path) {
                let _ = eko::file::create_dir_all(parent);
            }
            eko::file::write(target_path, updated.as_bytes())
                .map_err(|e| Error::Tool(format!("write {target_path}: {e}")))?;
            if move_to.is_some() && target_path != path {
                let _ = eko::file::remove_file(&path);
            }
            summary.push(format!("M {rel}"));
            continue;
        }
        i += 1;
    }

    if summary.is_empty() {
        return Err(Error::Tool("empty or malformed patch".to_string()));
    }
    Ok(summary.join("\n"))
}

fn find_subslice(haystack: &[String], needle: &[String]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    for i in 0..=(haystack.len() - needle.len()) {
        if haystack[i..i + needle.len()] == *needle {
            return Some(i);
        }
    }
    None
}

pub fn resolve_path(cwd: &str, p: &str) -> String {
    if p.starts_with('/') {
        p.to_string()
    } else {
        format!("{}/{}", cwd.trim_end_matches('/'), p)
    }
}

fn parent_dir(path: &str) -> Option<&str> {
    let idx = path.rfind('/')?;
    if idx == 0 {
        None
    } else {
        Some(&path[..idx])
    }
}
