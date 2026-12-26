//! Thin process helpers for running the Flutter CLI.
//!
//! Everything here is synchronous/threaded `std::process`; the GPUI layer is
//! responsible for moving blocking work off the UI thread.

use std::io::{self, BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

#[derive(Debug, Clone, Default)]
pub struct CommandSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub env: Vec<(String, String)>,
    pub env_remove: Vec<String>,
}

impl CommandSpec {
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            ..Self::default()
        }
    }

    pub fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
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

    pub fn cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    pub fn env_remove(mut self, key: impl Into<String>) -> Self {
        self.env_remove.push(key.into());
        self
    }

    pub fn build(&self) -> Command {
        let mut command = Command::new(&self.program);
        command.args(&self.args);
        if let Some(cwd) = &self.cwd {
            command.current_dir(cwd);
        }
        for (key, value) in &self.env {
            command.env(key, value);
        }
        for key in &self.env_remove {
            command.env_remove(key);
        }
        command
    }

    pub fn display_command(&self) -> String {
        let mut parts = vec![shell_quote(&self.program.to_string_lossy())];
        parts.extend(self.args.iter().map(|arg| shell_quote(arg)));
        parts.join(" ")
    }
}

fn shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:@=+,".contains(c))
    {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

#[derive(Debug, Clone)]
pub struct CommandOutput {
    pub status: ExitStatus,
    pub stdout: String,
    pub stderr: String,
}

impl CommandOutput {
    pub fn success(&self) -> bool {
        self.status.success()
    }

    pub fn code(&self) -> Option<i32> {
        self.status.code()
    }

    /// Combined diagnostics for error toasts.
    pub fn error_summary(&self) -> String {
        let stderr = self.stderr.trim();
        if !stderr.is_empty() {
            return stderr.to_string();
        }
        let stdout = self.stdout.trim();
        if !stdout.is_empty() {
            return stdout.to_string();
        }
        format!("command exited with {}", self.status)
    }
}

/// Run a command to completion, capturing stdout and stderr as UTF-8 (lossy).
pub fn run_capture(spec: &CommandSpec) -> io::Result<CommandOutput> {
    let output = spec.build().output()?;
    Ok(CommandOutput {
        status: output.status,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessEvent {
    Stdout(String),
    Stderr(String),
    Exited { code: Option<i32>, success: bool },
}

/// A spawned long-running child process (for example `flutter run --machine`).
///
/// Stdout/stderr are read on background threads and delivered as line events
/// through [`Self::recv_timeout`] / [`Self::try_recv`]. `Exited` is guaranteed
/// to arrive after all buffered stdout/stderr lines.
pub struct RunningProcess {
    child: Arc<Mutex<Child>>,
    stdin: Mutex<Option<ChildStdin>>,
    events: Receiver<ProcessEvent>,
}

impl RunningProcess {
    pub fn spawn(spec: &CommandSpec) -> io::Result<Self> {
        let mut command = spec.build();
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = command.spawn()?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let (tx, rx) = mpsc::channel::<ProcessEvent>();

        let stdout_thread = stdout.map(|stdout| spawn_reader(stdout, tx.clone(), false));
        let stderr_thread = stderr.map(|stderr| spawn_reader(stderr, tx.clone(), true));

        let child = Arc::new(Mutex::new(child));
        let waiter_child = Arc::clone(&child);
        thread::Builder::new()
            .name("flutter-process-waiter".into())
            .spawn(move || {
                loop {
                    let status = match waiter_child.lock() {
                        Ok(mut child) => child.try_wait(),
                        Err(_) => break,
                    };
                    match status {
                        Ok(Some(status)) => {
                            if let Some(handle) = stdout_thread {
                                let _ = handle.join();
                            }
                            if let Some(handle) = stderr_thread {
                                let _ = handle.join();
                            }
                            let _ = tx.send(ProcessEvent::Exited {
                                code: status.code(),
                                success: status.success(),
                            });
                            break;
                        }
                        Ok(None) => thread::sleep(Duration::from_millis(20)),
                        Err(_) => break,
                    }
                }
            })?;

        Ok(Self {
            child,
            stdin: Mutex::new(stdin),
            events: rx,
        })
    }

    /// Write one JSON request line and flush it to the child's stdin.
    pub fn send_line(&self, line: &str) -> io::Result<()> {
        let mut guard = self
            .stdin
            .lock()
            .map_err(|_| io::Error::other("stdin lock poisoned"))?;
        let stdin = guard
            .as_mut()
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "stdin already closed"))?;
        stdin.write_all(line.as_bytes())?;
        if !line.ends_with('\n') {
            stdin.write_all(b"\n")?;
        }
        stdin.flush()
    }

    pub fn close_stdin(&self) {
        if let Ok(mut guard) = self.stdin.lock() {
            guard.take();
        }
    }

    pub fn pid(&self) -> Option<u32> {
        self.child.lock().ok().map(|child| child.id())
    }

    pub fn kill(&self) -> io::Result<()> {
        let mut child = self
            .child
            .lock()
            .map_err(|_| io::Error::other("child lock poisoned"))?;
        match child.try_wait()? {
            Some(_) => Ok(()),
            None => child.kill(),
        }
    }

    pub fn try_recv(&self) -> Result<ProcessEvent, mpsc::TryRecvError> {
        self.events.try_recv()
    }

    pub fn recv(&self) -> Result<ProcessEvent, mpsc::RecvError> {
        self.events.recv()
    }

    pub fn recv_timeout(&self, timeout: Duration) -> Result<ProcessEvent, RecvTimeoutError> {
        self.events.recv_timeout(timeout)
    }
}

impl Drop for RunningProcess {
    fn drop(&mut self) {
        let _ = self.kill();
        self.close_stdin();
    }
}

fn spawn_reader<R: io::Read + Send + 'static>(
    stream: R,
    tx: Sender<ProcessEvent>,
    is_stderr: bool,
) -> thread::JoinHandle<()> {
    thread::Builder::new()
        .name(if is_stderr {
            "flutter-process-stderr".into()
        } else {
            "flutter-process-stdout".into()
        })
        .spawn(move || {
            let reader = BufReader::new(stream);
            for line in reader.lines() {
                let Ok(line) = line else { break };
                let line = line.trim_end_matches('\r').to_string();
                let event = if is_stderr {
                    ProcessEvent::Stderr(line)
                } else {
                    ProcessEvent::Stdout(line)
                };
                if tx.send(event).is_err() {
                    break;
                }
            }
        })
        .ok()
        .unwrap_or_else(|| thread::spawn(|| {}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captures_command_output_and_environment() {
        #[cfg(unix)]
        {
            let spec = CommandSpec::new("/bin/sh")
                .args(["-c", "printf '%s:%s' \"$GREETING\" \"$PWD\""])
                .cwd(std::env::temp_dir())
                .env("GREETING", "hello");
            let output = run_capture(&spec).unwrap();
            assert!(output.success());
            assert!(output.stdout.starts_with("hello:"));
            assert!(output.stderr.is_empty());
            assert_eq!(output.code(), Some(0));
        }
        let display = CommandSpec::new("/usr/bin/flutter")
            .args(["run", "--machine", "--dart-define=A=b c"])
            .display_command();
        assert!(display.contains("'--dart-define=A=b c'"));
    }

    #[test]
    fn reports_failed_command() {
        #[cfg(unix)]
        {
            let spec = CommandSpec::new("/bin/sh").args(["-c", "echo oops >&2; exit 3"]);
            let output = run_capture(&spec).unwrap();
            assert!(!output.success());
            assert_eq!(output.code(), Some(3));
            assert_eq!(output.error_summary(), "oops");
        }
    }

    #[cfg(unix)]
    #[test]
    fn streams_stdout_stderr_and_exit_code() {
        let spec = CommandSpec::new("/bin/sh").args([
            "-c",
            "echo first; echo warning >&2; echo second; exit 7",
        ]);
        let process = RunningProcess::spawn(&spec).unwrap();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let exit = loop {
            match process.recv_timeout(Duration::from_secs(5)).unwrap() {
                ProcessEvent::Stdout(line) => stdout.push(line),
                ProcessEvent::Stderr(line) => stderr.push(line),
                ProcessEvent::Exited { code, success } => break (code, success),
            }
        };
        assert_eq!(stdout, vec!["first", "second"]);
        assert_eq!(stderr, vec!["warning"]);
        assert_eq!(exit, (Some(7), false));
        assert!(process.try_recv().is_err());
    }

    #[cfg(unix)]
    #[test]
    fn writes_lines_to_stdin() {
        let spec = CommandSpec::new("/bin/sh")
            .args(["-c", "read line; echo \"got:$line\""]);
        let process = RunningProcess::spawn(&spec).unwrap();
        process.send_line("ping").unwrap();
        process.close_stdin();

        let mut stdout = None;
        loop {
            match process.recv_timeout(Duration::from_secs(5)).unwrap() {
                ProcessEvent::Stdout(line) => stdout = Some(line),
                ProcessEvent::Stderr(_) => {}
                ProcessEvent::Exited { success, .. } => {
                    assert!(success);
                    break;
                }
            }
        }
        assert_eq!(stdout.as_deref(), Some("got:ping"));
    }

    #[cfg(unix)]
    #[test]
    fn dropping_running_process_terminates_it() {
        let spec = CommandSpec::new("/bin/sh").args(["-c", "sleep 30"]);
        let pid = {
            let process = RunningProcess::spawn(&spec).unwrap();
            process.pid().unwrap()
        };
        // Give the kill signal a moment to be delivered.
        thread::sleep(Duration::from_millis(100));
        let alive = std::path::Path::new(&format!("/proc/{pid}")).exists();
        assert!(!alive, "child process {pid} should have been killed on drop");
    }
}
