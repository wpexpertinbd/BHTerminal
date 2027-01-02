//! Turning a saved Host into argv for the real `ssh` binary — plus the
//! argument-injection guard that gates it.
//!
//! Shelling out to the system `ssh` (rather than reimplementing SSH) is what
//! gives us `~/.ssh/config`, the agent, ProxyJump, 2FA and host-key TOFU for
//! free, and it works on all three platforms: Windows 10+ ships OpenSSH.

use crate::model::{AuthMethod, Host, TunnelKind, TunnelRule};
use std::path::Path;
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum SshSafetyError {
    #[error("“{0}” is not a valid hostname. Hostnames may only contain letters, digits, and . - _ : % [ ] and must not start with “-”.")]
    UnsafeHostname(String),
    #[error("“{0}” is not a valid username. Usernames may only contain letters, digits, and . - _ and must not start with “-”.")]
    UnsafeUsername(String),
}

/// Guards against argument injection into `ssh`.
///
/// The destination operand (`user@host`) is the one argv element ssh will
/// re-read as an OPTION when it begins with “-”: a username of
/// `-oProxyCommand=…` makes ssh run an arbitrary command through the shell
/// before authentication. Jump-host values ride inside `-J` and feed an inner
/// ssh, so they get the same treatment. This is an allow-list on purpose —
/// for a credential-holding tool, refusing a weird value beats trying to
/// escape it.
pub fn is_valid_hostname(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || ".-_:%[]".contains(c))
}

pub fn is_valid_username(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && s.chars().all(|c| c.is_ascii_alphanumeric() || ".-_".contains(c))
}

pub fn validate(host: &Host, jump: Option<&Host>) -> Result<(), SshSafetyError> {
    if !is_valid_hostname(&host.hostname) {
        return Err(SshSafetyError::UnsafeHostname(host.hostname.clone()));
    }
    if !is_valid_username(&host.username) {
        return Err(SshSafetyError::UnsafeUsername(host.username.clone()));
    }
    if let Some(j) = jump {
        if !is_valid_hostname(&j.hostname) {
            return Err(SshSafetyError::UnsafeHostname(j.hostname.clone()));
        }
        if !is_valid_username(&j.username) {
            return Err(SshSafetyError::UnsafeUsername(j.username.clone()));
        }
    }
    Ok(())
}

/// Where the shared-connection socket lives, and whether this platform has
/// one at all.
///
/// ⚠️ Windows OpenSSH does **not** implement ControlMaster/ControlPath, so on
/// Windows there is no shared connection: SFTP opens its own, authenticating
/// again (the stored secret is auto-filled, so it stays invisible to the
/// user). Passing those options there would make ssh fail outright, so they
/// are omitted rather than pointed somewhere harmless.
#[derive(Debug, Clone)]
pub struct ControlMaster<'a> {
    /// Directory for the socket. The shell supplies it (0700, under the
    /// user's data dir) — the core never guesses a path.
    pub socket_dir: &'a Path,
}

pub fn multiplexing_supported() -> bool {
    !cfg!(windows)
}

/// Keepalives are what let a dropped network actually END the session instead
/// of wedging it: without them the master survives with a dead TCP connection
/// and every later session — including a manual reconnect — multiplexes onto
/// the corpse and hangs until the kernel's TCP timeout.
fn shared_options(host: &Host, jump: Option<&Host>) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-o".into(), "ServerAliveInterval=15".into(),
        "-o".into(), "ServerAliveCountMax=3".into(),
        "-o".into(), "TCPKeepAlive=yes".into(),
        "-o".into(), "ConnectTimeout=20".into(),
    ];
    if host.port != 22 {
        args.push("-p".into());
        args.push(host.port.to_string());
    }
    if let AuthMethod::PrivateKey { path } = &host.auth_method {
        args.push("-i".into());
        args.push(expand_tilde(path));
    }
    if let Some(j) = jump {
        args.push("-J".into());
        args.push(jump_spec(j));
    }
    args
}

pub fn jump_spec(host: &Host) -> String {
    if host.port != 22 {
        format!("{}@{}:{}", host.username, host.hostname, host.port)
    } else {
        format!("{}@{}", host.username, host.hostname)
    }
}

pub fn destination(host: &Host) -> String {
    format!("{}@{}", host.username, host.hostname)
}

