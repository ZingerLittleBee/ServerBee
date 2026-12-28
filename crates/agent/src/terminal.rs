use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use portable_pty::{CommandBuilder, NativePtySystem, PtySize, PtySystem};
use serverbee_common::constants::{CAP_TERMINAL, MAX_TERMINAL_SESSIONS};
use tokio::sync::mpsc;

use crate::capability_grants::CapabilityAuthority;

/// Message sent from terminal sessions back to the reporter.
pub enum TerminalEvent {
    Output { session_id: String, data: String },
    Started { session_id: String },
    Error { session_id: String, error: String },
    Exited { session_id: String },
}

struct PtySession {
    input_tx: mpsc::Sender<Vec<u8>>,
    master: Box<dyn portable_pty::MasterPty + Send>,
    reader_handle: tokio::task::JoinHandle<()>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
}

/// A shell fixture and its actual top-level PTY child, scoped to one reporter.
/// No process environment or production shell selection is changed.
#[cfg(test)]
#[derive(Clone)]
pub(crate) struct TerminalTestShell {
    pub executable: &'static str,
    pub child_pid: Arc<std::sync::atomic::AtomicU32>,
}

/// Manages PTY terminal sessions on the agent.
pub struct TerminalManager {
    sessions: HashMap<String, PtySession>,
    event_tx: mpsc::Sender<TerminalEvent>,
    capabilities: Arc<CapabilityAuthority>,
    #[cfg(test)]
    test_shell: Option<TerminalTestShell>,
}

impl TerminalManager {
    pub fn new(
        event_tx: mpsc::Sender<TerminalEvent>,
        capabilities: Arc<CapabilityAuthority>,
    ) -> Self {
        Self {
            sessions: HashMap::new(),
            event_tx,
            capabilities,
            #[cfg(test)]
            test_shell: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn set_test_shell(&mut self, shell: TerminalTestShell) {
        self.test_shell = Some(shell);
    }

    /// Open a new terminal session with the given dimensions.
    pub fn open(&mut self, session_id: String, rows: u16, cols: u16) {
        if !self.capabilities.has(CAP_TERMINAL) {
            tracing::warn!("Terminal denied: capability disabled (session={session_id})");
            let tx = self.event_tx.clone();
            let sid = session_id;
            tokio::spawn(async move {
                let _ = tx
                    .send(TerminalEvent::Error {
                        session_id: sid,
                        error: "Terminal capability is disabled".to_string(),
                    })
                    .await;
            });
            return;
        }

        if self.sessions.len() >= MAX_TERMINAL_SESSIONS {
            let tx = self.event_tx.clone();
            let sid = session_id.clone();
            tokio::spawn(async move {
                let _ = tx
                    .send(TerminalEvent::Error {
                        session_id: sid,
                        error: format!("Max terminal sessions ({MAX_TERMINAL_SESSIONS}) reached"),
                    })
                    .await;
            });
            return;
        }

        if self.sessions.contains_key(&session_id) {
            tracing::warn!("Terminal session {session_id} already exists");
            return;
        }

        let pty_system = NativePtySystem::default();
        let pair = match pty_system.openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        }) {
            Ok(p) => p,
            Err(e) => {
                let tx = self.event_tx.clone();
                let sid = session_id.clone();
                tokio::spawn(async move {
                    let _ = tx
                        .send(TerminalEvent::Error {
                            session_id: sid,
                            error: format!("Failed to open PTY: {e}"),
                        })
                        .await;
                });
                return;
            }
        };

        // Determine the user's shell
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string());
        #[cfg(test)]
        let shell = self
            .test_shell
            .as_ref()
            .map_or(shell, |fixture| fixture.executable.to_string());
        let mut cmd = CommandBuilder::new(&shell);
        cmd.env("TERM", "xterm-256color");
        #[cfg(test)]
        if self.test_shell.is_some() {
            // Keep startup scripts out of the controlled fixture's child only.
            cmd.env("ENV", "");
            cmd.env("BASH_ENV", "");
        }

