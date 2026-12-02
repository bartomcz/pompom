use super::*;
use std::{
    io::Read,
    os::unix::fs::PermissionsExt,
    process::{Child, Stdio},
};

struct Fixture {
    home: PathBuf,
    project: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let home = std::env::temp_dir().join(format!("pompom-chats-{}", Uuid::new_v4()));
        let project = home.join("project ' with  spaces");
        fs::create_dir_all(&project).unwrap();
        Self { home, project }
    }
    fn service(&self) -> Arc<Chats> {
        let executable = self.home.join("fake-agent");
        let projects = self.home.join(".claude/projects/test");
        let script = format!(
            r#"#!/usr/bin/python3
import json, pathlib, sys, uuid
args=sys.argv[1:]
prompt=sys.stdin.read()
if prompt == 'SLEEP':
 import time
 time.sleep(30)
if '--session' in args:
 path=pathlib.Path(args[args.index('--session')+1])
 provider='pi'
 sid=json.loads(path.read_text().splitlines()[0])['id'] if path.exists() else str(uuid.uuid4())
else:
 provider='claude'
 key='--resume' if '--resume' in args else '--session-id'
 sid=args[args.index(key)+1]
 path=pathlib.Path({projects}) / (sid+'.jsonl')
 if key=='--resume' and not path.exists():
  print('No such session',file=sys.stderr);sys.exit(7)
 if key=='--session-id' and path.exists():
  print('Session already exists',file=sys.stderr);sys.exit(8)
path.parent.mkdir(parents=True,exist_ok=True)
entries=[json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []
turn=1+sum(1 for entry in entries if entry.get('message',{{}}).get('role')=='assistant')
answer='Reply '+str(turn)+': '+prompt
if not entries and provider=='pi': entries.append({{'type':'session','version':3,'id':sid,'cwd':str(pathlib.Path.cwd())}})
last=next((entry.get('id' if provider=='pi' else 'uuid') for entry in reversed(entries) if entry.get('type')!='session'),None)
for role,body in [('user',prompt),('assistant',answer)]:
 ident=str(uuid.uuid4())
 entry={{'type':'message' if provider=='pi' else role,'message':{{'role':role,'content':body}},'timestamp':'2026-12-01T10:00:00Z'}}
 if provider=='pi': entry.update(id=ident,parentId=last)
 else: entry.update(uuid=ident,parentUuid=last,sessionId=sid)
 entries.append(entry);last=ident
path.write_text(''.join(json.dumps(entry)+'\n' for entry in entries))
path.chmod(0o600)
print('PRIVATE DIAGNOSTIC',file=sys.stderr)
print(answer)
"#,
            projects = serde_json::to_string(projects.to_str().unwrap()).unwrap()
        );
        fs::write(&executable, script).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let mut service = Chats::load(
            self.home.clone(),
            Runners {
                claude: Some(executable.clone()),
                pi: Some(executable),
                path: "/usr/bin:/bin".into(),
            },
        )
        .unwrap();
        Arc::get_mut(&mut service).unwrap().claude_projects = self.home.join(".claude/projects");
        service
    }
    fn input(&self, provider: Provider) -> NewChat {
        NewChat {
            provider,
            name: "App chat".into(),
            cwd: self.project.to_str().unwrap().into(),
            trusted: true,
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.home).unwrap();
    }
}
fn finish(service: &Chats, id: &str) -> Chat {
    for _ in 0..600 {
        service.tick().unwrap();
        if !service.lock().unwrap().runs.contains_key(id) {
            return service.detail(id).unwrap().chat;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("Fake agent did not finish");
}
struct OwnerProcess(Child);
impl Drop for OwnerProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn owner(fixture: &Fixture, session_file: &Path, sid: &str) -> (OwnerProcess, String) {
    let child = Command::new("/bin/sleep")
        .arg("30")
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    let output = Command::new("/bin/ps")
        .args(["-p", &child.id().to_string(), "-o", "lstart="])
        .env("LC_ALL", "C")
        .output()
        .unwrap();
    let start = String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let directory = fixture.home.join(".pompom/sessions");
    fs::create_dir_all(&directory).unwrap();
    fs::write(
        directory.join("owner.json"),
        serde_json::to_vec(&serde_json::json!({
            "provider":"pi","pid":child.id(),"processStart":start,"sessionId":sid,
            "sessionFile":session_file,"cwd":fixture.project,"name":"Terminal conversation",
            "preview":"Previous answer","status":"waiting","reason":"Ready","updatedAt":1
        }))
        .unwrap(),
    )
    .unwrap();
    let key = format!("{}:{start}", child.id());
    (OwnerProcess(child), key)
}

#[test]
fn new_chats_resume_context_for_both_agents_and_keep_stderr_out_of_answers() {
    for provider in [Provider::Pi, Provider::Claude] {
        let fixture = Fixture::new();
        let service = fixture.service();
        let id = service.create(fixture.input(provider.clone())).unwrap();
        let prompt = "@private.txt\n--dangerously-skip-permissions\n$(touch injected)";
        service.send(&id, prompt.into()).unwrap();
        let first = finish(&service, &id);
        assert_eq!(first.status, Status::Ready, "{:?}", first.error);
        assert!(first.initialized);
        assert_eq!(first.messages.len(), 2);
        assert!(first.messages[1].text.starts_with("Reply 1:"));
        assert!(!first.messages[1].text.contains("PRIVATE DIAGNOSTIC"));
        assert!(!fixture.project.join("injected").exists());
        assert_eq!(
            first.cwd,
            fixture.project.canonicalize().unwrap().to_str().unwrap()
        );
        service.send(&id, "Next question".into()).unwrap();
        let second = finish(&service, &id);
        assert_eq!(second.status, Status::Ready, "{:?}", second.error);
        assert_eq!(second.messages.len(), 4);
        assert!(second.messages[3].text.starts_with("Reply 2:"));
        let command = service.release_terminal(&id).unwrap();
        assert!(command.contains(if provider == Provider::Pi {
            "--session"
        } else {
            "--resume"
        }));
        assert!(command.contains("'\\''"));
        assert!(service
            .send(&id, "Blocked while terminal owns chat".into())
            .is_err());
        service.take_control(&id, true).unwrap();
        assert_eq!(service.detail(&id).unwrap().chat.messages.len(), 4);
        service.send(&id, "Back from terminal".into()).unwrap();
        assert!(finish(&service, &id)
            .messages
            .last()
            .unwrap()
            .text
            .starts_with("Reply 3:"));
    }
}

#[test]
fn handoff_refuses_live_terminal_owner_and_imports_only_after_exit() {
    let fixture = Fixture::new();
    let service = fixture.service();
    let file = fixture.project.join("terminal.jsonl");
    let sid = Uuid::new_v4().to_string();
    let rows = [
        serde_json::json!({"type":"session","version":3,"id":sid,"cwd":fixture.project}),
        serde_json::json!({"type":"message","id":"u1","parentId":null,"message":{"role":"user","content":"Old question"}}),
        serde_json::json!({"type":"message","id":"a1","parentId":"u1","message":{"role":"assistant","content":[{"type":"thinking","thinking":"secret"},{"type":"text","text":"Old answer"}]}}),
    ];
    fs::write(
        &file,
        rows.iter()
            .map(|row| format!("{row}\n"))
            .collect::<String>(),
    )
    .unwrap();
    let (mut owner, key) = owner(&fixture, &file, &sid);
    let id = service.import_session(&key).unwrap();
    assert_eq!(
        service.detail(&id).unwrap().chat.status,
        Status::AwaitingTerminal
    );
    assert!(service.detail(&id).unwrap().chat.messages.is_empty());
    assert!(service
        .take_control(&id, true)
        .unwrap_err()
        .contains("still running"));
    assert!(owner.0.try_wait().unwrap().is_none());
    assert!(service.send(&id, "Should not execute".into()).is_err());
    owner.0.kill().unwrap();
    owner.0.wait().unwrap();
    assert!(service.take_control(&id, false).is_err());
    service.take_control(&id, true).unwrap();
    let chat = service.detail(&id).unwrap().chat;
    assert_eq!(chat.messages.len(), 2);
    assert_eq!(chat.messages[1].text, "Old answer");
    service.send(&id, "Continue".into()).unwrap();
    assert!(finish(&service, &id)
        .messages
        .last()
        .unwrap()
        .text
        .starts_with("Reply 2:"));
}

#[test]
fn stops_owned_turns_and_never_retries_interrupted_chats_on_restart() {
    let fixture = Fixture::new();
    let service = fixture.service();
    let id = service.create(fixture.input(Provider::Pi)).unwrap();
    service.send(&id, "SLEEP".into()).unwrap();
    assert!(service.send(&id, "Overlap".into()).is_err());
    assert!(service.remove(&id).is_err());
    assert!(service.release_terminal(&id).is_err());
    service.stop(&id).unwrap();
    assert_eq!(finish(&service, &id).status, Status::Cancelled);
    {
        let mut state = service.lock().unwrap();
        state.chats[0].status = Status::Running;
        service.persist(&state.chats).unwrap();
    }
    drop(service);
    let service = fixture.service();
    assert_eq!(
        service.detail(&id).unwrap().chat.status,
        Status::Interrupted
    );
    assert!(service.lock().unwrap().runs.is_empty());
}

#[test]
fn validates_trust_storage_and_inputs_before_any_agent_is_started() {
    let fixture = Fixture::new();
    let service = fixture.service();
    let mut untrusted = fixture.input(Provider::Claude);
    untrusted.trusted = false;
    assert!(service.create(untrusted).is_err());
    let mut relative = fixture.input(Provider::Pi);
    relative.cwd = "relative".into();
    assert!(service.create(relative).is_err());
    let id = service.create(fixture.input(Provider::Pi)).unwrap();
    assert!(service.send(&id, " ".into()).is_err());
    assert!(service.send(&id, "x".repeat(32_769)).is_err());
    let index = fixture.home.join(".pompom/chats/index.json");
    assert_eq!(
        fs::metadata(&index).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(Chats::load(fixture.home.clone(), Runners::discover(&fixture.home)).is_err());
    fs::remove_file(&index).unwrap();
    fs::create_dir(&index).unwrap();
    assert!(service.send(&id, "Cannot save".into()).is_err());
    assert!(service.lock().unwrap().runs.is_empty());
    assert!(service.detail(&id).unwrap().chat.messages.is_empty());
}

#[test]
fn missing_persisted_sessions_are_not_silently_recreated() {
    let fixture = Fixture::new();
    let service = fixture.service();
    let id = service.create(fixture.input(Provider::Pi)).unwrap();
    service.send(&id, "Hello".into()).unwrap();
    let chat = finish(&service, &id);
    fs::remove_file(chat.session_file.unwrap()).unwrap();
    assert!(service
        .send(&id, "Do not lose context".into())
        .unwrap_err()
        .contains("missing"));
    assert!(service.lock().unwrap().runs.is_empty());
}

#[test]
fn imports_active_branch_and_never_renders_thinking_or_tool_output() {
    let fixture = Fixture::new();
    let file = fixture.project.join("history.jsonl");
    let sid = Uuid::new_v4().to_string();
    fs::write(&file, [
        serde_json::json!({"type":"session","version":3,"id":sid}),
        serde_json::json!({"type":"message","id":"u","parentId":null,"message":{"role":"user","content":"Question"}}),
        serde_json::json!({"type":"message","id":"old","parentId":"u","message":{"role":"assistant","content":"Abandoned branch"}}),
        serde_json::json!({"type":"message","id":"tool","parentId":"u","message":{"role":"toolResult","content":"Secret tool output"}}),
        serde_json::json!({"type":"message","id":"now","parentId":"tool","message":{"role":"assistant","content":[{"type":"thinking","thinking":"Hidden reasoning"},{"type":"text","text":"Current answer"}]}}),
    ].iter().map(|row| format!("{row}\n")).collect::<String>()).unwrap();
    let (messages, truncated) = history::import(&Provider::Pi, &file, &sid).unwrap();
    assert!(!truncated);
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[1].text, "Current answer");
    assert!(history::import(&Provider::Pi, &file, "wrong id").is_err());
    assert!(limited_text(&"ż".repeat(40_000)).len() < 65_700);
}

#[test]
fn corrupt_indices_are_not_overwritten_and_shutdown_cancels_active_turns() {
    let fixture = Fixture::new();
    let service = fixture.service();
    let id = service.create(fixture.input(Provider::Pi)).unwrap();
    service.send(&id, "SLEEP".into()).unwrap();
    service.shutdown();
    assert!(service.lock().unwrap().runs.is_empty());
    assert_eq!(service.detail(&id).unwrap().chat.status, Status::Cancelled);
    assert!(service.send(&id, "After shutdown".into()).is_err());
    drop(service);
    let index = fixture.home.join(".pompom/chats/index.json");
    fs::write(&index, "{broken").unwrap();
    assert!(Chats::load(fixture.home.clone(), Runners::discover(&fixture.home)).is_err());
    let mut contents = String::new();
    File::open(index)
        .unwrap()
        .read_to_string(&mut contents)
        .unwrap();
    assert_eq!(contents, "{broken");
}
