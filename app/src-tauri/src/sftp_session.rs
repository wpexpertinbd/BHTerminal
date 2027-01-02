//! One live SFTP session per host.
//!
//! Per host, not per tab, and kept alive: the Swift build originally tore the
//! channel down and rebuilt it on every tab switch, so the file pane spent its
//! time reconnecting and forgot which directory you were in.
//!
//! The channel runs over `ssh -s … sftp`, which reuses the terminal's
//! authenticated connection where the platform supports multiplexing. On
//! Windows OpenSSH has no ControlMaster, so this authenticates separately —
//! the stored secret makes that invisible, but it IS a second connection.
//!
//! ⚠️ Where there IS a shared connection, a host that needs a PASSWORD must
//! never be dialled by the file pane itself: the channel runs without a tty
//! (BatchMode), so every such attempt is a guaranteed failed login. Retried
//! once every 1.2 s while someone typed a password next door, that was ~35
//! failed logins in 45 s — enough to trip fail2ban ("Connection closed by …")
//! — and after the 45 s the pane gave up for good. So the pane WAITS for the
//! terminal's connection instead (`wait_for_master`), asking the local control
//! socket, which costs the server nothing.

use bhterm_core::sftp::{self, DirEntry, SftpClient, SftpError};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size: Option<u64>,
    pub permissions: Option<u32>,
    pub mtime: Option<u32>,
}

impl From<&DirEntry> for Entry {
    fn from(e: &DirEntry) -> Self {
        Entry {
            name: e.filename.clone(),
            is_dir: e.attributes.is_dir(),
            is_symlink: e.attributes.is_symlink(),
            size: e.attributes.size,
            permissions: e.attributes.permissions,
            mtime: e.attributes.mtime,
        }
    }
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Listing {
    pub path: String,
    /// The directory the session logged into — what a window title's "~"
    /// expands against, since only the remote knows its own home.
    pub home: String,
    pub entries: Vec<Entry>,
}

pub struct SftpSession {
    client: Mutex<SftpClient<ChildStdout, ChildStdin>>,
    child: Mutex<Child>,
    home: String,
    /// How this session was opened, so a dead one can be rebuilt without
    /// asking the UI to start again.
    program: String,
    args: Vec<String>,
    /// Environment the ssh was started with — on Windows the askpass hand-over
    /// of a saved password. Kept so a dropped connection can be rebuilt; it
    /// lives only as long as the session, in the same process memory that
    /// already holds the whole vault.
    env: Vec<(String, String)>,
}

impl SftpSession {
    /// Whether the ssh behind this session is still running. A child that has
    /// exited leaves every later call failing on a closed pipe — on Windows
    /// literally "The pipe is being closed. (os error 232)".
    fn is_alive(&self) -> bool {
        match self.child.lock() {
            Ok(mut child) => matches!(child.try_wait(), Ok(None)),
            Err(_) => false,
        }
    }

    fn list(&self, path: &str) -> Result<Listing, String> {
        let mut client = self.client.lock().unwrap();
        let resolved = client.realpath(path).map_err(stringify)?;
        let mut entries: Vec<Entry> =
            client.list_dir(&resolved).map_err(stringify)?.iter().map(Entry::from).collect();
        // Directories first, then case-insensitive by name — the order people
        // expect from a file browser.
        entries.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Ok(Listing { path: resolved, home: self.home.clone(), entries })
    }
}

fn stringify(e: SftpError) -> String {
    e.to_string()
}

/// `base`, plus the last thing ssh said, when it said something useful.
///
/// Control sequences and the harmless "Permanently added … to known hosts"
/// notice are dropped, and the result is capped — this lands in a status line.
fn with_ssh_said(base: String, said: &Mutex<String>) -> String {
    let raw = said.lock().map(|g| g.clone()).unwrap_or_default();
    let clean = bhterm_core::prompt::strip_ansi(&raw).replace('\r', "");
    let lines: Vec<&str> = clean
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("Warning: Permanently added"))
        .collect();
    if lines.is_empty() {
        return base;
    }
    let tail = lines[lines.len().saturating_sub(2)..].join(" ");
    let short: String = tail.chars().take(240).collect();
    format!("{base} — ssh said: {short}")
}

/// Why one attempt to open the channel failed, as far as trying again goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// It may pass: the server is not reachable yet, or its key is unknown and
    /// someone may be typing "yes" next door.
    MayPass,
    /// The saved host key no longer matches. Only the user can settle that.
    HostKeyChanged,
    /// The server answered and turned the login down. Nothing typed next door
    /// changes that for THIS ssh, and each further attempt is one more failed
    /// login in the server's log — enough of them and it blocks the address.
    Refused,
    /// The login worked, but the server offers no file transfer.
    NoSftp,
}

impl Why {
    /// Asked of everything ssh said, not of the shortened message: a long name
    /// or a jump host pushes the sentence that decides out of it.
    ///
    /// `logged_in`: ssh got past the login — see `try_open`.
    fn from_ssh(said: &str, logged_in: bool) -> Why {
        // "Host key verification failed." also ends a refusal over a server
        // that was never seen, so that one does not decide.
        if said.contains("has changed and you have requested strict checking") {
            Why::HostKeyChanged
        } else if logged_in || said.contains("subsystem request failed") {
            Why::NoSftp
        } else if said.contains("Permission denied (")
            || said.contains("Too many authentication failures")
            // 14 = no more ways to log in. Other numbers may pass: a server
            // that is restarting says goodbye with 11.
            || said.lines().any(|l| l.starts_with("Received disconnect from") && l.contains(":14: "))
            // ssh explains every failure, unless its own config silences it.
            // Then a refused login looks like this, so it is not repeated.
            || said.trim().is_empty()
        {
            Why::Refused
        } else {
            Why::MayPass
        }
    }
}

#[derive(Debug, Clone)]
pub struct ConnectError {
    pub message: String,
    pub why: Why,
}

