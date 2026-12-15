use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::error::{AppError, AppResult};

/// One step of git's `--progress` output, e.g. "Receiving objects" at 45%.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Progress {
    pub phase: String,
    pub percent: Option<u8>,
}

pub type ProgressFn = Arc<dyn Fn(&Progress) + Send + Sync>;

const PROGRESS_PHASES: &[&str] = &[
    "Enumerating objects",
    "Counting objects",
    "Compressing objects",
    "Receiving objects",
    "Resolving deltas",
    "Writing objects",
    "Unpacking objects",
    "Updating files",
    "Checking out files",
    "Filtering content",
];

/// Reads one line of git's progress meter; `None` for anything else.
pub fn parse_progress(line: &str) -> Option<Progress> {
    let t = line.trim();
    let t = t.strip_prefix("remote:").map(str::trim_start).unwrap_or(t);
    let (phase, rest) = t.split_once(':')?;
    if !PROGRESS_PHASES.contains(&phase) {
        return None;
    }
    let rest = rest.trim_start();
    let digits = rest.chars().take_while(char::is_ascii_digit).count();
    let percent = (digits > 0 && rest[digits..].starts_with('%')).then(|| rest[..digits].parse::<u8>().ok()).flatten().map(|p| p.min(100));
    Some(Progress { phase: phase.to_string(), percent })
}

/// Keeps a finished stderr line unless it is progress, which goes to `tx` instead.
fn take_line(line: &mut Vec<u8>, kept: &mut Vec<u8>, tx: Option<&Sender<Progress>>) {
    match parse_progress(&String::from_utf8_lossy(line)) {
        Some(p) => {
            if let Some(tx) = tx {
                let _ = tx.send(p);
            }
        }
        None => {
            kept.extend_from_slice(line);
            kept.push(b'\n');
        }
    }
    line.clear();
}

#[derive(Default)]
pub struct RunOptions<'a> {
    pub input: Option<&'a [u8]>,
    pub ok_codes: &'a [i32],
    pub timeout: Option<Duration>,
}

pub struct RunOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// PATH for git and its hooks. Apps opened from the Dock get a minimal PATH, so hooks that run
/// `node`, `npx` or `pnpm` (husky, lint-staged…) would fail; borrow the login shell's PATH instead.
pub fn user_path() -> &'static str {
    static PATH: OnceLock<String> = OnceLock::new();
    PATH.get_or_init(|| {
        let current = std::env::var("PATH").unwrap_or_default();
        let mut parts: Vec<String> = Vec::new();
        #[cfg(unix)]
        if let Some(shell_path) = login_shell_path() {
            parts.extend(shell_path.split(':').map(str::to_string));
        }
        parts.extend(current.split(if cfg!(windows) { ';' } else { ':' }).map(str::to_string));
        #[cfg(target_os = "macos")]
        parts.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(str::to_string));
        let mut seen = std::collections::HashSet::new();
        parts.retain(|p| !p.is_empty() && seen.insert(p.clone()));
        parts.join(if cfg!(windows) { ";" } else { ":" })
    })
}

#[cfg(unix)]
fn login_shell_path() -> Option<String> {
    const MARK: &str = "__KROMAGIT_PATH__";
    let shell = std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/zsh".into());
    let mut child = Command::new(shell)
        .args(["-ilc", &format!("printf '%s%s' '{MARK}' \"$PATH\"")])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut out = String::new();
    child.stdout.take()?.read_to_string(&mut out).ok()?;
    let path = out.rsplit_once(MARK)?.1.trim().to_string();
    (!path.is_empty()).then_some(path)
}

/// Keeps what explains a failure and drops git's progress chatter: branch-update lines
/// (`* [new branch] a -> b`), "From/To <url>", submodule fetch notices, redirect warnings.
pub fn clean_message(raw: &str) -> String {
    let noise = |l: &str| {
        let t = l.trim();
        t.is_empty()
            || (t.contains(" -> ") && !t.starts_with('!'))
            || t.starts_with("From ")
            || t.starts_with("To ")
            || t.starts_with("Fetching submodule ")
            || t.starts_with("warning: redirecting to ")
            || (t.starts_with("remote: ") && ["Enumerating", "Counting", "Compressing", "Total"].iter().any(|p| t[8..].starts_with(p)))
    };
    let kept: Vec<&str> = raw.lines().filter(|l| !noise(l)).map(str::trim_end).collect();
    if kept.is_empty() {
        raw.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or_default().to_string()
    } else {
        kept.join("\n")
    }
}

