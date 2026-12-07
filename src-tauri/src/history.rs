use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Agent {
    Claude,
    Pi,
}

impl Agent {
    pub fn command(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Pi => "pi",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Chat {
    pub key: String,
    pub agent: Agent,
    pub session_id: String,
    pub path: PathBuf,
    pub project: PathBuf,
    pub title: String,
    pub modified: u64,
}

#[derive(Default)]
pub struct History {
    cache: HashMap<PathBuf, (SystemTime, u64, Chat)>,
}

#[derive(Serialize)]
pub struct Catalog {
    pub chats: Vec<Chat>,
    pub warnings: Vec<String>,
}

pub fn home() -> Result<PathBuf, String> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| "Cannot locate your home directory".into())
}

pub fn session_roots(warnings: &mut Vec<String>) -> Result<Vec<(Agent, PathBuf)>, String> {
    let home = home()?;
    let claude = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".claude"));
    let pi = std::env::var_os("PI_CODING_AGENT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".pi/agent"));
    let pi_sessions = std::env::var_os("PI_CODING_AGENT_SESSION_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            let settings_path = pi.join("settings.json");
            let file = match File::open(&settings_path) {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
                Err(error) => {
                    warnings.push(format!("{}: {error}", settings_path.display()));
                    return None;
                }
            };
            let settings: Value =
                match serde_json::from_reader(std::io::Read::take(file, 1024 * 1024)) {
                    Ok(settings) => settings,
                    Err(error) => {
                        warnings.push(format!("{}: {error}", settings_path.display()));
                        return None;
                    }
                };
            if settings.get("sessionDir").is_some_and(|s| !s.is_string()) {
                warnings.push(format!(
                    "{}: sessionDir must be a string",
                    settings_path.display()
                ));
            }
            settings["sessionDir"].as_str().map(|s| {
                s.strip_prefix("~/")
                    .map(|s| home.join(s))
                    .unwrap_or_else(|| PathBuf::from(s))
            })
        })
        .unwrap_or_else(|| pi.join("sessions"));
    Ok(vec![
        (Agent::Claude, claude.join("projects")),
        (Agent::Pi, pi_sessions),
    ])
}

impl History {
    pub fn scan(&mut self, roots: &[(Agent, PathBuf)]) -> Catalog {
        let mut chats = Vec::new();
        let mut warnings = Vec::new();
        let mut seen = HashSet::new();
        for (agent, root) in roots {
            if !root.is_absolute() {
                warnings.push(format!(
                    "Session location must be absolute: {}",
                    root.display()
                ));
                continue;
            }
            // Default roots have project subdirectories; custom Pi roots can contain JSONL directly.
            let mut files = entries(root, &mut warnings);
            let dirs: Vec<_> = files.iter().filter(|p| p.is_dir()).cloned().collect();
            for dir in dirs {
                files.extend(entries(&dir, &mut warnings));
            }
            for path in files {
                if path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
                    continue;
                }
                let result: Result<Option<Chat>, String> = (|| {
                    let meta = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
                    if !meta.is_file() || meta.file_type().is_symlink() {
                        return Ok(None);
                    }
                    seen.insert(path.clone());
                    let modified = meta.modified().map_err(|e| e.to_string())?;
                    if let Some((time, size, chat)) = self.cache.get(&path) {
                        if *time == modified && *size == meta.len() {
                            return Ok(Some(chat.clone()));
                        }
                    }
                    let chat = parse_file(*agent, &path, modified)?;
                    self.cache
                        .insert(path.clone(), (modified, meta.len(), chat.clone()));
                    Ok(Some(chat))
                })();
                match result {
                    Ok(Some(chat)) => chats.push(chat),
                    Ok(None) => (),
                    Err(error) => warnings.push(format!("{}: {error}", path.display())),
                }
            }
        }
        self.cache.retain(|path, _| seen.contains(path));
        chats.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| a.key.cmp(&b.key)));
        chats.dedup_by(|a, b| a.key == b.key);
        Catalog { chats, warnings }
    }
}

fn entries(root: &Path, warnings: &mut Vec<String>) -> Vec<PathBuf> {
    match fs::read_dir(root) {
        Ok(entries) => entries
            .filter_map(|entry| match entry {
                Ok(entry) => Some(entry.path()),
                Err(error) => {
                    warnings.push(format!("{}: {error}", root.display()));
                    None
                }
            })
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => {
            warnings.push(format!("{}: {error}", root.display()));
            Vec::new()
        }
    }
}

// Bound memory even when a tool result or image occupies a multi-megabyte JSONL record.
fn record(reader: &mut impl BufRead, out: &mut Vec<u8>) -> std::io::Result<bool> {
    const LIMIT: usize = 2 * 1024 * 1024;
    out.clear();
    let mut oversized = false;
    loop {
        let bytes = reader.fill_buf()?;
        if bytes.is_empty() {
            return Ok(!out.is_empty() || oversized);
        }
        let count = bytes
            .iter()
            .position(|b| *b == b'\n')
            .map(|i| i + 1)
            .unwrap_or(bytes.len());
        let done = bytes[count - 1] == b'\n';
        if !oversized && out.len() + count <= LIMIT {
            out.extend_from_slice(&bytes[..count]);
        } else {
            oversized = true;
            out.clear();
        }
        reader.consume(count);
        if done {
            return Ok(true);
        }
    }
}

pub fn title(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .take(100)
        .collect()
}

