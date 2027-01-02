// Keystrokes reach a terminal in the order they were typed.
//
// ⚠️ Every call to the Rust side is a request of its own, and two that are on
// their way at the same time can arrive swapped. On Windows 1 in 10 bursts of
// keys did: a person types too slowly for it, a password manager that types
// for you does not. So a terminal has one request on its way at a time, and
// what is typed meanwhile goes together in the next one.
//
// Pure: `node --test app/src/inOrder.test.ts`.

type Send = (id: string, text: string) => Promise<void>;

export function inOrder(send: Send): { send: Send; forget: (id: string) => void } {
  /** Terminals with a request on its way, and what was typed since. */
  const waiting = new Map<string, string>();

  return {
    send: async (id, text) => {
      const typed = waiting.get(id);
      if (typed !== undefined) {
        waiting.set(id, typed + text);
        return;
      }
      try {
        for (let next = text; next !== ""; next = waiting.get(id) ?? "") {
          waiting.set(id, "");
          await send(id, next);
        }
      } finally {
        // Also after a failure: the session is gone, and what was typed for it
        // must not turn up in front of the next key.
        waiting.delete(id);
      }
    },
    /** The terminal is being closed: what still waits has nowhere to go. */
    forget: (id) => void waiting.delete(id),
  };
}