        let child = match pair.slave.spawn_command(cmd) {
            Ok(c) => c,
            Err(e) => {
                let tx = self.event_tx.clone();
                let sid = session_id.clone();
                tokio::spawn(async move {
                    let _ = tx
                        .send(TerminalEvent::Error {
                            session_id: sid,
                            error: format!("Failed to spawn shell: {e}"),
                        })
                        .await;
                });
                return;
            }
        };
        drop(pair.slave);

        let PtyIoHandles {
            writer,
            reader,
            child,
        } = match setup_pty_io_or_cleanup(&*pair.master, child, &session_id) {
            Ok(handles) => handles,
            Err(error) => {
                drop(pair.master);
                let tx = self.event_tx.clone();
                let sid = session_id;
                tokio::spawn(async move {
                    let _ = tx
                        .send(TerminalEvent::Error {
                            session_id: sid,
                            error,
                        })
                        .await;
                });
                return;
            }
        };

        let (input_tx, mut input_rx) = mpsc::channel::<Vec<u8>>(256);
        let write_sid = session_id.clone();
        let mut pty_writer = writer;
        tokio::task::spawn_blocking(move || {
            while let Some(data) = input_rx.blocking_recv() {
                if let Err(e) = pty_writer.write_all(&data) {
                    tracing::error!("Failed to write to PTY {write_sid}: {e}");
                    break;
                }
            }
        });

        let tx = self.event_tx.clone();
        let sid = session_id.clone();
        let reader_handle = tokio::task::spawn_blocking(move || {
            read_pty_output(reader, &sid, &tx);
        });

        self.sessions.insert(
            session_id.clone(),
            PtySession {
                input_tx,
                master: pair.master,
                reader_handle,
                child,
            },
        );

        #[cfg(test)]
        if let Some(fixture) = &self.test_shell
            && let Some(session) = self.sessions.get(&session_id)
        {
            fixture.child_pid.store(
                session.child.process_id().unwrap_or_default(),
                std::sync::atomic::Ordering::SeqCst,
            );
        }

        // Notify that session started
        let tx = self.event_tx.clone();
        let sid = session_id;
        tokio::spawn(async move {
            let _ = tx.send(TerminalEvent::Started { session_id: sid }).await;
        });
    }

    /// Write input data (base64 encoded) to a terminal session.
    pub fn write_input(&mut self, session_id: &str, data_b64: &str) {
        let session = match self.sessions.get_mut(session_id) {
            Some(s) => s,
            None => {
                tracing::warn!("Terminal session {session_id} not found for input");
                return;
            }
        };

        let data = match BASE64.decode(data_b64) {
            Ok(d) => d,
            Err(e) => {
                tracing::warn!("Invalid base64 terminal input: {e}");
                return;
            }
        };

        match session.input_tx.try_send(data) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                tracing::warn!("Terminal input buffer full for {session_id}; dropping chunk");
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                tracing::error!("PTY writer closed for {session_id}");
                self.close(session_id);
            }
        }
    }

    pub fn resize(&mut self, session_id: &str, rows: u16, cols: u16) {
        let session = match self.sessions.get_mut(session_id) {
            Some(s) => s,
            None => {
                tracing::warn!("Terminal session {session_id} not found for resize");
                return;
            }
        };

        if let Err(e) = session.master.resize(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        }) {
            tracing::warn!("Failed to resize PTY {session_id}: {e}");
        }
    }

    pub fn close(&mut self, session_id: &str) {
        if let Some(session) = self.sessions.remove(session_id) {
            session.reader_handle.abort();
            drop(session.input_tx);
            drop(session.master);
            kill_and_reap_child(session.child, session_id.to_string());
            tracing::debug!("Closed terminal session {session_id}");
        }
    }

    pub fn close_all(&mut self) -> Vec<String> {
        let ids: Vec<String> = self.sessions.keys().cloned().collect();
        for id in &ids {
            self.close(id);
        }
        ids
    }
}