fn content(value: &Value) -> String {
    if let Some(text) = value.as_str() {
        return title(text);
    }
    value
        .as_array()
        .map(|blocks| {
            title(
                &blocks
                    .iter()
                    .filter(|b| b["type"] == "text")
                    .filter_map(|b| b["text"].as_str())
                    .collect::<Vec<_>>()
                    .join(" "),
            )
        })
        .unwrap_or_default()
}

pub fn parse_file(agent: Agent, path: &Path, modified: SystemTime) -> Result<Chat, String> {
    let mut reader = BufReader::new(File::open(path).map_err(|e| e.to_string())?);
    let mut bytes = Vec::new();
    let mut project = None;
    let mut id = None;
    let mut name = String::new();
    let mut first = String::new();
    while record(&mut reader, &mut bytes).map_err(|e| e.to_string())? {
        let Ok(entry) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        let kind = entry["type"].as_str().unwrap_or_default();
        match agent {
            Agent::Pi => {
                if kind == "session" {
                    project = entry["cwd"].as_str().map(PathBuf::from);
                    id = entry["id"].as_str().map(str::to_owned);
                }
                if kind == "session_info" {
                    if let Some(text) = entry["name"].as_str() {
                        name = title(text);
                    }
                }
                if first.is_empty() && kind == "message" && entry["message"]["role"] == "user" {
                    first = content(&entry["message"]["content"]);
                }
            }
            Agent::Claude => {
                if project.is_none() {
                    project = entry["cwd"].as_str().map(PathBuf::from);
                }
                if id.is_none() {
                    id = entry["sessionId"].as_str().map(str::to_owned);
                }
                if kind == "custom-title" {
                    if let Some(text) = entry["customTitle"].as_str() {
                        name = title(text);
                    }
                }
                if first.is_empty() && kind == "user" && entry["isMeta"] != true {
                    let text = content(&entry["message"]["content"]);
                    if !text.starts_with("<local-command")
                        && !text.starts_with("<command-name>")
                        && !text.starts_with("<system-reminder>")
                    {
                        first = text;
                    }
                }
            }
        }
    }
    let project = project
        .filter(|p| p.is_absolute())
        .ok_or("Missing absolute project path")?;
    let session_id = id
        .filter(|id| !id.is_empty() && id.len() <= 128 && !id.chars().any(char::is_control))
        .ok_or("Missing session ID")?;
    if agent == Agent::Claude && uuid::Uuid::parse_str(&session_id).is_err() {
        return Err("Invalid Claude session ID".into());
    }
    let path = fs::canonicalize(path).map_err(|e| e.to_string())?;
    let key = format!("{}:{}", agent.command(), path.display());
    let title = if !name.is_empty() {
        name
    } else if !first.is_empty() {
        first
    } else {
        format!(
            "{} · {}",
            agent.command(),
            session_id.chars().take(8).collect::<String>()
        )
    };
    Ok(Chat {
        key,
        agent,
        session_id,
        path,
        project,
        title,
        modified: modified
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};

    #[test]
    fn pi_title_and_project_survive_partial_tail() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        fs::write(&path, concat!(
            "{\"type\":\"session\",\"id\":\"test-session\",\"cwd\":\"/project with spaces\"}\n",
            "{\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"first\\nmessage\"}]}}\n",
            "{\"type\":\"session_info\",\"name\":\"renamed chat\"}\n{\"type\":"
        )).unwrap();
        let chat = parse_file(Agent::Pi, &path, UNIX_EPOCH).unwrap();
        assert_eq!(chat.title, "renamed chat");
        assert_eq!(chat.project, PathBuf::from("/project with spaces"));
        assert_eq!(chat.session_id, "test-session");
    }

    #[test]
    fn claude_skips_metadata_prompts_and_uses_first_real_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat.jsonl");
        let mut file = File::create(&path).unwrap();
        for entry in [
            serde_json::json!({"type":"user","sessionId":"34b533ce-213a-4f2c-94cf-bbfc4163c974","cwd":"/missing/project","isMeta":true,"message":{"content":"internal"}}),
            serde_json::json!({"type":"user","message":{"content":"<command-name>/help</command-name>"}}),
            serde_json::json!({"type":"user","message":{"content":"Fix  the\n bug <script>"}}),
        ] {
            writeln!(file, "{entry}").unwrap();
        }
        let chat = parse_file(Agent::Claude, &path, UNIX_EPOCH).unwrap();
        assert_eq!(chat.title, "Fix the bug <script>");
        assert!(!chat.project.exists());
    }

    #[test]
    fn oversized_record_does_not_hide_following_metadata() {
        let mut input = vec![b'x'; 3 * 1024 * 1024];
        input.extend_from_slice(b"\n{\"type\":\"session_info\"}\n");
        let mut reader = BufReader::new(Cursor::new(input));
        let mut out = Vec::new();
        assert!(record(&mut reader, &mut out).unwrap());
        assert!(out.is_empty());
        assert!(record(&mut reader, &mut out).unwrap());
        assert_eq!(
            serde_json::from_slice::<Value>(&out).unwrap()["type"],
            "session_info"
        );
    }

    #[test]
    fn scan_removes_deleted_chats_and_rejects_bad_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("one.jsonl");
        fs::write(
            &path,
            "{\"type\":\"session\",\"id\":\"one\",\"cwd\":\"/project\"}\n",
        )
        .unwrap();
        let roots = vec![(Agent::Pi, dir.path().to_owned())];
        let mut history = History::default();
        assert_eq!(history.scan(&roots).chats.len(), 1);
        fs::remove_file(path).unwrap();
        fs::write(dir.path().join("bad.jsonl"), "not JSON\n").unwrap();
        let result = history.scan(&roots);
        assert!(result.chats.is_empty());
        assert_eq!(result.warnings.len(), 1);
    }
}
