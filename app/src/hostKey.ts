// Recognising ssh's "REMOTE HOST IDENTIFICATION HAS CHANGED!" refusal in what a
// terminal shows, so the app can offer to trust the new key instead of leaving
// the user to edit known_hosts by hand.
//
// Every `output` here is text read from the screen (`screenText`), not the raw
// stream: see screenText.ts for why.
//
// Pure functions only: `node --test app/src/hostKey.test.ts`.

export interface HostKeyChange {
  /** The server as ssh named it: "203.0.113.7" or "[example.com]:2279". */
  reported: string;
  /** "SHA256:…" of the key the server sent now, when ssh printed it. */
  fingerprint: string | null;
}

/** The lines that hold something, trimmed. */
function written(text: string): string {
  return text.split("\n").map((l) => l.trim()).filter(Boolean).join("\n");
}

/**
 * A pattern for one of ssh's own sentences that still matches when the console
 * broke it over two lines. A row the terminal wrapped itself is already joined,
 * but older Windows consoles break a long line hard at the width of the window
 * — in the middle of a word, and losing a blank that falls there — so in a
 * narrow pane "…requested st / rict checking" really is two lines.
 */
function across(sentence: string): string {
  return sentence
    .split(" ")
    .map((word) => [...word].map((c) => c.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")).join("\\n?"))
    .join("[ \\n]+");
}

/** A server's name or address, and a port number, possibly broken likewise. */
const NAME = "\\S(?:\\n?\\S)*?";
const PORT = "\\d(?:\\n?\\d)*";

const unbroken = (s: string) => s.replace(/\n/g, "");

const CHANGED_BANNER = new RegExp(across("REMOTE HOST IDENTIFICATION HAS CHANGED"), "g");
/** Only the one on ssh's own line about it: a file name can look like one. */
const FINGERPRINT = new RegExp(
  `${across("sent by the remote host is")}[ \\n]*(${across("SHA256:")}(?:\\n?[A-Za-z0-9+/]){43})`
);
/** ssh's last words when it refuses a changed key: its own two lines, then
 *  nothing.
 *
 *  ⚠️ A changed JUMP host key ends with one line more ("Connection closed by
 *  UNKNOWN port 65535") and is deliberately not accepted. The target behind a
 *  jump host may show text before the login, so a bad one could print this
 *  whole warning itself, hang up, and have the app forget the jump host's key. */
const CHANGED_ENDING = new RegExp(
  `(?:^|\\n)${across("Host key for ")}(${NAME})${across(" has changed and you have requested strict checking.")}` +
    `\\n${across("Host key verification failed.")}$`
);

/**
 * The change ssh refused to connect over, or null.
 *
 * Only the shape ssh itself leaves behind counts: the banner, its own
 * "Host key for X has changed" line, the session ENDING on "Host key
 * verification failed." right after it, and ssh's exit code 255. A logged-in
 * session that merely prints the words and carries on, or ends some other way,
 * does not get a "trust the new key" offer.
 */
export function findHostKeyChange(output: string, exitCode: number | null): HostKeyChange | null {
  if (exitCode !== 255) return null;
  const text = written(output);
  const ending = CHANGED_ENDING.exec(text);
  if (!ending) return null;
  // The warning that belongs to this refusal is the last one before it.
  const banner = [...text.slice(0, ending.index).matchAll(CHANGED_BANNER)].pop();
  if (!banner) return null;
  const fp = FINGERPRINT.exec(text.slice(banner.index, ending.index));
  return { reported: unbroken(ending[1]), fingerprint: fp ? unbroken(fp[1]) : null };
}

/** ssh ignored the saved key because other accounts can read the file. */
export interface KeyPermissionProblem {
  /** The key file as ssh named it, for the message only — the fix itself
   *  always uses the key path saved on the host. */
  path: string;
}

const UNPROTECTED = new RegExp(across("UNPROTECTED PRIVATE KEY FILE"));
const BAD_PERMISSIONS = new RegExp(`${across('Load key "')}([^"]+)${across('": bad permissions')}`);

/**
 * "UNPROTECTED PRIVATE KEY FILE!" in a session that then failed. The fix it
 * leads to only ever tightens the permissions of the host's own key file, so
 * matching is deliberately simple.
 */
export function findKeyPermissionProblem(output: string, exitCode: number | null): KeyPermissionProblem | null {
  if (exitCode === 0) return null;
  const text = written(output);
  if (!UNPROTECTED.test(text)) return null;
  const load = BAD_PERMISSIONS.exec(text);
  return load ? { path: unbroken(load[1]).replace(/\\\\/g, "\\") } : null;
}

/**
 * A window title that is just the path of a program, like Windows' ssh
 * setting `C:\WINDOWS\System32\OpenSSH\ssh.exe`. Such a title says nothing
 * about the session, so the tab keeps the host's name instead.
 */
export function isProgramPathTitle(title: string): boolean {
  const t = title.trim();
  // Only the console programs that title a window with their own path —
  // a working directory that happens to end in ".exe" keeps its title.
  return /^[A-Za-z]:[\\/](?:.*[\\/])?(ssh|cmd|powershell|pwsh|conhost|wsl|bash)\.exe$/i.test(t);
}

/** ssh's closing line: "Connection reset by 203.0.113.9 port 22". */
const GONE =
  `${across("Connection ")}(?:${across("reset")}|${across("closed")})` +
  `${across(" by ")}${NAME}${across(" port ")}${PORT}`;
/** What ssh says when it never got the server's first line. Windows words the
 *  same failures its own way: "Connection reset", "Connection aborted". */
const NO_GREETING = [
  "kex_exchange_identification: read: Connection reset by peer",
  "kex_exchange_identification: read: Connection reset",
  "kex_exchange_identification: read: Connection aborted",
  "kex_exchange_identification: Connection closed by remote host",
].map(across).join("|");
const BANNER_EXCHANGE =
  `${across("banner exchange: Connection to ")}${NAME}${across(" port ")}${PORT}` +
  `\\n?(?:${["reset by peer", "reset", "aborted"].map((w) => across(`: Connection ${w}`)).join("|")})`;
/** At most three rows before it: a logged-in session that later shows the same
 *  words (a nested ssh inside it) has a whole session of output before them,
 *  and must not be blamed on this server. */
const HANGUP_WITH_REASON = new RegExp(
  `^(?:[^\\n]*\\n){0,3}?(?:${NO_GREETING})(?:\\n(?:${GONE}|${BANNER_EXCHANGE}))*$`
);
/** Current ssh says only this when the server closes politely (which is how
 *  OpenSSH's own per-address penalty refuses): one line, and nothing else. */
const HANGUP_ALONE = new RegExp(`^${GONE}$`);

/**
 * The server accepted the connection and hung up before SSH even started
 * (`kex_exchange_identification: … Connection reset by peer` / `… closed by
 * remote host`, or just `Connection closed by … port …`). It is the server
 * refusing THIS client — usually a temporary per-address block after failed
 * logins, an access rule, or a broken sshd — and every SSH client shows the
 * same, so the tab says so in plain words.
 */
export function findEarlyHangup(output: string, exitCode: number | null): boolean {
  if (exitCode !== 255) return false;
  const text = written(output);
  return HANGUP_ALONE.test(text) || HANGUP_WITH_REASON.test(text);
}
