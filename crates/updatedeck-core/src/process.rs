//! Run a package-manager command off the UI thread, honoring cancellation and
//! a deadline. The child is killed when either fires, so a hung tool never
//! blocks a scan.

use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Shared cancellation flag.
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

#[derive(Debug)]
pub enum ProcessError {
    /// The program is not installed (or not on PATH).
    NotFound(String),
    Cancelled,
    TimedOut,
    Io(String),
    /// Non-zero exit; carries trimmed stderr (or stdout when stderr is empty).
    Exit {
        code: Option<i32>,
        message: String,
        stdout: String,
    },
}

impl std::fmt::Display for ProcessError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProcessError::NotFound(p) => write!(f, "{p} is not installed or not on PATH"),
            ProcessError::Cancelled => write!(f, "cancelled"),
            ProcessError::TimedOut => write!(f, "timed out"),
            ProcessError::Io(e) => write!(f, "{e}"),
            ProcessError::Exit { code, message, .. } => match code {
                Some(c) => write!(f, "exited with code {c}: {message}"),
                None => write!(f, "terminated: {message}"),
            },
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProcessOutput {
    pub stdout: String,
    pub stderr: String,
    pub code: Option<i32>,
}

/// A command to run. Output is decoded as UTF-8 (lossy).
pub struct Cmd {
    program: String,
    args: Vec<String>,
    env: Vec<(String, String)>,
    allow_nonzero: bool,
}

impl Cmd {
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            env: Vec::new(),
            allow_nonzero: false,
        }
    }
    pub fn arg(mut self, a: impl Into<String>) -> Self {
        self.args.push(a.into());
        self
    }
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }
    pub fn env(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        self.env.push((k.into(), v.into()));
        self
    }
    /// Return the output even when the exit code is non-zero (some tools,
    /// such as `winget upgrade`, use exit codes for "nothing to do").
    pub fn allow_nonzero(mut self) -> Self {
        self.allow_nonzero = true;
        self
    }

    pub fn display(&self) -> String {
        std::iter::once(self.program.as_str())
            .chain(self.args.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub fn run(&self, cancel: &CancelToken, deadline: Instant) -> Result<ProcessOutput, ProcessError> {
        let mut command = Command::new(&self.program);
        command
            .args(&self.args)
            // A fixed working directory: tools such as npm read config files
            // from the current directory, which must not be wherever
            // UpdateDeck happened to be started.
            .current_dir(neutral_dir())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in &self.env {
            command.env(k, v);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // Own process group, so helpers the tool starts are stopped too.
            command.process_group(0);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command.spawn().map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => ProcessError::NotFound(self.program.clone()),
            _ => ProcessError::Io(format!("could not start {}: {e}", self.program)),
        })?;

        let out_pipe = child.stdout.take().expect("piped stdout");
        let err_pipe = child.stderr.take().expect("piped stderr");
        let (tx, rx) = mpsc::channel::<(bool, Captured)>();
        let tx2 = tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send((false, read_capped(out_pipe)));
        });
        std::thread::spawn(move || {
            let _ = tx2.send((true, read_capped(err_pipe)));
        });

        let stop = |child: &mut std::process::Child| {
            kill_tree(child);
            let _ = child.wait();
        };
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {}
                Err(e) => {
                    stop(&mut child);
                    return Err(ProcessError::Io(e.to_string()));
                }
            }
            if cancel.is_cancelled() {
                stop(&mut child);
                return Err(ProcessError::Cancelled);
            }
            if Instant::now() >= deadline {
                stop(&mut child);
                return Err(ProcessError::TimedOut);
            }
            std::thread::sleep(Duration::from_millis(15));
        };

        // The output is complete when both pipes close. A helper that kept
        // them open after the tool exited must not hold the scan past its
        // deadline.
        let (mut stdout, mut stderr) = (None, None);
        while stdout.is_none() || stderr.is_none() {
            if cancel.is_cancelled() {
                kill_tree(&mut child);
                return Err(ProcessError::Cancelled);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                kill_tree(&mut child);
                return Err(ProcessError::TimedOut);
            }
            match rx.recv_timeout(left.min(Duration::from_millis(50))) {
                Ok((false, c)) => stdout = Some(c),
                Ok((true, c)) => stderr = Some(c),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        let take = |c: Option<Captured>, which: &str| -> Result<String, ProcessError> {
            match c {
                Some(Captured::Bytes(b)) => Ok(String::from_utf8_lossy(&b).into_owned()),
                Some(Captured::TooLarge) => Err(ProcessError::Io(format!(
                    "{} wrote more than {} MB to {which}",
                    self.program,
                    MAX_OUTPUT / (1024 * 1024)
                ))),
                Some(Captured::Failed(e)) => Err(ProcessError::Io(format!("could not read {which}: {e}"))),
                None => Err(ProcessError::Io(format!("could not read {which}"))),
            }
        };
        let stdout = take(stdout, "stdout")?;
        let stderr = take(stderr, "stderr")?;
        let code = status.code();
        if !status.success() && !self.allow_nonzero {
            let message = if stderr.trim().is_empty() {
                stdout.trim()
            } else {
                stderr.trim()
            };
            let message: String = message
                .lines()
                .rev()
                .take(3)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join(" ");
            return Err(ProcessError::Exit { code, message, stdout });
        }
        Ok(ProcessOutput { stdout, stderr, code })
    }
}

