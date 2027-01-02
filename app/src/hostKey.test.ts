// Run with: node --test app/src/hostKey.test.ts
import { test } from "node:test";
import assert from "node:assert/strict";
import xterm from "@xterm/xterm";
import { findEarlyHangup, findHostKeyChange, findKeyPermissionProblem, isProgramPathTitle } from "./hostKey.ts";
import { screenText } from "./screenText.ts";

/** What the app reads: the raw output run through the same terminal it uses. */
async function shown(raw: string, cols = 120, rows = 30): Promise<string> {
  const term = new xterm.Terminal({ cols, rows, allowProposedApi: true });
  await new Promise<void>((done) => term.write(raw, done));
  const text = screenText(term.buffer.normal);
  term.dispose();
  return text;
}

// What OpenSSH prints when a saved server was reinstalled (address made up).
const WARNING = [
  "@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@",
  "@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @",
  "@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@",
  "IT IS POSSIBLE THAT SOMEONE IS DOING SOMETHING NASTY!",
  "The fingerprint for the ED25519 key sent by the remote host is",
  "SHA256:KWu/ZhGMtttMi2VGgFv5/DjhBCw0QKbMyBtbvi+t2kQ.",
  "Offending ECDSA key in /Users/someone/.ssh/known_hosts:138",
  "Host key for 203.0.113.7 has changed and you have requested strict checking.",
  "Host key verification failed.",
].join("\r\n");

test("finds the server and the new fingerprint", () => {
  assert.deepEqual(findHostKeyChange(WARNING, 255), {
    reported: "203.0.113.7",
    fingerprint: "SHA256:KWu/ZhGMtttMi2VGgFv5/DjhBCw0QKbMyBtbvi+t2kQ",
  });
});

test("a non-standard port comes through in ssh's own [host]:port form", () => {
  const w = WARNING.replace("203.0.113.7 has", "[s1.example.com]:2279 has");
  assert.equal(findHostKeyChange(w, 255)?.reported, "[s1.example.com]:2279");
});

test("survives Windows ConPTY colour and title codes", async () => {
  const w = "\x1b]0;C:\\ssh.exe\x07\x1b[?25l" + WARNING.replace(/\r\n/g, "\x1b[K\r\n");
  assert.equal(findHostKeyChange(await shown(w), 255)?.reported, "203.0.113.7");
});

test("ordinary output, or only half of the warning, is not a host key change", () => {
  assert.equal(findHostKeyChange("Welcome to Ubuntu\r\nroot@web:~# ", 255), null);
  assert.equal(findHostKeyChange("echo REMOTE HOST IDENTIFICATION HAS CHANGED", 255), null);
  assert.equal(findHostKeyChange("Host key for x has changed", 255), null);
});

test("only when the session ENDS on ssh's refusal, with ssh's exit code", () => {
  assert.equal(findHostKeyChange(WARNING, 0), null, "a logged-in session exiting 0");
  assert.equal(findHostKeyChange(WARNING, null), null);
  assert.equal(
    findHostKeyChange(WARNING + "\r\nroot@web:~# exit\r\n", 255),
    null,
    "printed during a session that then went on"
  );
});

test("the real warning captured from OpenSSH is recognised", () => {
  // Captured 2026-10-23 from a throwaway local sshd whose key was swapped.
  const real =
    "@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@\n" +
    "@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\n" +
    "@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@\n" +
    "IT IS POSSIBLE THAT SOMEONE IS DOING SOMETHING NASTY!\n" +
    "The fingerprint for the ED25519 key sent by the remote host is\n" +
    "SHA256:Em06bjQBmJ7VxyK0PBYf3FdegP9RkhJpi35vogx8Svg.\n" +
    "Offending ED25519 key in /tmp/kh:1\n" +
    "Host key for [127.0.0.1]:42722 has changed and you have requested strict checking.\n" +
    "Host key verification failed.\n";
  assert.deepEqual(findHostKeyChange(real, 255), {
    reported: "[127.0.0.1]:42722",
    fingerprint: "SHA256:Em06bjQBmJ7VxyK0PBYf3FdegP9RkhJpi35vogx8Svg",
  });
});

