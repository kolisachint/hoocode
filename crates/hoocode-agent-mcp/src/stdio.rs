//! The stdio transport: a child process that speaks MCP on its stdin and stdout.
//!
//! rmcp's own child-process transport reads lines with no length limit, so one
//! line from a broken or hostile server could be buffered whole. This module
//! builds the transport from rmcp's async read/write transport and puts a
//! [`LineLimit`] reader under it. The reader fails as soon as a line passes
//! [`MAX_STDIO_LINE_BYTES`], before that line is held in memory. A failed read
//! ends the connection; the client then starts the server again on the next
//! request.

use std::collections::BTreeMap;
use std::future::Future;
use std::io;
use std::path::Path;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use rmcp::service::{RxJsonRpcMessage, TxJsonRpcMessage};
use rmcp::transport::async_rw::AsyncRwTransport;
use rmcp::transport::Transport;
use rmcp::RoleClient;
use tokio::io::{AsyncRead, AsyncReadExt, ReadBuf};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio_util::sync::CancellationToken;

/// Largest stdio message (one line of JSON), in bytes, without its newline.
pub const MAX_STDIO_LINE_BYTES: usize = 32 * 1024 * 1024;
/// How long a server may take to exit after its stdin closes, before it is killed.
const EXIT_GRACE: Duration = Duration::from_secs(3);

/// An `AsyncRead` that fails once one line (the bytes since the last `\n`)
/// is longer than `limit`. The check runs on each chunk as it is read, so the
/// reader never hands on more than one chunk past the limit.
pub struct LineLimit<R> {
    inner: R,
    limit: usize,
    /// Bytes read since the last newline.
    run: usize,
}

impl<R> LineLimit<R> {
    pub fn new(inner: R, limit: usize) -> Self {
        Self {
            inner,
            limit,
            run: 0,
        }
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for LineLimit<R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        match Pin::new(&mut self.inner).poll_read(cx, buf) {
            Poll::Ready(Ok(())) => {
                let fresh = &buf.filled()[before..];
                match fresh.iter().rposition(|&byte| byte == b'\n') {
                    Some(at) => self.run = fresh.len() - at - 1,
                    None => self.run += fresh.len(),
                }
                if self.run > self.limit {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("MCP stdio message exceeds {} bytes", self.limit),
                    )));
                }
                Poll::Ready(Ok(()))
            }
            other => other,
        }
    }
}

/// The client side of a child process's stdio. Dropping it kills the child
/// (`kill_on_drop`), so a client that goes away never leaves a server behind.
pub struct StdioTransport {
    inner: AsyncRwTransport<RoleClient, LineLimit<ChildStdout>, ChildStdin>,
    child: Option<Child>,
}

/// How much of a server's stderr is kept: enough for its last words.
const STDERR_TAIL_BYTES: usize = 8 * 1024;
/// How long a failed start waits for the rest of the server's stderr.
const STDERR_GRACE: Duration = Duration::from_millis(500);
/// Most characters of a server's last words in an error.
const MAX_SAID_CHARS: usize = 300;

/// The end of what a server wrote on its stderr, which says why it stopped.
#[derive(Clone, Default)]
pub(crate) struct StderrTail {
    shared: Arc<StderrShared>,
}

#[derive(Default)]
struct StderrShared {
    tail: Mutex<Vec<u8>>,
    ended: CancellationToken,
}

impl StderrTail {
    /// Reads `stderr` to its end in the background, so the server never blocks on a full pipe.
    fn follow(&self, mut stderr: ChildStderr) {
        let shared = self.shared.clone();
        tokio::spawn(async move {
            let mut chunk = [0u8; 4096];
            while let Ok(read @ 1..) = stderr.read(&mut chunk).await {
                let mut tail = shared.tail.lock().unwrap_or_else(|e| e.into_inner());
                tail.extend_from_slice(&chunk[..read]);
                let extra = tail.len().saturating_sub(STDERR_TAIL_BYTES);
                tail.drain(..extra);
            }
            shared.ended.cancel();
        });
    }

    /// The line that best says why the server stopped, once its stderr has ended (or after a
    /// short wait).
    pub(crate) async fn last_words(&self) -> Option<String> {
        let _ = tokio::time::timeout(STDERR_GRACE, self.shared.ended.cancelled()).await;
        let tail = self.shared.tail.lock().unwrap_or_else(|e| e.into_inner());
        telling_line(&String::from_utf8_lossy(&tail))
    }
}

/// The line of `text` that names the error: the first one of npm's, else the last that speaks of
/// an error, else the last one.
fn telling_line(text: &str) -> Option<String> {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| {
            !line.is_empty() && !line.starts_with("at ") && !line.starts_with("Node.js v")
        })
        .collect();
    let npm = |line: &&&str| {
        let line = line.to_ascii_lowercase();
        (line.starts_with("npm error ") || line.starts_with("npm err! "))
            && !line.contains("error code ")
            && !line.contains("err! code ")
    };
    let line = lines
        .iter()
        .find(npm)
        .or_else(|| {
            lines
                .iter()
                .rfind(|line| line.to_ascii_lowercase().contains("error"))
        })
        .or(lines.last())?;
    // Control characters (a server may color its output) never reach the screen.
    let plain: String = strip_escapes(line);
    let mut said: String = plain.chars().take(MAX_SAID_CHARS).collect();
    if said.len() < plain.len() {
        said.push('…');
    }
    Some(said)
}