impl From<String> for ConnectError {
    fn from(message: String) -> Self {
        ConnectError { message, why: Why::MayPass }
    }
}

impl From<&str> for ConnectError {
    fn from(message: &str) -> Self {
        message.to_string().into()
    }
}

impl From<ConnectError> for String {
    fn from(e: ConnectError) -> Self {
        e.message
    }
}

/// What is known about logging in to one host while it has a terminal open.
#[derive(Default)]
struct Logins {
    /// The attempts that had their turn — see `take_turn`.
    tried: HashSet<String>,
    /// The server's answer, when it turned the login down, and when it did.
    refused: Option<(Instant, ConnectError)>,
}

/// How a program ended, if it does so within `limit`.
fn ended_within(child: &mut Child, limit: Duration) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            Ok(ended) => return ended,
            Err(_) => return None,
        }
    }
}

const PANE_CLOSED: &str = "stopped connecting: the file pane was closed";

/// Hands every wait its own number, so a newer wait for the same host (or an
/// explicit cancel) can tell an older one to stop.
static WAIT_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
pub struct SftpRegistry {
    sessions: Mutex<HashMap<String, Arc<SftpSession>>>,
    /// Hosts whose file pane is waiting for the terminal's connection, and
    /// which wait is the current one. Removing an entry cancels the wait.
    waiting: Mutex<HashMap<String, u64>>,
    logins: Mutex<HashMap<String, Logins>>,
    /// Held during a login, one for each host — see `dial`.
    dialing: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

impl SftpRegistry {
    pub fn existing(&self, host_key: &str) -> Option<Arc<SftpSession>> {
        self.sessions.lock().unwrap().get(host_key).cloned()
    }

    /// Whether the file pane may log in to this host now.
    ///
    /// The pane is built anew each time the user comes back to its tab, and it
    /// connects when it is built. So a server that turned the login down is
    /// asked again only by an `attempt` that had no turn yet — one when a
    /// terminal opens, one when that terminal has reached its shell — or when
    /// the user presses Try again. Otherwise this is its answer from before.
    pub fn take_turn(&self, host_key: &str, attempt: &str, again: bool) -> Result<(), ConnectError> {
        let mut logins = self.logins.lock().unwrap();
        let known = logins.entry(host_key.to_string()).or_default();
        let new = known.tried.insert(attempt.to_string());
        match &known.refused {
            Some((_, answer)) if !new && !again => Err(answer.clone()),
            _ => Ok(()),
        }
    }

    /// Opens the channel.
    ///
    /// With a `timeout` it keeps trying until then, with growing pauses: for a
    /// server that is not reachable yet, or an UNKNOWN host key — someone may
    /// be typing "yes" next door. A ZERO timeout means exactly ONE attempt:
    /// used where the caller has a better plan than retrying
    /// (`wait_for_master`).
    ///
    /// ⚠️ Only what may pass is retried (`Why`), never a login the server turned
    /// down. Up to 2.0.19 a refused key was tried again every 1.2 s for 45 s,
    /// which is enough to get an address blocked.
    ///
    /// The retries also end when the file pane goes away (`cancel_wait`): a
    /// refused terminal closes its file pane, and nothing should keep dialling
    /// the server after that.
    pub fn connect(
        &self,
        host_key: String,
        program: &str,
        args: &[String],
        env: &[(String, String)],
        timeout: Duration,
    ) -> Result<Arc<SftpSession>, ConnectError> {
        if let Some(existing) = self.existing(&host_key) {
            return Ok(existing);
        }

        let deadline = Instant::now() + timeout;
        let ticket = (!timeout.is_zero()).then(|| self.start_wait(&host_key));
        let result = self.keep_trying(&host_key, program, args, env, deadline, ticket);
        if let Some(mine) = ticket {
            self.end_wait(&host_key, mine);
        }
        result
    }

    fn keep_trying(
        &self,
        host_key: &str,
        program: &str,
        args: &[String],
        env: &[(String, String)],
        deadline: Instant,
        ticket: Option<u64>,
    ) -> Result<Arc<SftpSession>, ConnectError> {
        let mut pause = Self::FIRST_PAUSE;
        loop {
            match self.dial(host_key, program, args, env, ticket) {
                Ok(session) => return Ok(session),
                Err(e) if Instant::now() >= deadline || e.why != Why::MayPass => return Err(e),
                Err(_) if !self.wanted(host_key, ticket) => return Err(PANE_CLOSED.into()),
                Err(_) => {}
            }
            // Not past the deadline: the last attempt is made there.
            std::thread::sleep(pause.min(deadline.saturating_duration_since(Instant::now())));
            pause = (pause * 2).min(Self::LONGEST_PAUSE);
        }
    }

    /// One login, and only one at a time for each host: the file pane is built
    /// anew with every change of tab, also while its last login is still on
    /// its way. Whoever had to wait takes that login's session or refusal
    /// instead of asking the server the same question again.
    fn dial(
        &self,
        host_key: &str,
        program: &str,
        args: &[String],
        env: &[(String, String)],
        ticket: Option<u64>,
    ) -> Result<Arc<SftpSession>, ConnectError> {
        let asked = Instant::now();
        let turnstile = self.dialing.lock().unwrap().entry(host_key.to_string()).or_default().clone();
        let _alone = turnstile.lock().unwrap_or_else(|e| e.into_inner());
        if !self.wanted(host_key, ticket) {
            return Err(PANE_CLOSED.into());
        }
        if let Some(existing) = self.existing(host_key) {
            return Ok(existing);
        }
        if let Some((when, answer)) = self.logins.lock().unwrap().get(host_key).and_then(|l| l.refused.as_ref()) {
            if *when >= asked {
                return Err(answer.clone());
            }
        }

        let session = match Self::try_open(program, args, env) {
            Ok(session) => Arc::new(session),
            Err(e) => {
                if matches!(e.why, Why::Refused | Why::NoSftp) {
                    self.logins.lock().unwrap().entry(host_key.to_string()).or_default().refused =
                        Some((Instant::now(), e.clone()));
                }
                return Err(e);
            }
        };
        let mut sessions = self.sessions.lock().unwrap();
        // Closed while this login was under way: kept, it would be an ssh with
        // no terminal and nothing left to end it. Asked with the map locked —
        // `prune` cancels first and looks for sessions second, so one of the
        // two sees it.
        if !self.wanted(host_key, ticket) {
            drop(sessions);
            if let Ok(mut child) = session.child.lock() {
                let _ = child.kill();
                let _ = child.wait();
            }
            return Err(PANE_CLOSED.into());
        }
        sessions.insert(host_key.to_string(), session.clone());
        drop(sessions);
        self.logins.lock().unwrap().remove(host_key);
        Ok(session)
    }