impl Drop for TerminalManager {
    fn drop(&mut self) {
        self.close_all();
    }
}

struct PtyIoHandles {
    writer: Box<dyn Write + Send>,
    reader: Box<dyn Read + Send>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
}

/// Obtain PTY writer and reader handles, killing and reaping `child` if either
/// setup step fails so an orphaned shell process is never leaked.
fn setup_pty_io_or_cleanup(
    master: &dyn portable_pty::MasterPty,
    child: Box<dyn portable_pty::Child + Send + Sync>,
    session_id: &str,
) -> Result<PtyIoHandles, String> {
    let writer = match master.take_writer() {
        Ok(w) => w,
        Err(e) => {
            kill_and_reap_child(child, session_id.to_string());
            return Err(format!("Failed to take PTY writer: {e}"));
        }
    };
    let reader = match master.try_clone_reader() {
        Ok(r) => r,
        Err(e) => {
            drop(writer);
            kill_and_reap_child(child, session_id.to_string());
            return Err(format!("Failed to clone PTY reader: {e}"));
        }
    };
    Ok(PtyIoHandles {
        writer,
        reader,
        child,
    })
}

/// Signal and reap a PTY child without running blocking `child.wait()` on a
/// Tokio async worker thread.
fn kill_and_reap_child(mut child: Box<dyn portable_pty::Child + Send + Sync>, session_id: String) {
    if let Err(e) = child.kill() {
        tracing::debug!("Failed to kill terminal child {session_id}: {e}");
    }
    match child.try_wait() {
        Ok(Some(_)) => return,
        Ok(None) => {}
        Err(e) => {
            tracing::debug!("Failed to poll terminal child {session_id}: {e}");
        }
    }
    let reap = move || {
        if let Err(e) = child.wait() {
            tracing::debug!("Failed to reap terminal child {session_id}: {e}");
        }
    };
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn_blocking(reap);
    } else if let Err(e) = std::thread::Builder::new()
        .name("pty-reap".into())
        .spawn(reap)
    {
        tracing::debug!("Failed to spawn reaper thread: {e}");
    }
}

