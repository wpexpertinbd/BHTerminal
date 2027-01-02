// Run with: node --test app/src/inOrder.test.ts
import { test } from "node:test";
import assert from "node:assert/strict";
import { inOrder } from "./inOrder.ts";

const sleep = (ms: number) => new Promise<void>((r) => setTimeout(r, ms));

/** A transport like the one on Windows: each request takes its own time. */
function unevenTransport() {
  const arrived = new Map<string, string>();
  let n = 0;
  let requests = 0;
  const send = async (id: string, text: string) => {
    requests++;
    await sleep([7, 1, 4, 0, 9, 2][n++ % 6]);
    arrived.set(id, (arrived.get(id) ?? "") + text);
  };
  return { send, arrived, requests: () => requests };
}

const TEXT = "correct horse battery staple 0123456789";

test("the transport in these tests really does swap keys", async () => {
  const t = unevenTransport();
  await Promise.all([...TEXT].map((c) => t.send("a", c)));
  assert.notEqual(t.arrived.get("a"), TEXT);
});

test("a burst of keys arrives in order, in two terminals at once", async () => {
  const t = unevenTransport();
  const { send: write } = inOrder(t.send);
  for (const c of TEXT) {
    write("a", c);
    write("b", c.toUpperCase());
  }
  await sleep(150);
  assert.equal(t.arrived.get("a"), TEXT);
  assert.equal(t.arrived.get("b"), TEXT.toUpperCase());
  assert.ok(t.requests() < 10, `keys typed meanwhile go together: ${t.requests()} requests`);
});

test("keys that come while the last request is ending are neither lost nor held back", async () => {
  const t = unevenTransport();
  const { send: write } = inOrder(t.send);
  let typed = "";
  for (let i = 0; i < 60; i++) {
    const c = String.fromCharCode(97 + (i % 26));
    typed += c;
    write("a", c);
    await sleep(i % 4);
  }
  await sleep(50);
  assert.equal(t.arrived.get("a"), typed);
});

test("a single key goes out at once", () => {
  const sent: string[] = [];
  const { send: write } = inOrder(async (_, text) => void sent.push(text));
  write("a", "x");
  assert.deepEqual(sent, ["x"]);
});

test("a failed request is reported, and what waited behind it is dropped", async () => {
  const sent: string[] = [];
  let broken = true;
  const { send: write } = inOrder(async (_, text) => {
    await sleep(1);
    if (broken) throw new Error("no such terminal");
    sent.push(text);
  });
  const first = write("a", "1");
  const second = write("a", "2");
  await assert.rejects(first, /no such terminal/);
  await second;
  broken = false;
  await write("a", "3");
  assert.deepEqual(sent, ["3"]);
});

test("closing a terminal drops what still waits for it", async () => {
  const t = unevenTransport();
  const { send: write, forget } = inOrder(t.send);
  const first = write("a", "1");
  write("a", "23");
  write("b", "x");
  forget("a");
  await first;
  await sleep(30);
  assert.equal(t.arrived.get("a"), "1");
  assert.equal(t.arrived.get("b"), "x");
});
