use crate::history::Agent;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, fs::File, io::Read, path::PathBuf};

const MAX_FILE: u64 = 4 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub agent: Agent,
    pub arguments: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Snapshot {
    pub name: String,
    pub agent: Agent,
    pub args: Vec<String>,
}

impl Profile {
    pub fn snapshot(&self) -> Result<Snapshot, String> {
        if self.name.trim().is_empty() || self.name.len() > 80 {
            return Err("Profile name must contain 1–80 bytes".into());
        }
        if self.arguments.len() > 8192 {
            return Err("Profile arguments exceed 8 KiB".into());
        }
        let args = shell_words::split(&self.arguments).map_err(|e| e.to_string())?;
        validate_args(self.agent, &args)?;
        Ok(Snapshot {
            name: self.name.trim().into(),
            agent: self.agent,
            args,
        })
    }
}

// Only known interactive options: unknown options could consume a resume flag or send a prompt.
pub fn validate_args(agent: Agent, args: &[String]) -> Result<(), String> {
    if args.len() > 128 || args.iter().map(String::len).sum::<usize>() > 8192 {
        return Err("Too many profile arguments (128 arguments / 8 KiB maximum)".into());
    }
    if args.iter().any(|arg| arg.contains('\0')) {
        return Err("Arguments cannot contain NUL characters".into());
    }
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        let (flag, inline) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(f, v)| (f, Some(v)));
        let arity = match agent {
            Agent::Claude => match flag {
                "--model" | "--effort" | "--permission-mode" | "--agent" | "--agents"
                | "--append-system-prompt" | "--system-prompt" | "--settings"
                | "--setting-sources" | "--name" | "-n" | "--debug-file"
                | "--autocompact" | "--system-prompt-snapshot" | "--plugin-dir"
                | "--plugin-url" | "--fallback-model" => Some(1),
                "--add-dir" | "--allowedTools" | "--allowed-tools" | "--disallowedTools"
                | "--disallowed-tools" | "--tools" | "--mcp-config" | "--betas" => Some(2),
                "--allow-dangerously-skip-permissions" | "--dangerously-skip-permissions"
                | "--strict-mcp-config" | "--disable-slash-commands" | "--verbose"
                | "--chrome" | "--no-chrome" | "--ide" | "--bare" | "--brief"
                | "--restricted" | "--safe-mode" | "--ax-screen-reader"
                | "--exclude-dynamic-system-prompt-sections" => Some(0),
                _ => None,
            },
            Agent::Pi => match flag {
                "--provider" | "--model" | "--api-key" | "--system-prompt"
                | "--append-system-prompt" | "--name" | "-n" | "--models" | "--tools"
                | "-t" | "--exclude-tools" | "-xt" | "--thinking" | "--extension" | "-e"
                | "--skill" | "--prompt-template" | "--theme" | "--use-theme"
                | "--tui-mode" => Some(1),
                "--no-tools" | "-nt" | "--no-builtin-tools" | "-nbt" | "--no-extensions"
                | "-ne" | "--no-mcp" | "--no-skills" | "-ns" | "--no-prompt-templates"
                | "-np" | "--no-themes" | "--no-context-files" | "-nc" | "--verbose"
                | "--approve" | "-a" | "--no-approve" | "-na" | "--offline" => Some(0),
                _ => None,
            },
        }.ok_or_else(|| format!("{flag} is not supported in profiles. Session, storage, non-interactive options, commands, and initial prompts are not allowed."))?;
        // Pi's parser expects separate values, not --option=value.
        if inline.is_some() && (arity != 1 || agent == Agent::Pi) {
            return Err(format!("Use {flag} with separate arguments, without '='"));
        }
        index += 1;
        if arity > 0 && inline.is_none() {
            if index >= args.len() || args[index].starts_with('-') {
                return Err(format!(
                    "{flag} requires a value (quote values containing spaces)"
                ));
            }
            index += 1;
        }
        if arity == 2 {
            while index < args.len() && !args[index].starts_with('-') {
                index += 1;
            }
        }
    }
    Ok(())
}

#[derive(Deserialize, Serialize)]
struct Document {
    profiles: Vec<Profile>,
    #[serde(default)]
    sessions: HashMap<String, Snapshot>,
}

impl Default for Document {
    fn default() -> Self {
        Self {
            profiles: [Agent::Claude, Agent::Pi]
                .into_iter()
                .map(|agent| Profile {
                    id: format!("{}-default", agent.command()),
                    name: if agent == Agent::Claude {
                        "Claude Code"
                    } else {
                        "Pi"
                    }
                    .into(),
                    agent,
                    arguments: String::new(),
                })
                .collect(),
            sessions: HashMap::new(),
        }
    }
}