/// Blocking function that reads PTY output and sends it as events.
fn read_pty_output(
    mut reader: Box<dyn Read + Send>,
    session_id: &str,
    tx: &mpsc::Sender<TerminalEvent>,
) {
    let mut buf = [0u8; 4096];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => {
                // PTY closed (child exited)
                let _ = tx.blocking_send(TerminalEvent::Exited {
                    session_id: session_id.to_string(),
                });
                break;
            }
            Ok(n) => {
                let data = BASE64.encode(&buf[..n]);
                if tx
                    .blocking_send(TerminalEvent::Output {
                        session_id: session_id.to_string(),
                        data,
                    })
                    .is_err()
                {
                    // Channel closed
                    break;
                }
            }
            Err(e) => {
                tracing::debug!("PTY read error for session {session_id}: {e}");
                let _ = tx.blocking_send(TerminalEvent::Exited {
                    session_id: session_id.to_string(),
                });
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    

    fn pid_alive(pid: u32) -> bool {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    /// Drain the event channel until an event matching `pred` is received, or
    /// the bounded timeout elapses. Non-matching events (e.g. PTY `Output`
    /// noise from a freshly spawned shell) are skipped so assertions stay
    /// resilient to timing. Panics with `msg` on timeout.
    async fn wait_for_event<F>(
        rx: &mut mpsc::Receiver<TerminalEvent>,
        mut pred: F,
        msg: &str,
    ) -> TerminalEvent
    where
        F: FnMut(&TerminalEvent) -> bool,
    {
        let deadline = std::time::Duration::from_secs(5);
        loop {
            match tokio::time::timeout(deadline, rx.recv()).await {
                Ok(Some(ev)) if pred(&ev) => return ev,
                // Skip non-matching events and keep waiting (within the bound).
                Ok(Some(_)) => {}
                Ok(None) => panic!("event channel closed unexpectedly: {msg}"),
                Err(_) => panic!("timed out waiting for event: {msg}"),
            }
        }
    }

    /// Opening the same session id twice is a no-op for the second call: the
    /// existing session is preserved and no new event is required.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn open_duplicate_session_id_is_noop() {
        let (tx, mut rx) = mpsc::channel(64);
        let caps = CapabilityAuthority::fixed(CAP_TERMINAL);
        let mut mgr = TerminalManager::new(tx, caps);

        let sid = "dup".to_string();
        mgr.open(sid.clone(), 24, 80);
        wait_for_event(
            &mut rx,
            |ev| matches!(ev, TerminalEvent::Started { .. }),
            "first started event",
        )
        .await;

        let pid_before = mgr
            .sessions
            .get(&sid)
            .expect("session exists")
            .child
            .process_id();

        // Second open with the same id: should hit the `contains_key` guard and
        // return early without replacing the session.
        mgr.open(sid.clone(), 30, 100);

        let pid_after = mgr
            .sessions
            .get(&sid)
            .expect("session still exists")
            .child
            .process_id();
        assert_eq!(
            pid_before, pid_after,
            "duplicate open must not replace the existing session's child"
        );
        assert_eq!(mgr.sessions.len(), 1, "still exactly one session");

        mgr.close(&sid);
    }

    /// Writing invalid base64 is a no-op: it must not panic and must not close
    /// the session.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn write_input_invalid_base64_is_noop() {
        let (tx, mut rx) = mpsc::channel(64);
        let caps = CapabilityAuthority::fixed(CAP_TERMINAL);
        let mut mgr = TerminalManager::new(tx, caps);

        let sid = "bad-b64".to_string();
        mgr.open(sid.clone(), 24, 80);
        wait_for_event(
            &mut rx,
            |ev| matches!(ev, TerminalEvent::Started { .. }),
            "started event",
        )
        .await;

        // "!!!" is not valid base64; should hit the decode error branch.
        mgr.write_input(&sid, "!!!not-base64!!!");

        assert!(
            mgr.sessions.contains_key(&sid),
            "invalid base64 must not close the session"
        );

        mgr.close(&sid);
    }

    /// Resizing a live session succeeds (no event, no panic) and keeps it open.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn resize_existing_session_succeeds() {
        let (tx, mut rx) = mpsc::channel(64);
        let caps = CapabilityAuthority::fixed(CAP_TERMINAL);
        let mut mgr = TerminalManager::new(tx, caps);

        let sid = "resize".to_string();
        mgr.open(sid.clone(), 24, 80);
        wait_for_event(
            &mut rx,
            |ev| matches!(ev, TerminalEvent::Started { .. }),
            "started event",
        )
        .await;

        mgr.resize(&sid, 40, 120);
        assert!(
            mgr.sessions.contains_key(&sid),
            "session should remain open after resize"
        );

        mgr.close(&sid);
    }

    /// Resizing an unknown session id must not panic.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn resize_unknown_session_is_noop() {
        let (tx, _rx) = mpsc::channel(64);
        let caps = CapabilityAuthority::fixed(CAP_TERMINAL);
        let mut mgr = TerminalManager::new(tx, caps);

        // Hits the `None` branch of get_mut in resize().
        mgr.resize("nope", 40, 120);
        assert!(mgr.sessions.is_empty());
    }

    /// close_all returns the ids that were open and tears every session down,
    /// reaping their children.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn close_all_returns_ids_and_clears_sessions() {
        let (tx, mut rx) = mpsc::channel(128);
        let caps = CapabilityAuthority::fixed(CAP_TERMINAL);
        let mut mgr = TerminalManager::new(tx, caps);

        let ids = ["a", "b"];
        let mut pids = Vec::new();
        for id in ids {
            mgr.open(id.to_string(), 24, 80);
            wait_for_event(
                &mut rx,
                |ev| matches!(ev, TerminalEvent::Started { .. }),
                "started event",
            )
            .await;
            let pid = mgr
                .sessions
                .get(id)
                .expect("session exists")
                .child
                .process_id()
                .expect("shell has a pid");
            pids.push(pid);
        }
        assert_eq!(mgr.sessions.len(), 2);

        let mut returned = mgr.close_all();
        returned.sort();
        assert_eq!(returned, vec!["a".to_string(), "b".to_string()]);
        assert!(
            mgr.sessions.is_empty(),
            "close_all must remove every session"
        );

        // Children should be killed and reaped.
        for pid in pids {
            let mut reaped = false;
            for _ in 0..50 {
                if !pid_alive(pid) {
                    reaped = true;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            assert!(reaped, "child {pid} must be reaped by close_all()");
        }
    }

    /// close_all on an empty manager returns an empty vec.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn close_all_empty_returns_empty() {
        let (tx, _rx) = mpsc::channel(64);
        let caps = CapabilityAuthority::fixed(CAP_TERMINAL);
        let mut mgr = TerminalManager::new(tx, caps);

        assert!(mgr.close_all().is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn close_reaps_child_process() {
        let (tx, _rx) = mpsc::channel(64);
        let caps = CapabilityAuthority::fixed(CAP_TERMINAL);
        let mut mgr = TerminalManager::new(tx, caps);

        let sid = "reap-test".to_string();
        mgr.open(sid.clone(), 24, 80);

        let pid = mgr
            .sessions
            .get(&sid)
            .expect("session should exist after open")
            .child
            .process_id()
            .expect("spawned shell should have a pid");

        assert!(
            pid_alive(pid),
            "shell process {pid} should be running while the session is open"
        );

        mgr.close(&sid);

        assert!(
            !mgr.sessions.contains_key(&sid),
            "session should be removed from the manager after close()"
        );

        // close() kills and reaps the child; allow a brief window for the OS
        // to finish tearing the process down before asserting it is gone.
        let mut reaped = false;
        for _ in 0..50 {
            if !pid_alive(pid) {
                reaped = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(
            reaped,
            "child process {pid} must be killed and reaped by close(), not left orphaned"
        );
    }

    /// The capability is re-read from the authority on every `open()` call:
    /// revoking CAP_TERMINAL after construction (e.g. capability revocation)
    /// must deny a subsequent open without spawning a PTY.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn open_respects_runtime_capability_revocation() {
        let (tx, mut rx) = mpsc::channel(64);
        let caps = CapabilityAuthority::fixed(CAP_TERMINAL);
        let mut mgr = TerminalManager::new(tx, Arc::clone(&caps));

        // Revoke the terminal capability through the shared authority before opening.
        caps.set_effective_for_test(0);

        let sid = "revoked".to_string();
        mgr.open(sid.clone(), 24, 80);

        assert!(
            mgr.sessions.is_empty(),
            "open after revocation must not create a session"
        );

        let ev = wait_for_event(
            &mut rx,
            |ev| matches!(ev, TerminalEvent::Error { .. }),
            "error after runtime capability revocation",
        )
        .await;
        match ev {
            TerminalEvent::Error { session_id, error } => {
                assert_eq!(session_id, sid);
                assert!(error.contains("disabled"));
            }
            _ => unreachable!(),
        }
    }

    /// A reader that always fails, standing in for a PTY master whose slave
    /// side went away (EIO on Linux).
    struct FailingReader;

    impl Read for FailingReader {
        fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("pty gone"))
        }
    }

    /// Run `body` on a helper thread and panic if it has not finished within
    /// `secs`. `read_pty_output` blocks, so a regression that fails to break
    /// out of the loop would otherwise hang the whole test run.
    fn run_with_timeout<F>(secs: u64, body: F)
    where
        F: FnOnce() + Send + 'static,
    {
        let handle = std::thread::spawn(body);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
        while !handle.is_finished() {
            assert!(
                std::time::Instant::now() < deadline,
                "read_pty_output did not return within {secs}s"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        handle.join().expect("reader thread panicked");
    }

    /// A read error terminates the loop and still reports the session as
    /// exited, so the server side is not left with a dangling session.
    #[test]
    fn read_pty_output_emits_exited_on_read_error() {
        let (tx, mut rx) = mpsc::channel(8);
        run_with_timeout(5, move || {
            read_pty_output(Box::new(FailingReader), "err-session", &tx);
        });

        let ev = rx.blocking_recv().expect("exited event");
        assert!(
            matches!(ev, TerminalEvent::Exited { ref session_id } if session_id == "err-session"),
            "expected an Exited event for the failed reader"
        );
        assert!(
            rx.blocking_recv().is_none(),
            "the reader should have dropped the sender and stopped"
        );
    }

    /// Once the receiving end is gone there is nobody left to serve, so the
    /// blocking reader must return instead of spinning on the PTY.
    #[test]
    fn read_pty_output_stops_when_channel_closed() {
        let (tx, rx) = mpsc::channel::<TerminalEvent>(8);
        drop(rx);
        run_with_timeout(5, move || {
            let reader = std::io::Cursor::new(b"hi".to_vec());
            read_pty_output(Box::new(reader), "closed-session", &tx);
        });
    }

    // ── Wave C regression tests (RCA3-BUG-005 & RCA3-BUG-006) ────────────────

    struct FailingMasterPty {
        fail_writer: bool,
        fail_reader: bool,
    }

    impl portable_pty::MasterPty for FailingMasterPty {
        fn resize(&self, _size: PtySize) -> anyhow::Result<()> {
            Ok(())
        }

        fn get_size(&self) -> anyhow::Result<PtySize> {
            Ok(PtySize::default())
        }

        fn try_clone_reader(&self) -> anyhow::Result<Box<dyn Read + Send>> {
            if self.fail_reader {
                anyhow::bail!("simulated reader failure")
            } else {
                Ok(Box::new(std::io::empty()))
            }
        }

        fn take_writer(&self) -> anyhow::Result<Box<dyn Write + Send>> {
            if self.fail_writer {
                anyhow::bail!("simulated writer failure")
            } else {
                Ok(Box::new(std::io::sink()))
            }
        }

        #[cfg(unix)]
        fn process_group_leader(&self) -> Option<libc::pid_t> {
            None
        }

        #[cfg(unix)]
        fn as_raw_fd(&self) -> Option<std::os::unix::io::RawFd> {
            None
        }
    }

    #[derive(Debug)]
    struct BlockingWaitChild {
        killed: Arc<std::sync::atomic::AtomicBool>,
        reaped: Arc<std::sync::atomic::AtomicBool>,
        unblock_rx: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    }

    #[derive(Debug)]
    struct MockChildKiller {
        killed: Arc<std::sync::atomic::AtomicBool>,
    }

    impl portable_pty::ChildKiller for MockChildKiller {
        fn kill(&mut self) -> std::io::Result<()> {
            self.killed.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }

        fn clone_killer(&self) -> Box<dyn portable_pty::ChildKiller + Send + Sync> {
            Box::new(Self {
                killed: Arc::clone(&self.killed),
            })
        }
    }

    impl portable_pty::ChildKiller for BlockingWaitChild {
        fn kill(&mut self) -> std::io::Result<()> {
            self.killed.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }

        fn clone_killer(&self) -> Box<dyn portable_pty::ChildKiller + Send + Sync> {
            Box::new(MockChildKiller {
                killed: Arc::clone(&self.killed),
            })
        }
    }

    impl portable_pty::Child for BlockingWaitChild {
        fn try_wait(&mut self) -> std::io::Result<Option<portable_pty::ExitStatus>> {
            Ok(None)
        }

        fn wait(&mut self) -> std::io::Result<portable_pty::ExitStatus> {
            if let Some(rx) = self.unblock_rx.lock().unwrap().take() {
                let _ = rx.recv();
            }
            self.reaped.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(portable_pty::ExitStatus::with_exit_code(0))
        }

        fn process_id(&self) -> Option<u32> {
            None
        }
    }

    /// RCA3-BUG-005: Failing `take_writer()` or `try_clone_reader()` after
    /// spawning the shell must kill and reap the child rather than leaking it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn setup_pty_io_failure_kills_and_reaps_spawned_child() {
        for (fail_writer, fail_reader, expected_err) in [
            (true, false, "Failed to take PTY writer"),
            (false, true, "Failed to clone PTY reader"),
        ] {
            let pty_system = NativePtySystem::default();
            let pair = pty_system
                .openpty(PtySize {
                    rows: 24,
                    cols: 80,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .unwrap();
            let mut cmd = CommandBuilder::new("/bin/sh");
            cmd.args(["-c", "sleep 60"]);
            let child = pair.slave.spawn_command(cmd).unwrap();
            let pid = child.process_id().expect("spawned child has pid");
            drop(pair.slave);
            drop(pair.master);

            assert!(pid_alive(pid), "child {pid} must be alive before failure");

            let failing_master = FailingMasterPty {
                fail_writer,
                fail_reader,
            };
            let err = match setup_pty_io_or_cleanup(&failing_master, child, "fail-io") {
                Ok(_) => panic!("expected setup failure"),
                Err(e) => e,
            };
            assert!(
                err.contains(expected_err),
                "expected '{expected_err}', got: {err}"
            );

            let mut reaped = false;
            for _ in 0..50 {
                if !pid_alive(pid) {
                    reaped = true;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            assert!(
                reaped,
                "child {pid} must be killed and reaped when PTY I/O setup fails"
            );
        }
    }

    /// RCA3-BUG-006: `TerminalManager::close()` must not execute blocking
    /// `child.wait()` synchronously on the Tokio async executor thread.
    #[tokio::test(flavor = "current_thread")]
    async fn close_does_not_block_tokio_event_loop_on_child_wait() {
        let (tx, _rx) = mpsc::channel(8);
        let caps = CapabilityAuthority::fixed(CAP_TERMINAL);
        let mut mgr = TerminalManager::new(tx, caps);

        let killed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let reaped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (unblock_tx, unblock_rx) = std::sync::mpsc::channel();

        let (input_tx, _input_rx) = mpsc::channel(1);
        let reader_handle = tokio::spawn(async {});
        mgr.sessions.insert(
            "slow-reap".to_string(),
            PtySession {
                input_tx,
                master: Box::new(FailingMasterPty {
                    fail_writer: false,
                    fail_reader: false,
                }),
                reader_handle,
                child: Box::new(BlockingWaitChild {
                    killed: Arc::clone(&killed),
                    reaped: Arc::clone(&reaped),
                    unblock_rx: std::sync::Mutex::new(Some(unblock_rx)),
                }),
            },
        );

        // If close() called child.wait() synchronously, this call would
        // deadlock because unblock_tx is only sent AFTER close() returns.
        mgr.close("slow-reap");
        assert!(
            killed.load(std::sync::atomic::Ordering::SeqCst),
            "child.kill() must be called immediately on close()"
        );
        assert!(
            !reaped.load(std::sync::atomic::Ordering::SeqCst),
            "blocking wait() must run asynchronously off the event loop"
        );

        // Release the blocking wait() and confirm the background reaper completes.
        unblock_tx.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while !reaped.load(std::sync::atomic::Ordering::SeqCst) {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("background reaper must finish child.wait()");
    }
}