/// Resolves the git executable once. GUI apps on macOS start with a minimal
/// PATH, so prefer Homebrew installs before falling back to `git` on PATH.
pub fn git_binary() -> &'static str {
    static BIN: OnceLock<String> = OnceLock::new();
    BIN.get_or_init(|| {
        if let Ok(p) = std::env::var("KROMAGIT_GIT") {
            if !p.is_empty() {
                return p;
            }
        }
        #[cfg(target_os = "macos")]
        for p in ["/opt/homebrew/bin/git", "/usr/local/bin/git"] {
            if Path::new(p).exists() {
                return p.to_string();
            }
        }
        "git".to_string()
    })
}

#[derive(Clone)]
pub struct Git {
    cwd: PathBuf,
    progress: Option<ProgressFn>,
}

impl std::fmt::Debug for Git {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Git").field("cwd", &self.cwd).finish()
    }
}

impl Git {
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self { cwd: cwd.into(), progress: None }
    }

    /// Reports git's progress meter while network commands run.
    pub fn with_progress(mut self, f: ProgressFn) -> Self {
        self.progress = Some(f);
        self
    }

    pub fn reports_progress(&self) -> bool {
        self.progress.is_some()
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// The same runner inside a submodule (or any path below this repo).
    pub fn at(&self, rel: &str) -> Git {
        Git { cwd: self.cwd.join(rel), progress: self.progress.clone() }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(git_binary());
        cmd.current_dir(&self.cwd)
            .args([
                "--no-optional-locks",
                "-c",
                "core.quotepath=false",
                "-c",
                "color.ui=never",
                "-c",
                "log.showSignature=false",
            ])
            .args(args)
            .env("PATH", user_path())
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_EDITOR", "true")
            .env("GIT_SEQUENCE_EDITOR", "true")
            .env("GIT_MERGE_AUTOEDIT", "no")
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        cmd
    }

    pub fn run(&self, args: &[&str]) -> AppResult<Vec<u8>> {
        self.run_with_codes(args, &[0])
    }

    /// Runs git and treats any exit code in `ok_codes` as success.
    pub fn run_with_codes(&self, args: &[&str], ok_codes: &[i32]) -> AppResult<Vec<u8>> {
        Ok(self.exec(args, &RunOptions { ok_codes, ..Default::default() })?.stdout)
    }

    /// Runs git with stdin input, returning stdout.
    pub fn run_with_input(&self, args: &[&str], input: &[u8]) -> AppResult<Vec<u8>> {
        Ok(self.exec(args, &RunOptions { input: Some(input), ..Default::default() })?.stdout)
    }

    /// Full-control runner: optional stdin, extra ok codes and a kill timeout
    /// (used for network commands so a stuck remote can never hang the app).
    pub fn exec(&self, args: &[&str], opts: &RunOptions) -> AppResult<RunOutput> {
        let mut cmd = self.command(args);
        if opts.input.is_some() {
            cmd.stdin(Stdio::piped());
        }
        let mut child = cmd.spawn().map_err(|e| self.spawn_error(e))?;

        let stdin_thread = match (opts.input, child.stdin.take()) {
            (Some(input), Some(mut stdin)) => {
                let data = input.to_vec();
                Some(std::thread::spawn(move || {
                    let _ = stdin.write_all(&data);
                }))
            }
            _ => None,
        };
        let mut stdout = child.stdout.take();
        let mut stderr = child.stderr.take();
        let out_thread = std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(s) = stdout.as_mut() {
                let _ = s.read_to_end(&mut buf);
            }
            buf
        });
        let (tx, rx) = channel::<Progress>();
        let report = self.progress.is_some();
        let err_thread = std::thread::spawn(move || {
            let mut kept = Vec::new();
            let mut line = Vec::new();
            let mut chunk = [0u8; 8192];
            if let Some(s) = stderr.as_mut() {
                while let Ok(n) = s.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
                    for &b in &chunk[..n] {
                        if b == b'\r' || b == b'\n' {
                            if !line.is_empty() {
                                take_line(&mut line, &mut kept, report.then_some(&tx));
                            }
                        } else {
                            line.push(b);
                        }
                    }
                }
            }
            if !line.is_empty() {
                take_line(&mut line, &mut kept, report.then_some(&tx));
            }
            kept
        });

        let started = Instant::now();
        let mut shown: Option<(Progress, Instant)> = None;
        let mut emit = |flush: bool| {
            let Some(cb) = &self.progress else { return };
            let mut latest = None;
            while let Ok(p) = rx.try_recv() {
                if shown.as_ref().is_some_and(|(s, _)| s.phase == p.phase) {
                    latest = Some(p);
                    continue;
                }
                if let Some(end) = latest.take() {
                    cb(&end);
                }
                cb(&p);
                shown = Some((p, Instant::now()));
            }
            if let Some(p) = latest {
                let due = flush || shown.as_ref().is_none_or(|(_, at)| at.elapsed() >= Duration::from_millis(100));
                if due && shown.as_ref().is_none_or(|(s, _)| *s != p) {
                    cb(&p);
                    shown = Some((p, Instant::now()));
                }
            }
        };
        let status = loop {
            emit(false);
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if opts.timeout.is_some_and(|t| started.elapsed() > t) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(AppError::Git {
                    command: format!("git {}", args.join(" ")),
                    message: format!(
                        "Timed out after {}s. Check your network and credentials (KromaGit cannot answer interactive prompts).",
                        opts.timeout.unwrap_or_default().as_secs()
                    ),
                });
            }
            std::thread::sleep(Duration::from_millis(15));
        };
        if let Some(t) = stdin_thread {
            let _ = t.join();
        }
        let stdout = out_thread.join().unwrap_or_default();
        let stderr = err_thread.join().unwrap_or_default();
        emit(true);

        let code = status.code().unwrap_or(-1);
        let ok_codes = if opts.ok_codes.is_empty() { &[0][..] } else { opts.ok_codes };
        if ok_codes.contains(&code) {
            Ok(RunOutput { stdout, stderr })
        } else {
            let msg = clean_message(String::from_utf8_lossy(&stderr).trim());
            let msg = if msg.is_empty() { String::from_utf8_lossy(&stdout).trim().to_string() } else { msg };
            Err(AppError::Git {
                command: format!("git {}", args.join(" ")),
                message: if msg.is_empty() { format!("git exited with code {code}") } else { msg },
            })
        }
    }

    fn spawn_error(&self, e: std::io::Error) -> AppError {
        if !self.cwd.is_dir() {
            AppError::PathNotFound(self.cwd.display().to_string())
        } else if e.kind() == std::io::ErrorKind::NotFound {
            AppError::GitNotFound
        } else {
            AppError::Io(e)
        }
    }

    pub fn run_string(&self, args: &[&str]) -> AppResult<String> {
        Ok(String::from_utf8_lossy(&self.run(args)?).into_owned())
    }
}

