use crate::sessions::Provider;
use std::{
    env,
    ffi::OsString,
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::{fs::PermissionsExt, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const OUTPUT_LIMIT: usize = 65_536;

pub struct Runners {
    pub claude: Option<PathBuf>,
    pub pi: Option<PathBuf>,
    pub path: OsString,
}

impl Runners {
    pub fn discover(home: &Path) -> Self {
        let mut paths: Vec<_> = env::split_paths(&env::var_os("PATH").unwrap_or_default())
            .filter(|path| path.is_absolute())
            .collect();
        paths.extend([
            home.join(".pi/agent/bin"),
            home.join(".local/bin"),
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
            PathBuf::from("/usr/bin"),
            PathBuf::from("/bin"),
        ]);
        let find = |name| {
            paths
                .iter()
                .map(|directory| directory.join(name))
                .find(|path| {
                    path.is_file()
                        && path
                            .metadata()
                            .is_ok_and(|metadata| metadata.permissions().mode() & 0o111 != 0)
                })
        };
        Self {
            claude: find("claude"),
            pi: find("pi"),
            path: env::join_paths(paths).unwrap_or_default(),
        }
    }

    pub fn executable(&self, provider: &Provider) -> Result<&Path, String> {
        let executable = match provider {
            Provider::Claude => &self.claude,
            Provider::Pi => &self.pi,
        };
        executable.as_deref().ok_or_else(|| format!("{provider:?} CLI not found. Install/sign in from a terminal, then restart Pompom with its bin directory on PATH."))
    }
}

pub enum SessionArgs<'a> {
    Pi { file: &'a Path },
    Claude { id: &'a str, resume: bool },
}

#[derive(Default)]
struct Output {
    bytes: Vec<u8>,
    truncated: bool,
    input_failed: bool,
}

impl Output {
    fn append(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
        if self.bytes.len() > OUTPUT_LIMIT {
            self.bytes.drain(..self.bytes.len() - OUTPUT_LIMIT);
            self.truncated = true;
        }
    }

    fn text(&self) -> String {
        let prefix = if self.truncated {
            "[Earlier output truncated; showing last 64 KiB]\n"
        } else {
            ""
        };
        format!("{prefix}{}", String::from_utf8_lossy(&self.bytes))
    }
}

fn capture(
    mut pipe: impl Read + AsRawFd + Send + 'static,
    output: Arc<Mutex<Output>>,
    done: Arc<AtomicBool>,
    stdout: Option<Arc<Mutex<Output>>>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut buffer = [0; 4096];
        let mut finished_at = None;
        loop {
            if done.load(Ordering::Acquire) {
                let since = finished_at.get_or_insert_with(Instant::now);
                if since.elapsed() >= Duration::from_millis(200) {
                    break;
                }
            }
            let mut fd = libc::pollfd {
                fd: pipe.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // poll bounds shutdown even if a detached tool keeps its inherited pipe open.
            let ready = unsafe { libc::poll(&mut fd, 1, 100) };
            if ready == 0 {
                if done.load(Ordering::Acquire) {
                    break;
                }
                continue;
            }
            if ready < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
            match pipe.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => {
                    output
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .append(&buffer[..count]);
                    if let Some(stdout) = &stdout {
                        stdout
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .append(&buffer[..count]);
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    output
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .append(b"\n[Could not read agent output]\n");
                    break;
                }
            }
        }
    })
}

pub struct Run {
    child: Child,
    output: Arc<Mutex<Output>>,
    stdout: Arc<Mutex<Output>>,
    done: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
    exit: Option<ExitStatus>,
    stopping: Option<Instant>,
}

impl Run {
    pub fn spawn(
        runners: &Runners,
        provider: &Provider,
        cwd: &str,
        name: &str,
        prompt: &str,
    ) -> Result<Self, String> {
        Self::spawn_session(runners, provider, cwd, name, prompt, None)
    }

    pub fn spawn_session(
        runners: &Runners,
        provider: &Provider,
        cwd: &str,
        name: &str,
        prompt: &str,
        session: Option<SessionArgs<'_>>,
    ) -> Result<Self, String> {
        let mut command = Command::new(runners.executable(provider)?);
        command.args(["--print", "--name", &format!("Pompom · {name}")]);
        match session {
            Some(SessionArgs::Pi { file }) => {
                command.arg("--session").arg(file);
            }
            Some(SessionArgs::Claude { id, resume }) => {
                command.args([if resume { "--resume" } else { "--session-id" }, id]);
            }
            None => {}
        }
        if *provider == Provider::Claude {
            command.args(["--output-format", "text", "--permission-mode", "dontAsk"]);
        }
        let mut child = command
            .current_dir(cwd)
            .env("PATH", &runners.path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .map_err(|error| format!("Could not start agent: {error}"))?;
        let output = Arc::new(Mutex::new(Output::default()));
        let stdout = Arc::new(Mutex::new(Output::default()));
        let done = Arc::new(AtomicBool::new(false));
        let mut threads = vec![
            capture(
                child.stdout.take().expect("piped stdout"),
                output.clone(),
                done.clone(),
                Some(stdout.clone()),
            ),
            capture(
                child.stderr.take().expect("piped stderr"),
                output.clone(),
                done.clone(),
                None,
            ),
        ];
        let mut stdin = child.stdin.take().expect("piped stdin");
        let text = prompt.as_bytes().to_vec();
        let writer_done = done.clone();
        let writer_output = output.clone();
        threads.push(thread::spawn(move || {
            // Prompts go through stdin, never shell interpolation, CLI flags, or @file expansion.
            let flags = unsafe { libc::fcntl(stdin.as_raw_fd(), libc::F_GETFL) };
            let nonblocking = flags >= 0
                && unsafe {
                    libc::fcntl(stdin.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK)
                } >= 0;
            let mut remaining = text.as_slice();
            while nonblocking && !remaining.is_empty() && !writer_done.load(Ordering::Acquire) {
                match stdin.write(remaining) {
                    Ok(0) => break,
                    Ok(count) => remaining = &remaining[count..],
                    Err(error)
                        if [
                            std::io::ErrorKind::WouldBlock,
                            std::io::ErrorKind::Interrupted,
                        ]
                        .contains(&error.kind()) =>
                    {
                        thread::sleep(Duration::from_millis(10))
                    }
                    Err(_) => break,
                }
            }
            if !remaining.is_empty() {
                let mut output = writer_output.lock().unwrap_or_else(|e| e.into_inner());
                output.input_failed = true;
                output.append(b"\n[Could not deliver the complete prompt]\n");
            }
        }));
        Ok(Self {
            child,
            output,
            stdout,
            done,
            threads,
            exit: None,
            stopping: None,
        })
    }

    fn signal(&self, signal: i32) -> Result<(), String> {
        let result = unsafe { libc::kill(-(self.child.id() as i32), signal) };
        let error = std::io::Error::last_os_error();
        if result == 0 || error.raw_os_error() == Some(libc::ESRCH) {
            Ok(())
        } else {
            Err(format!("Could not stop agent process group: {error}"))
        }
    }

    pub fn stop(&mut self) -> Result<(), String> {
        if self.stopping.is_none() {
            self.signal(libc::SIGTERM)?;
            self.stopping = Some(Instant::now());
        }
        Ok(())
    }

    pub fn output(&self) -> String {
        self.output.lock().unwrap_or_else(|e| e.into_inner()).text()
    }

    pub fn stdout(&self) -> String {
        self.stdout.lock().unwrap_or_else(|e| e.into_inner()).text()
    }

    pub fn poll(&mut self) -> Result<Option<(Option<i32>, bool, bool)>, String> {
        if self.exit.is_none() {
            self.exit = self.child.try_wait().map_err(|error| error.to_string())?;
        }
        if self.exit.is_none()
            && self
                .stopping
                .is_some_and(|since| since.elapsed() >= Duration::from_secs(2))
        {
            if let Err(error) = self.signal(libc::SIGKILL) {
                self.exit = self.child.try_wait().map_err(|error| error.to_string())?;
                if self.exit.is_none() {
                    return Err(error);
                }
            }
        }
        if let Some(exit) = self.exit {
            // macOS may return EPERM for a dead group; the reaped root is already finished.
            let _ = self.signal(libc::SIGTERM);
            self.done.store(true, Ordering::Release);
            if self.threads.iter().all(JoinHandle::is_finished) {
                return Ok(Some((
                    exit.code(),
                    exit.success()
                        && !self
                            .output
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .input_failed,
                    self.stopping.is_some(),
                )));
            }
        }
        Ok(None)
    }
}

impl Drop for Run {
    // shortcut: SIGKILL of Pompom or deliberately detached tools can escape cleanup; use OS job containment for crash-proof runs.
    fn drop(&mut self) {
        let _ = self.signal(libc::SIGKILL);
        self.done.store(true, Ordering::Release);
        let _ = self.child.wait();
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}
