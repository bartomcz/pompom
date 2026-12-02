use super::{Message, Role};
use crate::sessions::Provider;
use chrono::Utc;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    os::unix::fs::MetadataExt,
    path::Path,
};

const READ_LIMIT: u64 = 4 * 1024 * 1024;

pub fn text(content: &Value) -> String {
    match content {
        Value::String(value) => value.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter(|part| part["type"] == "text")
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

pub fn pi_id(path: &Path) -> Result<String, String> {
    let file = File::open(path).map_err(|error| error.to_string())?;
    let mut line = String::new();
    BufReader::new(file.take(32_768))
        .read_line(&mut line)
        .map_err(|error| error.to_string())?;
    let header: Value = serde_json::from_str(&line).map_err(|_| "Invalid Pi session header")?;
    if header["type"] != "session" {
        return Err("Not a Pi session file".into());
    }
    let id = header["id"].as_str().ok_or("Pi session has no ID")?;
    if id.is_empty() || id.len() > 512 {
        return Err("Invalid Pi session ID".into());
    }
    Ok(id.into())
}

pub fn import(
    provider: &Provider,
    path: &Path,
    session_id: &str,
) -> Result<(Vec<Message>, bool), String> {
    let mut file =
        File::open(path).map_err(|error| format!("Cannot open session transcript: {error}"))?;
    let metadata = file.metadata().map_err(|error| error.to_string())?;
    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o022 != 0
    {
        return Err(
            "Transcript must be a regular file owned by you and not writable by other users."
                .into(),
        );
    }
    if metadata.len() == 0 {
        return Err("No persisted conversation yet. Finish a turn in the terminal first.".into());
    }
    if *provider == Provider::Pi && pi_id(path)? != session_id {
        return Err("Pi transcript ID does not match the selected session.".into());
    }
    let offset = metadata.len().saturating_sub(READ_LIMIT);
    file.seek(SeekFrom::Start(offset))
        .map_err(|error| error.to_string())?;
    let mut bytes = vec![];
    file.take(READ_LIMIT)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    let start = if offset > 0 {
        bytes
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(bytes.len(), |index| index + 1)
    } else {
        0
    };
    let mut truncated = offset > 0;
    let mut entries = vec![];
    for line in bytes[start..]
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        match serde_json::from_slice::<Value>(line) {
            Ok(entry) => entries.push(entry),
            Err(_) => truncated = true,
        }
    }
    let (id_field, parent_field) = if *provider == Provider::Pi {
        ("id", "parentId")
    } else {
        ("uuid", "parentUuid")
    };
    let indexed: HashMap<_, _> = entries
        .iter()
        .filter_map(|entry| entry[id_field].as_str().map(|id| (id, entry)))
        .collect();
    let mut branch = vec![];
    let mut visited = HashSet::new();
    let mut current = entries
        .iter()
        .rev()
        .find(|entry| entry[id_field].is_string() && entry["isSidechain"] != true);
    if current.is_some() {
        while let Some(entry) = current {
            let id = entry[id_field].as_str().unwrap_or_default();
            if !visited.insert(id) {
                return Err("Session transcript contains a parent cycle.".into());
            }
            branch.push(entry);
            let parent = entry[parent_field].as_str();
            current = parent.and_then(|id| indexed.get(id).copied());
            if parent.is_some() && current.is_none() {
                truncated = true;
            }
        }
        branch.reverse();
    } else {
        branch.extend(entries.iter());
    }
    let mut messages = vec![];
    let mut matched_claude_id = false;
    for entry in branch {
        if *provider == Provider::Claude {
            if entry["sessionId"]
                .as_str()
                .is_some_and(|id| id != session_id)
            {
                continue;
            }
            matched_claude_id |= entry["sessionId"] == session_id;
            if entry["isSidechain"] == true || entry["isMeta"] == true {
                continue;
            }
        }
        let message = &entry["message"];
        let role = match message["role"].as_str() {
            Some("user") => Role::User,
            Some("assistant") => Role::Assistant,
            _ => continue,
        };
        let body = text(&message["content"]);
        if body.trim().is_empty() {
            continue;
        }
        let limited = super::limited_text(&body);
        truncated |= limited != body;
        messages.push(Message {
            id: entry[id_field]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            role,
            text: limited,
            created_at: entry["timestamp"]
                .as_str()
                .and_then(|value| value.parse().ok())
                .unwrap_or_else(Utc::now),
        });
    }
    if *provider == Provider::Claude && !matched_claude_id && offset == 0 {
        return Err("Claude transcript ID does not match the selected session.".into());
    }
    if messages.len() > 200 {
        messages.drain(..messages.len() - 200);
        truncated = true;
    }
    Ok((messages, truncated))
}