/// `~` is the user's own shell convention, not something `ssh -i` expands.
pub fn expand_tilde(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = dirs_home() {
            return format!("{}/{}", home.trim_end_matches('/'), rest);
        }
    }
    path.to_string()
}

fn dirs_home() -> Option<String> {
    std::env::var("HOME")
        .ok()
        .or_else(|| std::env::var("USERPROFILE").ok())
}

fn control_args(cm: Option<&ControlMaster>, as_master: bool) -> Vec<String> {
    let Some(cm) = cm else { return Vec::new() };
    if !multiplexing_supported() {
        return Vec::new();
    }
    // `%C` is ssh's own hash of (localhost, remotehost, port, user): short,
    // and identical for the terminal and the SFTP channel, so they share one
    // master.
    let path = cm.socket_dir.join("%C");
    let mut args = vec!["-o".to_string(), format!("ControlPath={}", path.display())];
    if as_master {
        args.push("-o".into());
        args.push("ControlMaster=auto".into());
        args.push("-o".into());
        args.push("ControlPersist=120".into());
    }
    args
}

/// argv for the interactive terminal.
pub fn build_terminal(
    host: &Host,
    jump: Option<&Host>,
    cm: Option<&ControlMaster>,
) -> Result<Vec<String>, SshSafetyError> {
    validate(host, jump)?;
    let mut args = shared_options(host, jump);
    args.extend(control_args(cm, true));
    // "--" ends option parsing so the destination can never be re-read as an
    // option — defence in depth behind the allow-list above.
    args.push("--".into());
    args.push(destination(host));
    Ok(args)
}

/// argv for the SFTP subsystem, reusing the terminal's connection where the
/// platform has one. `BatchMode=yes` means it never blocks on a prompt it has
/// no tty for: if the master isn't up yet it fails fast and the caller retries.
pub fn build_sftp(
    host: &Host,
    jump: Option<&Host>,
    cm: Option<&ControlMaster>,
) -> Result<Vec<String>, SshSafetyError> {
    validate(host, jump)?;
    let mut args = shared_options(host, jump);
    args.extend(control_args(cm, false));
    args.push("-o".into());
    args.push("BatchMode=yes".into());
    args.push("-s".into());
    args.push("--".into());
    args.push(destination(host));
    args.push("sftp".into());
    Ok(args)
}

/// argv for a port-forward, run as its own background ssh.
///
/// It joins the existing shared connection when there is one, so starting a
/// forward while a terminal is open to that host needs no second login — and
/// therefore no password prompt on a connection that has no terminal to show
/// it in. It never becomes the master itself: a forward outliving the session
/// that authenticated it is not what anyone means by "close the tab".
pub fn build_tunnel(
    host: &Host,
    jump: Option<&Host>,
    rule: &TunnelRule,
    cm: Option<&ControlMaster>,
) -> Result<Vec<String>, SshSafetyError> {
    validate(host, jump)?;
    let mut args = shared_options(host, jump);
    args.extend(control_args(cm, false));
    let spec = match rule.kind {
        TunnelKind::Local => format!(
            "{}:{}:{}:{}",
            rule.listen_host, rule.listen_port, rule.dest_host, rule.dest_port
        ),
        TunnelKind::Remote => format!(
            "{}:{}:{}:{}",
            rule.listen_host, rule.listen_port, rule.dest_host, rule.dest_port
        ),
        TunnelKind::Dynamic => format!("{}:{}", rule.listen_host, rule.listen_port),
    };
    args.push(
        match rule.kind {
            TunnelKind::Local => "-L",
            TunnelKind::Remote => "-R",
            TunnelKind::Dynamic => "-D",
        }
        .into(),
    );
    args.push(spec);
    // -N: no remote command, the forward is the whole point.
    args.push("-N".into());
    args.push("--".into());
    args.push(destination(host));
    Ok(args)
}

/// `-p <port>` when the port is not 22. ⚠️ The port is part of the control
/// path's `%C` hash, so anything that names an existing master MUST pass the
/// same port the terminal connected with — otherwise it hashes to a different
/// socket and quietly talks about a connection that does not exist.
fn port_args(host: &Host) -> Vec<String> {
    if host.port != 22 {
        vec!["-p".into(), host.port.to_string()]
    } else {
        Vec::new()
    }
}