test("a key file other accounts can read is recognised, Windows or Mac", () => {
  // As Windows OpenSSH printed it for a user (2026-10-24).
  const win =
    "Bad permissions. Try removing permissions for user: NT AUTHORITY\\\\Authenticated Users (S-1-5-11) on file F:/Office-PC.\r\n" +
    "@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@\r\n" +
    "@         WARNING: UNPROTECTED PRIVATE KEY FILE!          @\r\n" +
    "@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@\r\n" +
    "Permissions for 'F:/Office-PC' are too open.\r\n" +
    "This private key will be ignored.\r\n" +
    'Load key "C:\\\\Users\\\\Jhinuk/Downloads/Office-PC": bad permissions\r\n' +
    "root@203.0.113.7: Permission denied (publickey,gssapi-keyex,gssapi-with-mic).\r\n";
  assert.deepEqual(findKeyPermissionProblem(win, 255), { path: "C:\\Users\\Jhinuk/Downloads/Office-PC" });
  const mac = 'WARNING: UNPROTECTED PRIVATE KEY FILE!\nLoad key "/Users/x/.ssh/id_ed25519": bad permissions\n';
  assert.equal(findKeyPermissionProblem(mac, 255)?.path, "/Users/x/.ssh/id_ed25519");
  assert.equal(findKeyPermissionProblem(mac, 0), null, "a session that logged in anyway");
  assert.equal(findKeyPermissionProblem("Permission denied (publickey).", 255), null);
});

// --- What Windows really sends ---------------------------------------------
// Captured 2027-01-02 from a Windows 11 console (build 26300, OpenSSH 9.5)
// through the app's own session code, byte for byte; only names are made up.
const WIN_START = "\x1b[6n\x1b[?9001h\x1b[?1004h\x1b[m\x1b]0;C:\\Windows\\System32\\OpenSSH\\ssh.exe\x07\x1b[?25h";
const WIN_END = "\x1b[?9001l\x1b[?1004l";
const WIN_CHANGED_LINES = [
  "@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@",
  "@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @",
  "@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@",
  "IT IS POSSIBLE THAT SOMEONE IS DOING SOMETHING NASTY!",
  "Someone could be eavesdropping on you right now (man-in-the-middle attack)!",
  "It is also possible that a host key has just been changed.",
  "The fingerprint for the ED25519 key sent by the remote host is",
  "SHA256:19cUN+E8SCLiFIoYswINn4aLPWMViVCoiUs2mN0S3k0.",
  "Please contact your system administrator.",
  "Add correct host key in C:\\\\Users\\\\Some One/.ssh/known_hosts to get rid of this message.",
  "Offending ED25519 key in C:\\\\Users\\\\Some One/.ssh/known_hosts:1",
  "Host key for [s1.example.com]:2279 has changed and you have requested strict checking.",
  "Host key verification failed.",
];
const WIN_CHANGED = {
  reported: "[s1.example.com]:2279",
  fingerprint: "SHA256:19cUN+E8SCLiFIoYswINn4aLPWMViVCoiUs2mN0S3k0",
};
const win = (lines: string[], cols = 120) =>
  shown(WIN_START + lines.map((l) => l + "\r\n").join("") + WIN_END, cols);

/** The same lines on a console that breaks them hard at `width`; `trim` also
 *  loses a blank that falls on the edge, as Windows 10 does. */
function broken(lines: string[], width: number, trim: boolean): string[] {
  return lines.flatMap((l) => {
    const out: string[] = [];
    for (let i = 0; i < l.length; i += width) out.push(l.slice(i, i + width));
    return trim ? out.map((r) => r.trimEnd()) : out;
  });
}

