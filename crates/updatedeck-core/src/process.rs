//! Run a package-manager command off the UI thread, honoring cancellation and
//! a deadline. The child is killed when either fires, so a hung tool never
//! blocks a scan.

use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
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
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in &self.env {
            command.env(k, v);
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

        let mut out_pipe = child.stdout.take().expect("piped stdout");
        let mut err_pipe = child.stderr.take().expect("piped stderr");
        let out_thread = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = out_pipe.read_to_end(&mut buf);
            buf
        });
        let err_thread = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = err_pipe.read_to_end(&mut buf);
            buf
        });

        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {}
                Err(e) => return Err(ProcessError::Io(e.to_string())),
            }
            if cancel.is_cancelled() {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ProcessError::Cancelled);
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ProcessError::TimedOut);
            }
            std::thread::sleep(Duration::from_millis(15));
        };

        let stdout = String::from_utf8_lossy(&out_thread.join().unwrap_or_default()).into_owned();
        let stderr = String::from_utf8_lossy(&err_thread.join().unwrap_or_default()).into_owned();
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
    fn captures_stdout() {
        let r = Cmd::new("echo")
            .arg("hello")
            .run(&CancelToken::new(), Instant::now() + Duration::from_secs(5))
            .unwrap();
        assert_eq!(r.stdout.trim(), "hello");
    }
}
