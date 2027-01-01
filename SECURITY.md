# Security

BHTerminal handles SSH/SFTP/VNC credentials, so security is taken seriously.

## Reporting a vulnerability

Please **do not** open a public issue for security problems. Report them privately through
GitHub's [private vulnerability reporting](https://github.com/wpexpertinbd/BHTerminal/security/advisories/new) (or contact
[BiswasHost](https://www.biswashost.com)) with details and steps to reproduce.
You'll get a response as soon as possible.

## How BHTerminal protects your data

- **Passwords and key passphrases live only in an encrypted vault file**
  (`secrets.json`, AES-GCM, owner-only) — never in the app's `sessions.json`,
  never in logs. The config file stores only a host's UUID, which the app uses
  to look the secret up. (Not the OS keychain: a self-signed app looks like a
  new application to the macOS Keychain after every update, so it re-prompted
  constantly.)
- **A saved password belongs to the server it was saved for.** Changing a
  host's address, port, user or jump host forgets its saved password unless a
  new one is typed — so a host cannot be quietly re-pointed at someone else's
  server to collect the real password.
- **The terminal runs your system `/usr/bin/ssh`** inside a pty, so host-key
  verification, known-hosts, your keys, and your SSH agent all work exactly as
  they do in Terminal.app. BHTerminal does not reimplement the SSH transport for
  interactive sessions.
- **The SFTP pane also runs over your real `ssh`** (the SFTP subsystem,
  reusing the terminal's authenticated connection), so it authenticates with
  your keys / agent / passphrase / 2FA / ProxyJump and gets the same
  `~/.ssh/known_hosts` host-key verification as the terminal — no separate
  credential path.
- **Argument-injection hardened.** Hostnames/usernames are allow-list validated
  (rejecting values like `-oProxyCommand=…`), and every `ssh` invocation ends
  option parsing with `--` before the destination, so a crafted host can't turn
  into a `ProxyCommand` and execute a command.
- **Imports are treated as untrusted.** Session/credential imports
  (MobaXterm / SSH config) re-validate every hostname and username before a host
  is saved, and clamp/strip imported names.
- **VNC clipboard sharing is off by default** (opt-in per host), since a hostile
  VNC server could otherwise read or poison the local clipboard.
- **Hardened Runtime** is enabled on release builds.

## Updates and the webview's network reach

The update check reads `https://api.github.com/repos/wpexpertinbd/BHTerminal/releases/latest`
and nothing else. That one origin is named in `connect-src`, and it is the entire
network reach of the webview: no remote content is ever loaded into it, and every
other origin is refused by the CSP.

The response is judged in Rust, not in the webview. The version comparison is
numeric (so 1.10 is newer than 1.9), and the installer is matched to this platform
and architecture. The webview cannot name a URL: it can only ask for the update
that was found, or for its page.

**Every installer is signed by BiswasHost.** Beside each one is a `.sig` file: an
Ed25519 signature over the app's name, the file's name (and so its version) and its
SHA-256. The private key is not on GitHub, so somebody who got into the release page
still could not make a file the app opens, nor pass off an old version as a new one.

When you click **Install**, BHTerminal downloads the file over HTTPS from this
repository's releases, into a new folder only you can open, and checks the
signature. A file that fails is deleted and never opened. A release without a
signature is not offered for install at all, only its page.

Nothing is installed silently. On macOS and Windows the system's own installer opens
and asks; on Linux the checked package is shown to you.

## Master password

Optional, and asked about once. Without one, the vault's key sits beside it in
an owner-only file and the app unlocks by itself: that protects a **copy** of
the data folder (a backup, a synced folder), not someone using your account.

With one, the key is sealed under the master password (PBKDF2-HMAC-SHA256,
600,000 iterations, AES-GCM). "Remember on this computer" (off by default)
keeps the plain key on that computer, which is the same protection as having no
master password there; left off, nothing on disk opens the vault until the
password is typed. Setting, changing or un-remembering it moves the vault to a
**new** key, so an old copy of the plain key opens nothing saved since.
Changing it, removing it, and exporting saved passwords all need it.

What it does **not** do, stated plainly:

- It is asked when BHTerminal **starts**. Closing the window keeps the app
  running in the menu bar, unlocked; quit it to lock.
- While unlocked, the app is your account: it has a local shell. Lock your
  computer when you walk away.
- The host list (`sessions.json`) is not encrypted — names and addresses are
  visible without the master password, and "Forgot it?" opens the app with the
  host list and an empty password store. The locked passwords are moved aside,
  not destroyed.
- A forgotten master password **cannot be recovered**, by you or by BHTerminal.
- Anyone at an unlocked app with no master password set can set one — and lock
  you out of the saved passwords. Set one yourself if that matters to you.

## The file pane and saved passwords

On macOS and Linux the file pane rides the terminal's own connection, so it
never sends a password itself: for a password host it waits — on the local
control socket, which costs the server nothing — until the terminal's login
has finished. (An earlier build dialled the server every 1.2 s while you typed;
that is dozens of failed logins and what trips fail2ban / OpenSSH's own
penalties.)

On Windows OpenSSH cannot share a connection, so the file pane signs in on its
own with the saved password, exactly once. The password goes to that one ssh
process through ssh's standard `SSH_ASKPASS` mechanism, with BHTerminal itself
as the helper:

- It is handed over in the child's **environment**, never on a command line
  (where `tasklist`/`ps` would show it). Same-user processes could read that
  environment — the same trust as the saved-password vault in memory.
- The helper answers **only** the account-password prompt for the exact
  `user@host` it was started for. It refuses passphrases, host-key questions,
  codes, password changes and — importantly — a **jump host's** own prompt,
  because ssh passes its environment on to anything it starts. Through a jump
  host the Windows file pane does not sign in by itself.
- Note that `StrictHostKeyChecking no` in your own `~/.ssh/config` would let
  ssh send a password to an unverified host; that is your setting, not ours.

## Backups

A backup holding saved passwords is always encrypted (AES-GCM under a PBKDF2 key,
600,000 iterations) and a password is required — the master password by default
when one is set, or a passphrase of your own. It is not optional: writing
secrets in the clear would undo the vault. Backup files are written owner-only (0600 on
macOS and Linux). A backup exported WITHOUT secrets is plain, readable JSON and
contains no credentials at all; that is the one to use for moving a host list
between computers.

Importing from MobaXterm or an `ssh_config` treats the file as untrusted input:
names are stripped of control characters and clamped in length, and every hostname
and username is re-checked against the ssh argument allow-list, so a crafted export
cannot smuggle an option such as `-oProxyCommand=…` into a saved host.

## Signing & notarization

BHTerminal is **self-signed and not notarized** (no paid Apple Developer
account). On first launch macOS flags it as an unverified developer; you approve
it once via **System Settings → Privacy & Security → Open Anyway**. See the main
[`macos/README.md`](macos/README.md). The signature is intact — verify with
`codesign --verify --deep --strict /Applications/BHTerminal.app`.

## Sensitive files, your side

MobaXterm's stored-passwords export is a **plaintext** file containing all your
passwords. After importing it into BHTerminal, **delete it** — the app's copy is
safe in its encrypted vault.