/// Force-closes the shared connection so the next connect builds a new one.
///
/// A user-initiated reconnect must not reuse the existing master: after a
/// network drop the master can still be alive locally (its socket answers, so
/// `-O check` passes) while its TCP connection is dead — which is exactly why
/// "reconnect" otherwise does nothing until the app is restarted.
pub fn build_exit_master(
    host: &Host,
    jump: Option<&Host>,
    cm: &ControlMaster,
) -> Result<Option<Vec<String>>, SshSafetyError> {
    build_master_control(host, jump, cm, "exit")
}

/// Asks whether the terminal's shared connection is up. Talks only to the
/// local control socket — no network, nothing for a server to log — so it can
/// be polled every second while someone types a password.
pub fn build_check_master(
    host: &Host,
    jump: Option<&Host>,
    cm: &ControlMaster,
) -> Result<Option<Vec<String>>, SshSafetyError> {
    build_master_control(host, jump, cm, "check")
}

/// ⚠️ Everything that goes into the control path's `%C` hash must match what
/// the terminal connected with: the port (`-p`) AND the jump host (`-J`).
/// ssh hashes `%l%h%p%r%j`, so a check that leaves out the jump names a
/// different socket and reports "no connection" for one that is up — which
/// made a password host behind a jump host wait for a login that had already
/// happened. Both come from the same helpers the terminal uses.
fn build_master_control(
    host: &Host,
    jump: Option<&Host>,
    cm: &ControlMaster,
    operation: &str,
) -> Result<Option<Vec<String>>, SshSafetyError> {
    validate(host, jump)?;
    if !multiplexing_supported() {
        return Ok(None);
    }
    let path = cm.socket_dir.join("%C");
    let mut args = vec!["-o".to_string(), format!("ControlPath={}", path.display())];
    args.extend(port_args(host));
    if let Some(j) = jump {
        args.push("-J".into());
        args.push(jump_spec(j));
    }
    args.extend(["-O".into(), operation.into(), "--".into(), destination(host)]);
    Ok(Some(args))
}

/// argv for an SFTP channel that has to log in BY ITSELF with a saved
/// password — Windows, where OpenSSH has no connection sharing.
///
/// `BatchMode` is deliberately off: it forbids the askpass helper that
/// delivers the password. One password prompt only, so a wrong saved password
/// costs the server one failed attempt, not three; and only password methods
/// are offered, so no key is tried and counted against the server's limit.
pub fn build_sftp_password(
    host: &Host,
    jump: Option<&Host>,
) -> Result<Vec<String>, SshSafetyError> {
    validate(host, jump)?;
    let mut args = shared_options(host, jump);
    for option in [
        "BatchMode=no",
        "NumberOfPasswordPrompts=1",
        "PreferredAuthentications=password,keyboard-interactive",
        "PubkeyAuthentication=no",
    ] {
        args.push("-o".into());
        args.push(option.into());
    }
    args.push("-s".into());
    args.push("--".into());
    args.push(destination(host));
    args.push("sftp".into());
    Ok(args)
}

/// How ssh names a server in `known_hosts`: the bare address on port 22,
/// `[address]:port` on any other port.
pub fn known_hosts_name(host: &Host) -> String {
    if host.port != 22 {
        format!("[{}]:{}", host.hostname, host.port)
    } else {
        host.hostname.clone()
    }
}

/// Where ssh keeps — and under what name it looks up — one server's key, as
/// ssh itself works it out from the user's `~/.ssh/config` (`ssh -G`).
///
/// ⚠️ Without this, a config with `HostKeyAlias` or its own
/// `UserKnownHostsFile` made "forget the old key" clean the default file
/// under the default name, report success, and change nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostKeyConfig {
    pub alias: Option<String>,
    pub files: Vec<String>,
}

/// argv for `ssh -G`: prints the configuration ssh would use for this host,
/// without connecting.
pub fn build_effective_config(host: &Host) -> Result<Vec<String>, SshSafetyError> {
    validate(host, None)?;
    let mut args = vec!["-G".to_string()];
    args.extend(port_args(host));
    args.push("--".into());
    args.push(destination(host));
    Ok(args)
}