pub struct Store {
    path: PathBuf,
}

impl Store {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn migrate_from(&self, legacy_path: PathBuf) -> Result<(), String> {
        let legacy = Self::new(legacy_path);
        if self.path.try_exists().map_err(|e| e.to_string())?
            || !legacy.path.try_exists().map_err(|e| e.to_string())?
        {
            return Ok(());
        }
        let _lock = self.write_lock()?;
        let _legacy_lock = legacy.write_lock()?;
        if self.path.try_exists().map_err(|e| e.to_string())?
            || !legacy.path.try_exists().map_err(|e| e.to_string())?
        {
            return Ok(());
        }
        let document = legacy.load()?;
        self.temporary_file(&document)?
            .persist_noclobber(&self.path)
            .map_err(|e| e.to_string())?;
        std::fs::remove_file(&legacy.path).map_err(|e| e.to_string())?;
        // Keep the legacy lock file: removing it could split locks held by older app copies.
        Ok(())
    }

    fn load(&self) -> Result<Document, String> {
        let file = match File::open(&self.path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Document::default()),
            Err(e) => return Err(format!("{}: {e}", self.path.display())),
        };
        if file.metadata().map_err(|e| e.to_string())?.len() > MAX_FILE {
            return Err("profiles.json exceeds 4 MiB; file left unchanged".into());
        }
        serde_json::from_reader(file.take(MAX_FILE + 1))
            .map_err(|e| format!("{}: {e}; file left unchanged", self.path.display()))
    }

    fn write_lock(&self) -> Result<File, String> {
        let parent = self
            .path
            .parent()
            .ok_or("Missing profile storage directory")?;
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.path.with_extension("lock"))
            .map_err(|e| e.to_string())?;
        file.lock().map_err(|e| e.to_string())?;
        Ok(file)
    }

    fn temporary_file(&self, document: &Document) -> Result<tempfile::NamedTempFile, String> {
        let bytes = serde_json::to_vec_pretty(document).map_err(|e| e.to_string())?;
        if bytes.len() as u64 > MAX_FILE {
            return Err("profiles.json would exceed 4 MiB; file left unchanged".into());
        }
        let parent = self
            .path
            .parent()
            .ok_or("Missing profile storage directory")?;
        let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
        use std::io::Write;
        file.write_all(&bytes).map_err(|e| e.to_string())?;
        file.as_file().sync_all().map_err(|e| e.to_string())?;
        Ok(file)
    }

    fn save(&self, document: &Document) -> Result<(), String> {
        self.temporary_file(document)?
            .persist(&self.path)
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn profiles(&self) -> Result<Vec<Profile>, String> {
        Ok(self.load()?.profiles)
    }

    pub fn upsert(&self, mut profile: Profile) -> Result<Vec<Profile>, String> {
        profile.snapshot()?;
        profile.name = profile.name.trim().into();
        if profile.id.is_empty()
            || profile.id.len() > 128
            || !profile
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err("Invalid profile ID".into());
        }
        let _lock = self.write_lock()?;
        let mut document = self.load()?;
        if document
            .profiles
            .iter()
            .any(|p| p.id != profile.id && p.name.eq_ignore_ascii_case(&profile.name))
        {
            return Err("A profile with this name already exists".into());
        }
        if let Some(existing) = document.profiles.iter_mut().find(|p| p.id == profile.id) {
            *existing = profile;
        } else {
            if document.profiles.len() >= 128 {
                return Err("128 profiles maximum".into());
            }
            document.profiles.push(profile);
        }
        self.save(&document)?;
        Ok(document.profiles)
    }

    pub fn delete(&self, id: &str) -> Result<Vec<Profile>, String> {
        let _lock = self.write_lock()?;
        let mut document = self.load()?;
        document.profiles.retain(|p| p.id != id);
        self.save(&document)?;
        Ok(document.profiles)
    }

    pub fn selected(&self, id: &str) -> Result<Snapshot, String> {
        self.load()?
            .profiles
            .iter()
            .find(|p| p.id == id)
            .ok_or("Profile no longer exists; select another profile")?
            .snapshot()
    }

    pub fn session(&self, agent: Agent, id: &str) -> Result<Option<Snapshot>, String> {
        Ok(self
            .load()?
            .sessions
            .get(&format!("{}:{id}", agent.command()))
            .cloned())
    }

    pub fn remember(&self, id: &str, snapshot: &Snapshot) -> Result<(), String> {
        if id.is_empty() || id.len() > 256 {
            return Err("Invalid session ID for profile snapshot".into());
        }
        let _lock = self.write_lock()?;
        let mut document = self.load()?;
        let key = format!("{}:{id}", snapshot.agent.command());
        if let std::collections::hash_map::Entry::Vacant(entry) = document.sessions.entry(key) {
            entry.insert(snapshot.clone());
            self.save(&document)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(agent: Agent, arguments: &str) -> Profile {
        Profile {
            id: "test".into(),
            name: "Test".into(),
            agent,
            arguments: arguments.into(),
        }
    }

    #[test]
    fn parses_quoted_arguments_without_shell_expansion() {
        let snapshot = profile(
            Agent::Claude,
            r#"--model opus --append-system-prompt 'Use $HOME; $(touch nope)' --tools """#,
        )
        .snapshot()
        .unwrap();
        assert_eq!(
            snapshot.args,
            [
                "--model",
                "opus",
                "--append-system-prompt",
                "Use $HOME; $(touch nope)",
                "--tools",
                ""
            ]
        );
        assert!(profile(Agent::Pi, "--model 'unterminated")
            .snapshot()
            .is_err());
        assert!(profile(Agent::Pi, "--model").snapshot().is_err());
        assert!(profile(Agent::Pi, "--model --print").snapshot().is_err());
    }

    #[test]
    fn rejects_session_modes_prompts_and_flag_alias_bypasses() {
        for agent in [Agent::Claude, Agent::Pi] {
            for args in [
                "--resume id",
                "-r id",
                "-rid",
                "--continue",
                "-c",
                "--session-id id",
                "--print",
                "-p",
                "-phello",
                "--print=true",
                "--mode rpc",
                "--session-dir /tmp",
                "--agent-dir /tmp",
                "--no-session",
                "--worktree",
                "--bg",
                "--cloud",
                "--help",
                "--version",
                "-- hello",
                "auth",
                "'initial prompt'",
                "--model opus prompt",
            ] {
                assert!(
                    profile(agent, args).snapshot().is_err(),
                    "{agent:?}: {args}"
                );
            }
        }
        for flag in ["--fallback-model", "--plugin-dir", "--plugin-url"] {
            assert!(
                profile(Agent::Claude, &format!("{flag} value 'initial prompt'"))
                    .snapshot()
                    .is_err()
            );
        }
        assert!(profile(Agent::Pi, "--model=opus").snapshot().is_err());
        assert!(
            profile(Agent::Pi, "--thinking high --no-tools --model opus")
                .snapshot()
                .is_ok()
        );
        assert!(profile(
            Agent::Claude,
            "--model=opus --permission-mode plan --allowedTools Read Grep --verbose"
        )
        .snapshot()
        .is_ok());
    }

    #[test]
    fn snapshots_survive_restart_profile_edits_and_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/profiles.json");
        let store = Store::new(path.clone());
        assert_eq!(store.profiles().unwrap().len(), 2);
        store.upsert(profile(Agent::Pi, "--thinking high")).unwrap();
        let original = store.selected("test").unwrap();
        store.remember("session", &original).unwrap();
        store.upsert(profile(Agent::Pi, "--thinking low")).unwrap();
        store
            .remember("session", &store.selected("test").unwrap())
            .unwrap();
        store.delete("test").unwrap();
        let reopened = Store::new(path);
        assert_eq!(
            reopened
                .session(Agent::Pi, "session")
                .unwrap()
                .unwrap()
                .args,
            original.args
        );
        assert!(reopened
            .session(Agent::Claude, "session")
            .unwrap()
            .is_none());
        assert!(reopened.session(Agent::Pi, "external").unwrap().is_none());
        assert!(reopened.selected("test").is_err());
    }

    #[test]
    fn independent_writers_do_not_lose_each_others_snapshots() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("profiles.json");
        let threads: Vec<_> = (0..8)
            .map(|i| {
                let path = path.clone();
                std::thread::spawn(move || {
                    let snapshot = profile(Agent::Pi, "--thinking high").snapshot().unwrap();
                    Store::new(path)
                        .remember(&format!("session-{i}"), &snapshot)
                        .unwrap();
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        let store = Store::new(path.clone());
        for i in 0..8 {
            assert!(store
                .session(Agent::Pi, &format!("session-{i}"))
                .unwrap()
                .is_some());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn migration_moves_profiles_and_snapshots_once() {
        let dir = tempfile::tempdir().unwrap();
        let legacy_path = dir.path().join("app-data/profiles.json");
        let legacy = Store::new(legacy_path.clone());
        legacy
            .upsert(profile(Agent::Pi, "--thinking high"))
            .unwrap();
        legacy
            .remember("session", &legacy.selected("test").unwrap())
            .unwrap();
        let path = dir.path().join("home/.pompom/profiles.json");
        let store = Store::new(path.clone());
        store.migrate_from(legacy_path.clone()).unwrap();
        assert!(!legacy_path.exists());
        assert!(path.exists());
        assert_eq!(store.selected("test").unwrap().args, ["--thinking", "high"]);
        assert_eq!(
            store.session(Agent::Pi, "session").unwrap().unwrap().args,
            ["--thinking", "high"]
        );
        store.upsert(profile(Agent::Pi, "--thinking low")).unwrap();
        store.migrate_from(legacy_path).unwrap();
        assert_eq!(store.selected("test").unwrap().args, ["--thinking", "low"]);
    }

    #[test]
    fn migration_never_overwrites_an_existing_destination_or_deletes_its_source() {
        let dir = tempfile::tempdir().unwrap();
        let legacy_path = dir.path().join("legacy.json");
        let path = dir.path().join("profiles.json");
        std::fs::write(&legacy_path, "{legacy data").unwrap();
        std::fs::write(&path, "existing destination").unwrap();
        Store::new(path.clone())
            .migrate_from(legacy_path.clone())
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            "existing destination"
        );
        assert_eq!(
            std::fs::read_to_string(legacy_path).unwrap(),
            "{legacy data"
        );
    }

    #[test]
    fn missing_corrupt_and_failed_migrations_leave_data_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let legacy_path = dir.path().join("legacy.json");
        let path = dir.path().join("new/profiles.json");
        let store = Store::new(path.clone());
        store.migrate_from(legacy_path.clone()).unwrap();
        assert!(!path.parent().unwrap().exists());
        std::fs::write(&legacy_path, "{broken").unwrap();
        assert!(store.migrate_from(legacy_path.clone()).is_err());
        assert!(!path.exists());
        assert_eq!(std::fs::read_to_string(&legacy_path).unwrap(), "{broken");
        std::fs::write(&legacy_path, "{\"profiles\":[],\"sessions\":{}}").unwrap();
        let blocked_parent = dir.path().join("not-a-directory");
        std::fs::write(&blocked_parent, "keep").unwrap();
        assert!(Store::new(blocked_parent.join("profiles.json"))
            .migrate_from(legacy_path.clone())
            .is_err());
        assert_eq!(
            std::fs::read_to_string(&legacy_path).unwrap(),
            "{\"profiles\":[],\"sessions\":{}}"
        );
        assert_eq!(std::fs::read_to_string(blocked_parent).unwrap(), "keep");
    }

    #[test]
    fn bounds_arguments_and_refuses_oversized_storage() {
        assert!(profile(Agent::Pi, "--model 'bad\0value'")
            .snapshot()
            .is_err());
        assert!(profile(Agent::Pi, &"x".repeat(8193)).snapshot().is_err());
        assert!(validate_args(Agent::Pi, &vec!["--offline".into(); 129]).is_err());
        let mut unnamed = profile(Agent::Pi, "");
        unnamed.name = " ".into();
        assert!(unnamed.snapshot().is_err());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("profiles.json");
        File::create(&path).unwrap().set_len(MAX_FILE + 1).unwrap();
        let store = Store::new(path.clone());
        assert!(store.profiles().is_err());
        assert!(store.upsert(profile(Agent::Pi, "")).is_err());
        assert_eq!(std::fs::metadata(path).unwrap().len(), MAX_FILE + 1);
    }

    #[test]
    fn invalid_changes_and_corrupt_files_are_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("profiles.json");
        let store = Store::new(path.clone());
        store.upsert(profile(Agent::Pi, "")).unwrap();
        let before = std::fs::read(&path).unwrap();
        assert!(store.upsert(profile(Agent::Pi, "--print")).is_err());
        let mut duplicate = profile(Agent::Pi, "");
        duplicate.id = "another".into();
        assert!(store.upsert(duplicate).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        std::fs::write(&path, "{broken").unwrap();
        assert!(store.upsert(profile(Agent::Pi, "")).is_err());
        assert!(store.delete("test").is_err());
        assert_eq!(std::fs::read_to_string(path).unwrap(), "{broken");
    }
}