    /// Whether anyone still waits for this login. Without a ticket: always.
    fn wanted(&self, host_key: &str, ticket: Option<u64>) -> bool {
        ticket.is_none_or(|mine| self.still_waiting(host_key, mine))
    }

    /// Between two attempts. A connection that ends before the login counts
    /// against the address too, on a server with OpenSSH's own penalties.
    const FIRST_PAUSE: Duration = Duration::from_millis(1200);
    const LONGEST_PAUSE: Duration = Duration::from_secs(10);

    /// Registers a wait for this host. It replaces any older one, which then
    /// stops at its next look.
    fn start_wait(&self, host_key: &str) -> u64 {
        let mine = WAIT_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
        self.waiting.lock().unwrap().insert(host_key.to_string(), mine);
        mine
    }

    fn still_waiting(&self, host_key: &str, mine: u64) -> bool {
        self.waiting.lock().unwrap().get(host_key) == Some(&mine)
    }

    /// Forgets this wait, leaving a newer one for the same host alone.
    fn end_wait(&self, host_key: &str, mine: u64) {
        let mut waiting = self.waiting.lock().unwrap();
        if waiting.get(host_key) == Some(&mine) {
            waiting.remove(host_key);
        }
    }

    /// Blocks until the terminal's shared connection to this host exists.
    ///
    /// `check_args` is `ssh -O check`, which talks only to the local control
    /// socket: no network, no login, nothing for the server to log — so it is
    /// polled every second for as long as it takes someone to type or paste a
    /// password, with no cost to the server and no deadline that gives up on
    /// them after 45 seconds. Superseded by a newer wait for the same host, or
    /// cancelled when the host's terminal goes away (`prune`/`disconnect`).
    pub fn wait_for_master(
        &self,
        host_key: &str,
        program: &str,
        check_args: &[String],
        max_wait: Duration,
    ) -> Result<(), String> {
        let mine = self.start_wait(host_key);
        let deadline = Instant::now() + max_wait;
        loop {
            if !self.still_waiting(host_key, mine) {
                return Err("stopped waiting for the terminal login".into());
            }
            if Self::master_is_up(program, check_args) {
                self.end_wait(host_key, mine);
                return Ok(());
            }
            if Instant::now() >= deadline {
                self.end_wait(host_key, mine);
                return Err(
                    "the terminal did not finish logging in. Log in there, then press ⟳ here."
                        .into(),
                );
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    /// `ssh -O check`, with a deadline. A control socket whose master process
    /// is alive but wedged can leave the check hanging; without a limit that
    /// would pin the waiting thread, deaf to cancellation and to its own
    /// 15-minute deadline.
    fn master_is_up(program: &str, check_args: &[String]) -> bool {
        let Ok(mut child) = crate::proc::command(program)
            .args(check_args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            return false;
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return status.success(),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
            }
        }
    }

    /// Stops a pending wait (the file pane went away). A wait that has already
    /// finished is unaffected.
    pub fn cancel_wait(&self, host_key: &str) {
        self.waiting.lock().unwrap().remove(host_key);
    }

    /// How long ONE attempt may spend in the SFTP handshake before the child
    /// is killed. Without this a wedged ssh — one waiting on a prompt it has
    /// nowhere to show, say — blocks the read forever, and since the child
    /// now has no console window on Windows it would be an INVISIBLE orphan.
    const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(12);

    fn try_open(
        program: &str,
        args: &[String],
        env: &[(String, String)],
    ) -> Result<SftpSession, ConnectError> {
        let mut child = crate::proc::command(program)
            .args(args)
            .envs(env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("couldn't start {program}: {e}"))?;

        let stdin = child.stdin.take().ok_or("no stdin")?;
        let stdout = child.stdout.take().ok_or("no stdout")?;
        // What ssh says on stderr is the only explanation of a failed login
        // ("Permission denied", "Connection closed by …"). It used to be
        // thrown away, which left "failed to fill whole buffer" as the whole
        // story. Drained for the life of the child so a chatty ssh can never
        // block on a full pipe.
        let said = Arc::new(Mutex::new(String::new()));
        // Nothing is ever sent: it closes when ssh has said its last word.
        let (said_last, said_all) = std::sync::mpsc::channel::<()>();
        if let Some(mut stderr) = child.stderr.take() {
            let said = Arc::clone(&said);
            std::thread::spawn(move || {
                let _said_last = said_last;
                let mut buf = [0u8; 512];
                while let Ok(n) = stderr.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    let mut text = said.lock().unwrap();
                    text.push_str(&String::from_utf8_lossy(&buf[..n]));
                    if text.len() > 2000 {
                        let mut cut = text.len() - 2000;
                        while !text.is_char_boundary(cut) {
                            cut += 1;
                        }
                        text.drain(..cut);
                    }
                }
            });
        }

        // The handshake reads from the child, which can block indefinitely,
        // so it runs on its own thread and the child is killed if it does.
        // Asking where home is belongs to it: a server whose home folder hangs
        // greets normally and then never answers that.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            // The receiver is gone on timeout; the send failing is expected.
            let _ = tx.send(SftpClient::connect(stdout, stdin).map(|mut client| {
                // Where the session landed IS the remote home.
                let home = client.realpath(".").unwrap_or_else(|_| "/".to_string());
                (client, home)
            }));
        });