/// Splits NUL-separated output, dropping the trailing terminator.
pub fn split_nul(raw: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(raw);
    let mut parts: Vec<String> = text.split('\0').map(str::to_owned).collect();
    if parts.last().is_some_and(|s| s.is_empty()) {
        parts.pop();
    }
    parts
}

#[cfg(test)]
mod progress_tests {
    use super::{parse_progress, Progress};

    #[test]
    fn reads_local_and_remote_progress_lines() {
        assert_eq!(
            parse_progress("Receiving objects:  45% (450/1000), 1.20 MiB | 2.00 MiB/s"),
            Some(Progress { phase: "Receiving objects".into(), percent: Some(45) })
        );
        assert_eq!(parse_progress("remote: Counting objects: 100% (8/8), done."), Some(Progress { phase: "Counting objects".into(), percent: Some(100) }));
        assert_eq!(parse_progress("remote: Enumerating objects: 5, done."), Some(Progress { phase: "Enumerating objects".into(), percent: None }));
        assert_eq!(parse_progress("To http://example.test/repo.git"), None);
        assert_eq!(parse_progress("error: failed to push some refs"), None);
        assert_eq!(parse_progress("remote: Total 3 (delta 0), reused 0 (delta 0)"), None);
    }
}

#[cfg(test)]
mod clean_message_tests {
    use super::clean_message;

    #[test]
    fn keeps_the_error_and_drops_fetch_chatter() {
        let raw = "From http://gitlab/wl/wl-project\n - [deleted]         (none)     -> origin/Feature/test\n * [new branch]      feature/test -> origin/feature/test\n + 7592f8d0...eb8755b4 Feature/TopPay -> origin/Feature/TopPay  (forced update)\nFetching submodule backend/hermes\nwarning: redirecting to http://gitlab/wl/hermes.git/\nfatal: remote error: upload-pack: not our ref b596db8\nErrors during submodule fetch:\n\tbackend/hermes";
        assert_eq!(clean_message(raw), "fatal: remote error: upload-pack: not our ref b596db8\nErrors during submodule fetch:\n\tbackend/hermes");
    }

    #[test]
    fn keeps_push_rejections_and_hook_errors() {
        let raw = "To http://gitlab/wl/kirby\n ! [rejected]        main -> main (fetch first)\nerror: failed to push some refs";
        assert_eq!(clean_message(raw), " ! [rejected]        main -> main (fetch first)\nerror: failed to push some refs");
        assert_eq!(clean_message(".husky/_/pre-push: line 17: node: command not found"), ".husky/_/pre-push: line 17: node: command not found");
    }

    #[test]
    fn falls_back_to_the_last_line_when_everything_is_chatter() {
        assert_eq!(clean_message("From http://x\n * [new branch] a -> origin/a"), "* [new branch] a -> origin/a");
    }
}