/** The same rows as an older console paints them: a cursor move to each row
 *  instead of a line break, and a move to the right for a run of blanks. */
function painted(lines: string[], cols: number): Promise<string> {
  return shown(
    "\x1b[2J\x1b[m\x1b[H\x1b]0;C:\\Windows\\System32\\OpenSSH\\ssh.exe\x07\x1b[?25h" +
    lines
      .map((l, i) => `\x1b[${i + 1};1H${l.replace(/ {2,}/g, (b) => `\x1b[${b.length}X\x1b[${b.length}C`)}\x1b[K`)
      .join("") +
    `\x1b[${lines.length + 1};1H\x1b[?25h`,
    cols,
    lines.length + 2
  );
}

test("the changed-key warning as Windows sends it", async () => {
  assert.deepEqual(findHostKeyChange(await win(WIN_CHANGED_LINES), 255), WIN_CHANGED);
});

test("the warning at the bottom of a narrow pane, where Windows sends characters twice", async () => {
  // Captured 2027-01-02, 23 columns by 8 rows. To make the terminal wrap, the
  // console goes back to the last column and sends that character AGAIN:
  // "SOM" + "MEONE". Right on the screen, hopeless as text.
  const raw = [
    "\x1b[6n\x1b[?9001h\x1b[?1004h\x1b[m\x1b]0;C:\\Windows\\System32\\OpenSSH\\ssh.exe\x07\x1b[?25h@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@\r\n",
    "@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\r\n",
    "@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@\r\n",
    "\x1b[7;23H@@@@@@@@@@@@@@\r\n",
    "IT IS POSSIBLE THAT SOM\r\n",
    "\x1b[7;23HMEONE IS DOING SOMETHING\r\n",
    "\x1b[7;23HG NASTY!\r\n",
    "Someone could be eavesd\r\n",
    "\x1b[7;23Hdropping on you right no\r\n",
    "\x1b[7;23How (man-in-the-middle at\r\n",
    "\x1b[7;23Httack)!\r\n",
    "It is also possible tha\r\n",
    "\x1b[7;23Hat a host key has just b\r\n",
    "\x1b[7;23Hbeen changed.\r\x1b[?25l\n",
    "The fingerprint for the\r\n",
    "\x1b[7;23He ED25519 key sent by th\r\n",
    "\x1b[7;23Hhe remote host is       \x1b[8;17H\x1b[?25h\r\n",
    "SHA256:19cUN+E8SCLiFIoY\r\n",
    "\x1b[7;23HYswINn4aLPWMViVCoiUs2mN0\r\n",
    "\x1b[7;23H0S3k0.\r\n",
    "Please contact your sys\r\n",
    "\x1b[7;23Hstem administrator.     \r\n",
    "Add correct host key in\r\n",
    "\x1b[7;23Hn bhterm-probe/kh_change\r\n",
    "\x1b[7;23Hed to get rid of this me\r\n",
    "\x1b[7;23Hessage.\r\n",
    "Offending ED25519 key i\r\n",
    "\x1b[7;23Hin bhterm-probe/kh_chang\r\n",
    "\x1b[7;23Hged:1\r\n",
    "Host key for 127.0.0.1 \r\n",
    "\x1b[7;23H has changed and you hav\r\n",
    "\x1b[7;23Hve requested strict chec\r\n",
    "\x1b[7;23Hcking.\r\n",
    "Host key verification f\r\n",
    "\x1b[7;23Hfailed.\r\n",
    WIN_END,
  ].join("");
  assert.ok(raw.includes("SOM\r\n\x1b[7;23HMEONE"), "the capture shows the doubled character");
  assert.deepEqual(findHostKeyChange(await shown(raw, 23, 8), 255), {
    reported: "127.0.0.1",
    fingerprint: WIN_CHANGED.fingerprint,
  });
});

test("the warning is read the same when the terminal itself wraps it", async () => {
  for (const cols of [18, 23, 40, 59, 60, 72]) {
    assert.deepEqual(findHostKeyChange(await win(WIN_CHANGED_LINES, cols), 255), WIN_CHANGED, `${cols} columns`);
  }
});

test("the changed-key warning survives being broken at any pane width", async () => {
  for (let width = 20; width <= 120; width++) {
    for (const trim of [false, true]) {
      const lines = broken(WIN_CHANGED_LINES, width, trim);
      assert.deepEqual(findHostKeyChange(await win(lines, width), 255), WIN_CHANGED, `width ${width}, trim ${trim}`);
      assert.deepEqual(findHostKeyChange(await painted(lines, width), 255), WIN_CHANGED, `painted, width ${width}, trim ${trim}`);
    }
  }
});

test("a warning the server could have printed itself gets no offer", () => {
  // A server may show text before the login. What follows it is ssh noticing
  // that the connection is gone — the second line is how that reads behind a
  // jump host, and is also how a real changed JUMP key ends (OpenSSH 10.6).
  for (const after of ["Connection closed by 203.0.113.7 port 22", "Connection closed by UNKNOWN port 65535"]) {
    assert.equal(findHostKeyChange(WARNING + `\r\n${after}\r\n`, 255), null, after);
  }
});

test("a file name that looks like a fingerprint is not shown as one", () => {
  const decoy = "SHA256:" + "A".repeat(43);
  const md5 = WIN_CHANGED_LINES.map((l) =>
    l.startsWith("SHA256:") ? "MD5:16:27:ac:a5:76:28:2d:36:63:1b:56:4d:eb:df:a6:48." : l.replace("known_hosts", decoy)
  );
  assert.deepEqual(findHostKeyChange(md5.join("\n"), 255), { reported: WIN_CHANGED.reported, fingerprint: null });
});

test("a logged-in session that shows the words gets no offer, broken lines or not", async () => {
  const login = ["Welcome to Ubuntu", "root@web:~# cat warning.txt", ...WIN_CHANGED_LINES];
  for (const width of [30, 40, 59, 72, 100]) {
    const after = async (more: string[]) =>
      findHostKeyChange(await win(broken([...login, ...more], width, true), width), 255);
    assert.equal(await after(["root@web:~# exit 255", "logout"]), null, `width ${width}`);
    assert.equal(await after(["root@web:~#"]), null, `width ${width}, connection lost at the prompt`);
  }
  // All on one row: not ssh's own closing line.
  const quoted =
    "echo Host key for x has changed and you have requested strict checking. Host key verification failed.";
  assert.equal(findHostKeyChange(await win([...WIN_CHANGED_LINES.slice(0, 3), quoted]), 255), null);
  // An unknown key ends on the same words, without the warning.
  assert.equal(findHostKeyChange(await win(["Host key verification failed."]), 255), null);
});

test("the fingerprint shown is the one of THIS refusal, not an earlier one", async () => {
  const earlier = WIN_CHANGED_LINES.map((l) => l.replace("19cUN", "AAAAA"));
  const got = findHostKeyChange(await win([...earlier, ...WIN_CHANGED_LINES]), 255);
  assert.equal(got?.fingerprint, WIN_CHANGED.fingerprint);
});

test("an unprotected key file, as Windows sends it and at any pane width", async () => {
  const lines = [
    "Bad permissions. Try removing permissions for user: NT AUTHORITY\\\\Authenticated Users (S-1-5-11) on file C:/Users/someone/keys/office.pem.",
    "@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@",
    "@         WARNING: UNPROTECTED PRIVATE KEY FILE!          @",
    "@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@",
    "Permissions for 'C:\\\\Users\\\\someone\\\\keys\\\\office.pem' are too open.",
    "It is required that your private key files are NOT accessible by others.",
    "This private key will be ignored.",
    'Load key "C:\\\\Users\\\\someone\\\\keys\\\\office.pem": bad permissions',
    "root@203.0.113.7: Permission denied (publickey,password,keyboard-interactive).",
  ];
  const want = { path: "C:\\Users\\someone\\keys\\office.pem" };
  assert.deepEqual(findKeyPermissionProblem(await win(lines), 255), want);
  for (let width = 20; width <= 120; width++) {
    const rows = broken(lines, width, true);
    assert.deepEqual(findKeyPermissionProblem(await win(rows, width), 255), want, `width ${width}`);
    assert.deepEqual(findKeyPermissionProblem(await painted(rows, width), 255), want, `painted ${width}`);
  }
});

test("a server that hangs up early, in Windows' own words and at any pane width", async () => {
  // Captured 2027-01-02, one per way of hanging up.
  const cases = [
    ["kex_exchange_identification: read: Connection reset", "Connection reset by 203.0.113.9 port 9154"],
    [
      "kex_exchange_identification: read: Connection aborted",
      "banner exchange: Connection to 203.0.113.9 port 9154: Connection aborted",
    ],
    ["Connection closed by 203.0.113.9 port 9154"],
  ];
  for (const lines of cases) {
    assert.equal(findEarlyHangup(await win(lines), 255), true, lines[0]);
    for (let width = 20; width <= 120; width++) {
      const at = `${lines[0]} at ${width}`;
      assert.equal(findEarlyHangup(await win(broken(lines, width, true), width), 255), true, at);
      assert.equal(findEarlyHangup(await painted(broken(lines, width, false), width), 255), true, `painted ${at}`);
    }
    const nested = ["Welcome to Ubuntu", "root@web:~# ssh other", ...lines, "root@web:~# exit 255", "logout"];
    assert.equal(findEarlyHangup(await win(nested), 255), false, "a nested ssh inside a logged-in session");
  }
  // The polite close counts only when ssh said nothing else at all: after a
  // password prompt the login HAD started.
  assert.equal(
    findEarlyHangup(await win(["root@203.0.113.9's password: ", "Connection closed by 203.0.113.9 port 22"]), 255),
    false
  );
  assert.equal(findEarlyHangup(await win(["ssh: connect to host x port 22: Connection refused"]), 255), false);
  assert.equal(findEarlyHangup(await win(["Connection to 203.0.113.9 closed by remote host."]), 255), false);
});

test("a program path is not a useful tab title; a shell's title is", () => {
  assert.ok(isProgramPathTitle("C:\\WINDOWS\\System32\\OpenSSH\\ssh.EXE"));
  assert.ok(isProgramPathTitle("C:/Windows/System32/cmd.exe"));
  assert.ok(!isProgramPathTitle("/usr/bin/tools"), "a real directory keeps its title");
  assert.ok(!isProgramPathTitle("D:\\builds\\setup.exe"), "only console programs are dropped");
  assert.ok(!isProgramPathTitle("root@web: ~"));
  assert.ok(!isProgramPathTitle("root@web: /var/www"));
  assert.ok(!isProgramPathTitle("Contabo"));
});

test("a server that hangs up before SSH starts is recognised", () => {
  // As ssh printed it for a real server (2026-10-28, address made up).
  const reset = "kex_exchange_identification: read: Connection reset by peer\r\nConnection reset by 203.0.113.9 port 9154\r\n";
  assert.equal(findEarlyHangup(reset, 255), true);
  assert.equal(findEarlyHangup("kex_exchange_identification: Connection closed by remote host\r\n", 255), true);
  assert.equal(findEarlyHangup(reset, 0), false, "ssh exits 255 when it fails");
  assert.equal(findEarlyHangup("ssh: connect to host x port 22: Connection refused\r\n", 255), false);
  const nested =
    "Welcome to Ubuntu\r\nroot@web:~# ssh other\r\n" + reset + "root@web:~# exit 255\r\nlogout\r\n";
  assert.equal(findEarlyHangup(nested, 255), false, "a nested ssh inside a logged-in session");
});