        let (client, home) = match rx.recv_timeout(Self::HANDSHAKE_TIMEOUT) {
            Ok(Ok(ready)) => ready,
            Ok(Err(e)) => {
                // ssh ends with 255 when it failed itself, and with the remote
                // program's own code once the login worked (127: the server has
                // no SFTP program). One that is still there got something that
                // was not SFTP, such as a login script that prints a greeting.
                let ended = ended_within(&mut child, Duration::from_secs(1));
                let logged_in = ended.is_none_or(|s| s.code().is_some_and(|code| code != 255));
                // Its last words may still be on their way.
                let _ = said_all.recv_timeout(Duration::from_millis(500));
                let _ = child.kill();
                let _ = child.wait();
                let why = Why::from_ssh(&said.lock().unwrap(), logged_in);
                let what = match why {
                    Why::NoSftp => format!("the login worked, but this server gave no file transfer (SFTP): {e}"),
                    _ => e.to_string(),
                };
                return Err(ConnectError { message: with_ssh_said(what, &said), why });
            }
            Err(_) => {
                // Killing the child also unblocks the thread's read.
                let _ = child.kill();
                let _ = child.wait();
                return Err(
                    "the SFTP channel did not answer — the server may be asking for something ssh \
                     cannot ask here (an unknown host key, or a password with no key or agent). \
                     Open a terminal to that host first."
                        .into(),
                );
            }
        };
        Ok(SftpSession {
            client: Mutex::new(client),
            child: Mutex::new(child),
            home,
            program: program.to_string(),
            args: args.to_vec(),
            env: env.to_vec(),
        })
    }

    pub fn list(&self, host_key: &str, path: &str) -> Result<Listing, String> {
        self.session(host_key)?.list(path)
    }

    pub fn mkdir(&self, host_key: &str, path: &str) -> Result<(), String> {
        let s = self.session(host_key)?;
        let mut c = s.client.lock().unwrap();
        c.mkdir(path).map_err(stringify)
    }

    /// Creates an empty file.
    ///
    /// ⚠️ An existing path is REFUSED rather than truncated: the SFTP open
    /// this is built on would happily empty a file that is already there,
    /// and "New file…" must never be a way to wipe one.
    pub fn create_file(&self, host_key: &str, path: &str) -> Result<(), String> {
        let s = self.session(host_key)?;
        let mut c = s.client.lock().unwrap();
        match c.lstat(path) {
            Ok(_) => return Err("something with that name is already here".into()),
            Err(e) if e.is_no_such_file() => {}
            Err(e) => return Err(stringify(e)),
        }
        c.upload(path, &mut Cursor::new(Vec::new())).map_err(stringify)?;
        Ok(())
    }

    pub fn rename(&self, host_key: &str, from: &str, to: &str) -> Result<(), String> {
        let s = self.session(host_key)?;
        let mut c = s.client.lock().unwrap();
        c.rename(from, to).map_err(stringify)
    }

    pub fn delete(&self, host_key: &str, path: &str, is_dir: bool) -> Result<(), String> {
        let s = self.session(host_key)?;
        let mut c = s.client.lock().unwrap();
        if is_dir { c.rmdir(path).map_err(stringify) } else { c.remove(path).map_err(stringify) }
    }

    /// Streams to disk rather than buffering: a huge file must not be held in
    /// memory just to be saved.
    pub fn download(&self, host_key: &str, remote: &str, local: &std::path::Path) -> Result<u64, String> {
        let s = self.session(host_key)?;
        let mut file = std::fs::File::create(local).map_err(|e| e.to_string())?;
        let mut c = s.client.lock().unwrap();
        c.download(remote, &mut file).map_err(stringify)
    }

    pub fn upload(&self, host_key: &str, local: &std::path::Path, remote: &str) -> Result<u64, String> {
        let s = self.session(host_key)?;
        let bytes = std::fs::read(local).map_err(|e| e.to_string())?;
        let mut c = s.client.lock().unwrap();
        c.upload(remote, &mut Cursor::new(bytes)).map_err(stringify)
    }