/// Most output kept from one stream; package lists are far smaller.
const MAX_OUTPUT: usize = 64 * 1024 * 1024;

enum Captured {
    Bytes(Vec<u8>),
    TooLarge,
    Failed(String),
}

/// Read a pipe to the end, keeping at most [`MAX_OUTPUT`] bytes (the rest is
/// drained so the tool doesn't block writing).
fn read_capped(mut r: impl Read) -> Captured {
    let mut buf = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    let mut too_large = false;
    loop {
        match r.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if buf.len() + n > MAX_OUTPUT {
                    too_large = true;
                } else if !too_large {
                    buf.extend_from_slice(&chunk[..n]);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Captured::Failed(e.to_string()),
        }
    }
    if too_large { Captured::TooLarge } else { Captured::Bytes(buf) }
}

fn neutral_dir() -> PathBuf {
    #[cfg(windows)]
    {
        std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(std::env::temp_dir)
    }
    #[cfg(not(windows))]
    {
        PathBuf::from("/")
    }
}

/// Stop the tool and everything it started (its process group on Unix).
fn kill_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        if let Ok(pid) = i32::try_from(child.id()) {
            // SAFETY: plain syscall; a negative pid names the process group
            // created for this child by `process_group(0)`.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
    }
    let _ = child.kill();
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn missing_program_is_not_found() {
        let r = Cmd::new("updatedeck-definitely-missing").run(&CancelToken::new(), Instant::now() + Duration::from_secs(5));
        assert!(matches!(r, Err(ProcessError::NotFound(_))));
    }

    #[test]
    fn deadline_kills_child() {
        let start = Instant::now();
        let r = Cmd::new("sleep")
            .arg("5")
            .run(&CancelToken::new(), Instant::now() + Duration::from_millis(200));
        assert!(matches!(r, Err(ProcessError::TimedOut)));
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn cancel_kills_child() {
        let token = CancelToken::new();
        let t2 = token.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            t2.cancel();
        });
        let r = Cmd::new("sleep")
            .arg("5")
            .run(&token, Instant::now() + Duration::from_secs(10));
        assert!(matches!(r, Err(ProcessError::Cancelled)));
    }

    #[test]
    fn helper_holding_the_pipe_does_not_outlive_the_deadline() {
        // The shell exits at once; its background child keeps stdout open.
        let start = Instant::now();
        let r = Cmd::new("sh")
            .args(["-c", "sleep 30 & echo started"])
            .run(&CancelToken::new(), Instant::now() + Duration::from_millis(400));
        assert!(matches!(r, Err(ProcessError::TimedOut)), "{r:?}");
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn runs_in_a_fixed_directory() {
        let r = Cmd::new("pwd")
            .run(&CancelToken::new(), Instant::now() + Duration::from_secs(5))
            .unwrap();
        assert_eq!(r.stdout.trim(), "/");
    }

    #[test]
    fn captures_stdout() {
        let r = Cmd::new("echo")
            .arg("hello")
            .run(&CancelToken::new(), Instant::now() + Duration::from_secs(5))
            .unwrap();
        assert_eq!(r.stdout.trim(), "hello");
    }
}