/// `line` without terminal escape sequences and other control characters.
fn strip_escapes(line: &str) -> String {
    let mut plain = String::new();
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.next() == Some('[') {
                chars.by_ref().find(|c| ('@'..='~').contains(c));
            }
        } else if !c.is_control() {
            plain.push(c);
        }
    }
    plain
}

/// Starts `command` with `args`, `env` and `cwd`. Its stdin and stdout carry
/// MCP; the end of its stderr is kept in `said`, and never reaches the terminal.
pub(crate) fn spawn(
    command: &str,
    args: &[String],
    env: &BTreeMap<String, String>,
    cwd: Option<&Path>,
    said: &StderrTail,
) -> io::Result<StdioTransport> {
    let mut process = Command::new(command);
    process
        .args(args)
        .envs(env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(dir) = cwd {
        process.current_dir(dir);
    }
    // No controlling terminal: a server (or a shell wrapper around it) cannot
    // take the terminal's foreground from hoocode and stop the TUI.
    hoocode_runtime::spawn_in_new_session(process.as_std_mut());
    let mut child = process.spawn()?;
    if let Some(stderr) = child.stderr.take() {
        said.follow(stderr);
    }
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("the child's stdin was not piped"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("the child's stdout was not piped"))?;
    Ok(StdioTransport {
        // rmcp 3.6 drops lines over its own 16 MiB cap and keeps the connection
        // open, so the caller would wait forever. Turn that cap off: `LineLimit`
        // is the limit, and it ends the connection.
        inner: AsyncRwTransport::new_client(LineLimit::new(stdout, MAX_STDIO_LINE_BYTES), stdin)
            .with_max_line_length(usize::MAX),
        child: Some(child),
    })
}

impl Transport<RoleClient> for StdioTransport {
    type Error = io::Error;

    fn send(
        &mut self,
        item: TxJsonRpcMessage<RoleClient>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send + 'static {
        self.inner.send(item)
    }

    fn receive(&mut self) -> impl Future<Output = Option<RxJsonRpcMessage<RoleClient>>> + Send {
        self.inner.receive()
    }

    async fn close(&mut self) -> Result<(), Self::Error> {
        // Closing stdin tells the server to exit. Kill it if it does not.
        let closed = self.inner.close().await;
        if let Some(mut child) = self.child.take() {
            if tokio::time::timeout(EXIT_GRACE, child.wait())
                .await
                .is_err()
            {
                let _ = child.kill().await;
            }
        }
        closed
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)] // test code: #[tokio::test] builds a runtime
mod tests {
    use super::*;

    #[test]
    fn the_line_that_names_the_error_is_kept() {
        let said = |text: &str| telling_line(text);
        assert_eq!(
            said("Traceback (most recent call last):\n  File \"a.py\", line 1\nModuleNotFoundError: No module named 'x'\n").as_deref(),
            Some("ModuleNotFoundError: No module named 'x'")
        );
        assert_eq!(
            said("node:internal/modules:1\nError: Cannot find module 'x'\n    at Function.y (z)\n\nNode.js v22.1.0\n").as_deref(),
            Some("Error: Cannot find module 'x'")
        );
        assert_eq!(
            said("npm error code E404\nnpm error 404 Not Found - GET https://registry/x\nnpm error A complete log of this run can be found in: y\n").as_deref(),
            Some("npm error 404 Not Found - GET https://registry/x")
        );
        assert_eq!(
            said("\u{1b}[31mno token\u{1b}[0m\n").as_deref(),
            Some("no token")
        );
        assert_eq!(said(" \n"), None);
    }

    #[tokio::test]
    async fn lines_under_the_limit_pass_and_long_runs_fail() {
        let limit = 64;
        // Two short lines, then one line over the limit with no newline.
        let mut data = b"short\nalso short\n".to_vec();
        data.extend(std::iter::repeat_n(b'x', limit + 1));
        let mut reader = LineLimit::new(&data[..], limit);
        let mut out = Vec::new();
        let mut chunk = [0u8; 7];
        let err = loop {
            match reader.read(&mut chunk).await {
                Ok(0) => panic!("the reader reached EOF before the limit"),
                Ok(n) => out.extend_from_slice(&chunk[..n]),
                Err(e) => break e,
            }
        };
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(out.starts_with(b"short\nalso short\n"));
        // The failing read stopped the stream before the whole run was read.
        assert!(out.len() < data.len());
    }

    #[tokio::test]
    async fn a_line_exactly_at_the_limit_passes() {
        let limit = 16;
        let mut data = vec![b'a'; limit];
        data.push(b'\n');
        let mut reader = LineLimit::new(&data[..], limit);
        let mut out = Vec::new();
        reader.read_to_end(&mut out).await.unwrap();
        assert_eq!(out, data);
    }
}