    pub fn disconnect(&self, host_key: &str) {
        self.waiting.lock().unwrap().remove(host_key);
        self.logins.lock().unwrap().remove(host_key);
        if let Some(session) = self.sessions.lock().unwrap().remove(host_key) {
            if let Ok(mut child) = session.child.lock() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    /// SFTP rides the terminal's connection, so a host with no terminal left
    /// open has no business holding one.
    pub fn prune(&self, keep: &[String]) {
        // A file pane waiting on a terminal that is gone has nothing to wait for.
        self.waiting.lock().unwrap().retain(|k, _| keep.contains(k));
        self.logins.lock().unwrap().retain(|k, _| keep.contains(k));
        let stale: Vec<String> = self
            .sessions
            .lock()
            .unwrap()
            .keys()
            .filter(|k| !keep.contains(k))
            .cloned()
            .collect();
        for key in stale {
            self.disconnect(&key);
        }
    }

    pub fn disconnect_all(&self) {
        let keys: Vec<String> = self.sessions.lock().unwrap().keys().cloned().collect();
        for k in keys {
            self.disconnect(&k);
        }
    }

    /// The live session for a host, reopening it if the old one died.
    ///
    /// An ssh can go away for reasons that are nobody's mistake — the network
    /// drops, the server reboots, or (on Windows, before the console window
    /// was suppressed) somebody closes the black window it was running in.
    /// Leaving the dead session in the map made every later click fail with a
    /// closed-pipe error until the app was restarted; rebuilding it quietly
    /// is what the user means by "it should just work".
    fn session(&self, host_key: &str) -> Result<Arc<SftpSession>, String> {
        let existing = self
            .existing(host_key)
            .ok_or_else(|| "no SFTP session for this host".to_string())?;
        if existing.is_alive() {
            return Ok(existing);
        }

        let (program, args, env) =
            (existing.program.clone(), existing.args.clone(), existing.env.clone());
        self.sessions.lock().unwrap().remove(host_key);
        // One quick attempt: this is a click waiting on it, not a login.
        let session = Arc::new(Self::try_open(&program, &args, &env)?);
        self.sessions
            .lock()
            .unwrap()
            .insert(host_key.to_string(), session.clone());
        Ok(session)
    }
}

pub fn join(base: &str, name: &str) -> String {
    sftp::join(base, name)
}

pub type SharedSftp = Arc<SftpRegistry>;

#[cfg(all(test, unix))] // every stand-in for ssh here is a /bin/sh script
mod tests {
    use super::*;
    use std::sync::Arc;

    fn sh(script: &str) -> Vec<String> {
        vec!["-c".to_string(), script.to_string()]
    }

    /// A stand-in "ssh" that records every time it is started and then fails,
    /// like a password host dialled without a tty.
    fn counting_ssh(dir: &std::path::Path) -> Vec<String> {
        sh(&format!("echo x >> '{}'; echo 'Permission denied (publickey,password).' >&2; exit 255", dir.join("count").display()))
    }

    fn attempts(dir: &std::path::Path) -> usize {
        std::fs::read_to_string(dir.join("count")).map(|s| s.lines().count()).unwrap_or(0)
    }

    /// The hammering bug: a retry loop dialling a password host every 1.2 s
    /// for 45 s is ~35 failed logins. A zero timeout must be ONE attempt.
    #[test]
    fn a_zero_timeout_is_exactly_one_attempt() {
        let d = tempfile::tempdir().unwrap();
        let registry = SftpRegistry::default();
        let started = Instant::now();
        let result = registry.connect("h".into(), "/bin/sh", &counting_ssh(d.path()), &[], Duration::ZERO);
        assert!(result.is_err());
        assert_eq!(attempts(d.path()), 1, "must dial once, not retry");
        assert!(started.elapsed() < Duration::from_secs(5), "must not sleep-and-retry");
    }

    const UNREACHABLE: &str = "ssh: connect to host s1.example.com port 22: Connection timed out\\r\\n";

    /// A server that is still starting is worth waiting for, but with growing
    /// pauses: at 1.2 s each this would be six connections, not four.
    #[test]
    fn a_positive_timeout_retries_with_growing_pauses() {
        let d = tempfile::tempdir().unwrap();
        let registry = SftpRegistry::default();
        let args = refusing_ssh(d.path(), UNREACHABLE);
        let started = Instant::now();
        let _ = registry.connect("h".into(), "/bin/sh", &args, &[], Duration::from_secs(6));
        assert!(attempts(d.path()) >= 2, "a positive timeout must retry");
        assert!(attempts(d.path()) <= 4, "{} connections in 6 s", attempts(d.path()));
        assert!(started.elapsed() < Duration::from_millis(7500), "went on for {:?}", started.elapsed());
    }

    #[test]
    fn what_ssh_says_decides_whether_trying_again_can_help() {
        for (said, want) in [
            ("ssh: connect to host h port 22: Connection refused\r\n", Why::MayPass),
            ("Host key verification failed.\r\n", Why::MayPass),
            ("kex_exchange_identification: Connection closed by remote host\r\n", Why::MayPass),
            (
                "Host key for h has changed and you have requested strict checking.\r\n\
                 Host key verification failed.\r\n",
                Why::HostKeyChanged,
            ),
            ("me@h: Permission denied (publickey).\r\n", Why::Refused),
            (
                // Behind a jump host the decisive line is not among the last two.
                "me@jump: Permission denied (publickey).\r\n\
                 kex_exchange_identification: Connection closed by remote host\r\n\
                 Connection closed by UNKNOWN port 65535\r\n",
                Why::Refused,
            ),
            (
                "Received disconnect from 192.0.2.1 port 22:14: No more authentication methods available\r\n",
                Why::Refused,
            ),
            (
                "Received disconnect from 192.0.2.1 port 22:11: Server shutting down\r\n\
                 Disconnected from 192.0.2.1 port 22\r\n",
                Why::MayPass,
            ),
            ("", Why::Refused),
            ("subsystem request failed on channel 0\r\n", Why::NoSftp),
        ] {
            assert_eq!(Why::from_ssh(said, false), want, "{said:?}");
        }
        assert_eq!(Why::from_ssh("bash: sftp-server: No such file or directory", true), Why::NoSftp);
        assert_eq!(Why::from_ssh("", true), Why::NoSftp);
    }

    /// The file pane connects every time its tab comes to the front. Changing
    /// tabs must not become one more refused login each time.
    #[test]
    fn a_refused_login_is_asked_again_only_when_something_changed() {
        let d = tempfile::tempdir().unwrap();
        let registry = SftpRegistry::default();
        let dial = |attempt: &str, again: bool| {
            registry.take_turn("h", attempt, again).and_then(|()| {
                registry.connect("h".into(), "/bin/sh", &counting_ssh(d.path()), &[], Duration::ZERO)
            })
        };
        for _ in 0..10 {
            let error = dial("pane1", false).err().expect("refused");
            assert!(error.message.contains("Permission denied"), "{}", error.message);
        }
        assert_eq!(attempts(d.path()), 1, "coming back to the tab is not a reason");
        for _ in 0..10 {
            let _ = dial("pane1 at its shell", false);
            let _ = dial("pane1", false);
        }
        assert_eq!(attempts(d.path()), 2, "reaching the shell is one, once");
        let _ = dial("pane1", true);
        assert_eq!(attempts(d.path()), 3, "Try again is one each time");
        let _ = dial("pane2", false);
        assert_eq!(attempts(d.path()), 4, "a new terminal is one");
        registry.prune(&[]);
        let _ = dial("pane2", false);
        assert_eq!(attempts(d.path()), 5, "nothing is kept once the last terminal closed");
    }

    /// Only a refusal is remembered: a server that was merely away is tried
    /// again when the user comes back, and a login that worked clears it.
    #[test]
    fn only_a_refusal_is_remembered() {
        let d = tempfile::tempdir().unwrap();
        let registry = SftpRegistry::default();
        let away = refusing_ssh(d.path(), UNREACHABLE);
        for _ in 0..2 {
            registry.take_turn("h", "pane1", false).expect("may try");
            let _ = registry.connect("h".into(), "/bin/sh", &away, &[], Duration::ZERO);
        }
        assert_eq!(attempts(d.path()), 2);
        let _ = registry.connect("h".into(), "/bin/sh", &counting_ssh(d.path()), &[], Duration::ZERO);
        assert!(registry.take_turn("h", "pane1", false).is_err(), "turned down");
        let works = greeting_ssh(d.path(), 0, "exec >&-; exec sleep 30");
        registry.connect("h".into(), "/bin/sh", &works, &[], Duration::ZERO).expect("works");
        registry.take_turn("h", "pane1", false).expect("forgotten after a login that worked");
        registry.disconnect("h");
    }

    /// The login worked, but what came back was not SFTP: that is no refusal,
    /// and repeating it cannot help either.
    #[test]
    fn a_login_that_worked_is_not_called_a_refusal_nor_repeated() {
        for after in [
            "echo 'Welcome to this server, have fun'; exec sleep 30",
            "echo 'Welcome to this server, have fun'; exit 0",
            "exit 0",
            "echo 'bash: sftp-server: No such file or directory' >&2; exit 127",
        ] {
            let d = tempfile::tempdir().unwrap();
            let registry = SftpRegistry::default();
            let args = sh(&format!("echo x >> '{}'; {after}", d.path().join("count").display()));
            let error = registry
                .connect("h".into(), "/bin/sh", &args, &[], Duration::from_secs(4))
                .err()
                .expect("no SFTP");
            assert_eq!(error.why, Why::NoSftp, "{after}: {}", error.message);
            assert!(error.message.contains("the login worked"), "{}", error.message);
            assert_eq!(attempts(d.path()), 1, "{after}");
        }
    }

    /// Changing tabs quickly, while the first login is still on its way, must
    /// not become a login for each change either.
    #[test]
    fn panes_that_come_back_during_a_login_share_its_answer() {
        let d = tempfile::tempdir().unwrap();
        let registry = SftpRegistry::default();
        let count = d.path().join("count");
        let slow = |end: &str| sh(&format!("echo x >> '{}'; sleep 1; {end}", count.display()));
        let refused = slow("echo 'me@h: Permission denied (publickey).' >&2; exit 255");
        std::thread::scope(|s| {
            for i in 0..6u64 {
                let (registry, refused) = (&registry, &refused);
                s.spawn(move || {
                    std::thread::sleep(Duration::from_millis(100 * i));
                    registry.take_turn("h", "pane1", false).expect("no answer yet");
                    let error = registry
                        .connect("h".into(), "/bin/sh", refused, &[], Duration::from_secs(30))
                        .err()
                        .expect("refused");
                    // The newest one is the pane on screen; older ones may hear
                    // that their pane is gone.
                    assert!(i < 5 || error.why == Why::Refused, "{}", error.message);
                });
            }
        });
        assert_eq!(attempts(d.path()), 1, "one login, whoever asks");
        assert!(registry.take_turn("h", "pane1", false).is_err(), "and its answer is kept");
    }

    /// Up to 2.0.19 a refused key was tried again every 1.2 s for 45 s, while
    /// the terminal next door waited for the password: dozens of failed logins,
    /// and the server blocks the address.
    #[test]
    fn a_refused_login_is_never_repeated() {
        for said in [
            "me@s1.example.com: Permission denied (publickey,password).\\r\\n",
            "Received disconnect from 203.0.113.7 port 22:2: Too many authentication failures\\r\\n\
             Disconnected from 203.0.113.7 port 22\\r\\n",
        ] {
            let d = tempfile::tempdir().unwrap();
            let registry = SftpRegistry::default();
            let args = refusing_ssh(d.path(), said);
            let error = registry.connect("h".into(), "/bin/sh", &args, &[], Duration::from_secs(4)).err();
            assert_eq!(attempts(d.path()), 1, "must not log in again after: {said}");
            assert!(error.expect("refused").message.contains("ssh said"));
        }
    }

    /// Like `counting_ssh`, but failing with these last words.
    fn refusing_ssh(dir: &std::path::Path, said: &str) -> Vec<String> {
        sh(&format!("echo x >> '{}'; printf '{said}' >&2; exit 255", dir.join("count").display()))
    }

    /// The pane sat on "Connecting…" for 45 s, dialling a server whose key had
    /// changed every 1.2 s. Only the user can settle that, so it says so now.
    #[test]
    fn a_changed_host_key_is_reported_at_once_and_not_retried() {
        let d = tempfile::tempdir().unwrap();
        let registry = SftpRegistry::default();
        let started = Instant::now();
        let args = refusing_ssh(
            d.path(),
            "Offending ED25519 key in /home/me/.ssh/known_hosts:1\\r\\n\
             Host key for [s1.example.com]:2279 has changed and you have requested strict checking.\\r\\n\
             Host key verification failed.\\r\\n",
        );
        let error = registry
            .connect("h".into(), "/bin/sh", &args, &[], Duration::from_secs(20))
            .err()
            .expect("refused")
            .message;
        assert_eq!(attempts(d.path()), 1, "must not dial again");
        assert!(started.elapsed() < Duration::from_secs(5), "must not sit on Connecting…");
        assert!(error.contains("Host key for [s1.example.com]:2279 has changed"), "{error}");
        assert!(registry.waiting.lock().unwrap().is_empty(), "nothing is left waiting");
    }

    /// The message shown is short, and the sentence that decides is not always
    /// in it: a jump host adds a line after it, a long name fills it up.
    #[test]
    fn a_changed_host_key_is_recognised_when_the_short_message_loses_it() {
        let long = ["a", "b", "c", "d"].map(|c| c.repeat(50)).join(".");
        for (host, after) in [
            ("jump.example.com", "Connection closed by UNKNOWN port 65535\\r\\n"),
            (long.as_str(), ""),
        ] {
            let d = tempfile::tempdir().unwrap();
            let registry = SftpRegistry::default();
            let args = refusing_ssh(
                d.path(),
                &format!(
                    "Host key for {host} has changed and you have requested strict checking.\\r\\n\
                     Host key verification failed.\\r\\n{after}"
                ),
            );
            let _ = registry.connect("h".into(), "/bin/sh", &args, &[], Duration::from_millis(2500));
            assert_eq!(attempts(d.path()), 1, "must not dial again ({host})");
        }
    }

    /// A stand-in "ssh" whose SFTP greeting succeeds after `delay` seconds and
    /// which then goes on as `after` says. Writes its process id to `pid`.
    fn greeting_ssh(dir: &std::path::Path, delay: u32, after: &str) -> Vec<String> {
        sh(&format!(
            "echo $$ > '{}'; sleep {delay}; head -c 9 >/dev/null; \
             printf '\\000\\000\\000\\005\\002\\000\\000\\000\\003'; {after}",
            dir.join("pid").display()
        ))
    }

    fn is_alive(dir: &std::path::Path) -> bool {
        let pid = std::fs::read_to_string(dir.join("pid")).unwrap();
        std::process::Command::new("/bin/kill")
            .args(["-0", pid.trim()])
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success()
    }

    /// The last tab closes while the login is on its way, and then the login
    /// succeeds: it must not stay behind as an ssh that nothing can end.
    #[test]
    fn a_login_that_succeeds_after_the_pane_closed_is_ended() {
        let d = tempfile::tempdir().unwrap();
        let registry = Arc::new(SftpRegistry::default());
        let args = greeting_ssh(d.path(), 2, "exec >&-; exec sleep 30");
        let worker = {
            let registry = Arc::clone(&registry);
            std::thread::spawn(move || {
                registry.connect("h".into(), "/bin/sh", &args, &[], Duration::from_secs(30)).err().map(|e| e.message)
            })
        };
        let started = Instant::now();
        while !d.path().join("pid").exists() && started.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        registry.prune(&[]);
        let error = worker.join().unwrap().expect("not kept");
        assert!(error.contains("file pane was closed"), "{error}");
        assert!(registry.existing("h").is_none(), "no session may appear after the close");
        assert!(!is_alive(d.path()), "its ssh must be gone");
    }

    /// The same login with the pane still open is kept — the check above must
    /// not be passing because such a login never works at all.
    #[test]
    fn a_login_that_succeeds_while_the_pane_is_open_is_kept() {
        let d = tempfile::tempdir().unwrap();
        let registry = SftpRegistry::default();
        let args = greeting_ssh(d.path(), 1, "exec >&-; exec sleep 30");
        let result = registry.connect("h".into(), "/bin/sh", &args, &[], Duration::from_secs(30));
        assert!(result.is_ok(), "{:?}", result.err());
        assert!(is_alive(d.path()));
        registry.disconnect("h");
        assert!(!is_alive(d.path()));
    }

    /// A server whose home folder hangs greets normally and then says nothing:
    /// the pane must not wait for it for ever.
    #[test]
    fn a_home_folder_that_never_answers_is_given_up_on() {
        let d = tempfile::tempdir().unwrap();
        let registry = SftpRegistry::default();
        let started = Instant::now();
        let args = greeting_ssh(d.path(), 0, "exec sleep 60");
        let result = registry.connect("h".into(), "/bin/sh", &args, &[], Duration::ZERO);
        assert!(result.is_err());
        assert!(started.elapsed() < Duration::from_secs(20), "waited {:?}", started.elapsed());
        assert!(!is_alive(d.path()), "its ssh must be gone");
    }

    /// A server never seen before ends on the same words, but someone may be
    /// typing "yes" in the terminal: that one is worth another try.
    #[test]
    fn an_unknown_host_key_is_still_retried() {
        let d = tempfile::tempdir().unwrap();
        let registry = SftpRegistry::default();
        let args = refusing_ssh(d.path(), "Host key verification failed.\\r\\n");
        let _ = registry.connect("h".into(), "/bin/sh", &args, &[], Duration::from_millis(2500));
        assert!(attempts(d.path()) >= 2, "must try again");
    }

    /// The terminal was refused, so its file pane closed: nothing may keep
    /// logging in to that server behind the user's back.
    #[test]
    fn closing_the_file_pane_stops_the_retries() {
        let d = tempfile::tempdir().unwrap();
        let registry = Arc::new(SftpRegistry::default());
        let args = refusing_ssh(d.path(), UNREACHABLE);
        let worker = {
            let registry = Arc::clone(&registry);
            std::thread::spawn(move || {
                registry.connect("h".into(), "/bin/sh", &args, &[], Duration::from_secs(30)).err().map(|e| e.message)
            })
        };
        let started = Instant::now();
        while attempts(d.path()) == 0 && started.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        registry.cancel_wait("h");
        let error = worker.join().unwrap().expect("stopped");
        assert!(error.contains("file pane was closed"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(8), "must stop soon, not at the deadline");
        let then = attempts(d.path());
        std::thread::sleep(Duration::from_millis(1500));
        assert_eq!(attempts(d.path()), then, "no more logins after that");
    }

    /// "failed to fill whole buffer" explained nothing; ssh's own words do.
    #[test]
    fn the_error_carries_what_ssh_said_and_the_environment_reaches_it() {
        let d = tempfile::tempdir().unwrap();
        let out = d.path().join("env.txt");
        let script = format!(
            "printf %s \"$BHT_PROBE\" > '{}'; echo 'Warning: Permanently added x to known hosts.' >&2; \
             echo 'root@h: Permission denied (publickey,password).' >&2; exit 255",
            out.display()
        );
        let registry = SftpRegistry::default();
        let err = registry
            .connect("h".into(), "/bin/sh", &sh(&script), &[("BHT_PROBE".into(), "from-the-app".into())], Duration::ZERO)
            .err()
            .expect("must fail");
        assert!(err.message.contains("ssh said"), "{}", err.message);
        assert!(err.message.contains("Permission denied (publickey,password)"), "{}", err.message);
        assert!(!err.message.contains("Permanently added"), "harmless notice must be dropped: {}", err.message);
        assert_eq!(std::fs::read_to_string(out).unwrap(), "from-the-app");
    }

    #[test]
    fn what_ssh_said_is_cleaned_and_capped() {
        let said = Mutex::new(format!(
            "\x1b[31mHost key verification failed.\x1b[0m\r\n{}\n",
            "x".repeat(900)
        ));
        let msg = with_ssh_said("base".into(), &said);
        assert!(msg.starts_with("base — ssh said: "));
        assert!(!msg.contains('\x1b') && !msg.contains('\r'));
        assert!(msg.chars().count() < 300, "capped for a status line: {}", msg.len());
        assert_eq!(with_ssh_said("base".into(), &Mutex::new(String::new())), "base");
    }

    fn wait_until_flag(dir: &std::path::Path) -> Vec<String> {
        sh(&format!("test -f '{}'", dir.join("up").display()))
    }

    /// The fix: wait on the local socket for the terminal's login instead of
    /// dialling the server.
    #[test]
    fn the_wait_ends_as_soon_as_the_terminals_connection_exists() {
        let d = tempfile::tempdir().unwrap();
        let flag = d.path().join("up");
        let registry = SftpRegistry::default();
        let args = wait_until_flag(d.path());
        let creator = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1800));
            std::fs::write(flag, "1").unwrap();
        });
        let started = Instant::now();
        registry.wait_for_master("h", "/bin/sh", &args, Duration::from_secs(30)).unwrap();
        let took = started.elapsed();
        creator.join().unwrap();
        assert!(took >= Duration::from_millis(1500), "returned before the master existed: {took:?}");
        assert!(took < Duration::from_secs(6), "did not notice the master promptly: {took:?}");
        assert!(registry.waiting.lock().unwrap().is_empty(), "wait must clean up after itself");
    }

    #[test]
    fn the_wait_gives_up_at_its_deadline_with_a_useful_message() {
        let d = tempfile::tempdir().unwrap();
        let registry = SftpRegistry::default();
        let err = registry
            .wait_for_master("h", "/bin/sh", &wait_until_flag(d.path()), Duration::from_millis(1500))
            .unwrap_err();
        assert!(err.contains("did not finish logging in"), "{err}");
        assert!(registry.waiting.lock().unwrap().is_empty());
    }

    fn start_wait(registry: &Arc<SftpRegistry>, host: &str, args: Vec<String>) -> std::thread::JoinHandle<Result<(), String>> {
        let (registry, host) = (Arc::clone(registry), host.to_string());
        let handle = std::thread::spawn(move || registry.wait_for_master(&host, "/bin/sh", &args, Duration::from_secs(60)));
        std::thread::sleep(Duration::from_millis(600)); // let it register
        handle
    }

    /// Closing the terminal (prune/disconnect) must free the waiting thread —
    /// otherwise every abandoned connect leaves a poller running for 15 minutes.
    #[test]
    fn closing_the_terminal_cancels_the_wait() {
        let d = tempfile::tempdir().unwrap();
        let registry = Arc::new(SftpRegistry::default());
        let waiter = start_wait(&registry, "h1", wait_until_flag(d.path()));
        let other = start_wait(&registry, "h2", wait_until_flag(d.path()));
        let started = Instant::now();
        registry.prune(&["h2".to_string()]); // h1's terminal is gone, h2's is not
        assert!(waiter.join().unwrap().unwrap_err().contains("stopped waiting"));
        assert!(started.elapsed() < Duration::from_secs(5));
        // h2 is still waiting; disconnecting it ends that one too.
        registry.disconnect("h2");
        assert!(other.join().unwrap().is_err());
    }

    #[test]
    fn a_newer_wait_for_the_same_host_supersedes_the_older() {
        let d = tempfile::tempdir().unwrap();
        let registry = Arc::new(SftpRegistry::default());
        let first = start_wait(&registry, "h", wait_until_flag(d.path()));
        let second = start_wait(&registry, "h", wait_until_flag(d.path()));
        assert!(first.join().unwrap().unwrap_err().contains("stopped waiting"));
        // The newer one is unaffected and finishes when the master appears.
        std::fs::write(d.path().join("up"), "1").unwrap();
        assert!(second.join().unwrap().is_ok());
    }

    /// A wedged `ssh -O check` must not pin the waiting thread.
    #[test]
    fn a_hung_check_is_cut_off_and_counts_as_not_up() {
        let started = Instant::now();
        assert!(!SftpRegistry::master_is_up("/bin/sh", &sh("sleep 30")));
        assert!(started.elapsed() < Duration::from_secs(9), "check had no deadline");
    }

    #[test]
    fn a_wait_can_be_cancelled_directly() {
        let d = tempfile::tempdir().unwrap();
        let registry = Arc::new(SftpRegistry::default());
        let waiter = start_wait(&registry, "h", wait_until_flag(d.path()));
        registry.cancel_wait("h");
        assert!(waiter.join().unwrap().unwrap_err().contains("stopped waiting"));
    }
}