/// The paths in ssh's `userknownhostsfile` line.
///
/// ⚠️ ssh prints the file list separated by blanks and WITHOUT quotes, and a
/// Windows user name often has one: `C:\Users\Some One/.ssh/known_hosts`. Cut
/// at every blank, "trust the new key" looked in `C:\Users\Some` and failed. So
/// a piece that does not start a full path belongs to the path before it.
fn split_file_list(value: &str) -> Vec<String> {
    let starts_a_path = |s: &str| {
        let b = s.as_bytes();
        s.starts_with(['/', '~', '\\'])
            || (b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'/' | b'\\'))
    };
    let mut files: Vec<String> = Vec::new();
    for piece in value.trim().split(' ') {
        match files.last_mut() {
            Some(last) if !starts_a_path(piece) && starts_a_path(last) => {
                last.push(' ');
                last.push_str(piece);
            }
            _ if piece.is_empty() => {}
            _ => files.push(piece.to_string()),
        }
    }
    files
}

/// Reads `hostkeyalias` and `userknownhostsfile` out of `ssh -G` output. The
/// caller only uses files that exist, and says so when the key is in none of
/// them rather than claiming success.
pub fn parse_effective_config(out: &str) -> HostKeyConfig {
    let mut cfg = HostKeyConfig::default();
    for line in out.lines() {
        let (key, value) = match line.split_once(' ') {
            Some(kv) => kv,
            None => continue,
        };
        match key.to_ascii_lowercase().as_str() {
            "hostkeyalias" if !value.trim().is_empty() && value.trim() != "none" => {
                cfg.alias = Some(value.trim().to_string());
            }
            "userknownhostsfile" => {
                cfg.files = split_file_list(value);
            }
            _ => {}
        }
    }
    cfg
}

/// The name ssh files this server's key under: its `HostKeyAlias` when the
/// config sets one, otherwise `host` / `[host]:port`.
pub fn host_key_name(host: &Host, cfg: &HostKeyConfig) -> String {
    cfg.alias.clone().unwrap_or_else(|| known_hosts_name(host))
}

/// Whether ssh's `Host key for <reported> has changed` is about this server.
/// The caller only ever asks about the session's own target and jump host,
/// so text in a terminal can never point the app at some other server.
pub fn reported_is(host: &Host, cfg: &HostKeyConfig, reported: &str) -> bool {
    let reported = reported.trim().to_ascii_lowercase();
    !reported.is_empty()
        && [host.hostname.clone(), known_hosts_name(host), host_key_name(host, cfg)]
            .iter()
            .any(|n| n.to_ascii_lowercase() == reported)
}

/// argv for `ssh-keygen` to forget one server's saved key in one file, so the
/// next connect asks to trust the key it presents now. ssh-keygen keeps the
/// previous file as `<file>.old`, so this is undoable.
pub fn build_forget_host_key(name: &str, file: &str) -> Vec<String> {
    vec!["-R".into(), name.into(), "-f".into(), file.into()]
}

/// argv for `ssh-keygen` to ask whether `file` holds a key for `name`
/// (exit 0 = yes).
pub fn build_find_host_key(name: &str, file: &str) -> Vec<String> {
    vec!["-F".into(), name.into(), "-f".into(), file.into()]
}

/// Resolve a jump host out of a host list, for callers holding a flat store.
pub fn resolve_jump(hosts: &[Host], id: Option<Uuid>) -> Option<&Host> {
    id.and_then(|id| hosts.iter().find(|h| h.id == id))
}

/// Wraps a value so a remote `sh -c` sees it as ONE literal argument.
///
/// Everything goes inside single quotes, and an embedded single quote is
/// closed, escaped and reopened (`'\''`) — the only byte that needs care,
/// because nothing else is special to the shell inside single quotes. File
/// names on a server are attacker-adjacent data: `a; rm -rf ~` and
/// `$(curl evil)` have to arrive as names, not as commands.
pub fn shell_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// argv for running ONE command on the remote host and collecting its output.
///
/// It joins the terminal's shared connection when there is one, so it needs
/// no second login, and runs under BatchMode so a host without one fails
/// instead of waiting on a password prompt nothing can answer.
pub fn build_exec(
    host: &Host,
    jump: Option<&Host>,
    cm: Option<&ControlMaster>,
    command: &str,
) -> Result<Vec<String>, SshSafetyError> {
    validate(host, jump)?;
    let mut args = shared_options(host, jump);
    args.extend(control_args(cm, false));
    args.push("-o".into());
    args.push("BatchMode=yes".into());
    args.push("--".into());
    args.push(destination(host));
    // The command is ONE argument: ssh would otherwise join the remaining
    // arguments with spaces and hand the result to the remote shell anyway,
    // which is the sort of re-splitting this code exists to avoid.
    args.push(command.to_string());
    Ok(args)
}
