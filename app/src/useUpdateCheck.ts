import { useCallback, useEffect, useState } from "react";
import { api, type Available } from "./api";

/** GitHub allows 60 unauthenticated calls an hour per IP, and this runs on
 *  every launch, so an automatic check is throttled. A check the user asked
 *  for always runs. */
const THROTTLE_MS = 30 * 60 * 1000;
const LAST_CHECK_KEY = "bhterminal.lastUpdateCheck";

export interface UpdateState {
  available: Available | null;
  /** Only set for a check the user asked for: an automatic one stays silent. */
  error: string | null;
  checking: boolean;
  /** True once a manual check has come back with nothing newer. */
  upToDate: boolean;
}

/** The download that follows a found update. Kept apart from the check, so a
 *  check running meanwhile cannot wipe its result. */
interface InstallState {
  /** The release it is about: a later check can find a newer one meanwhile. */
  version: string | null;
  installing: boolean;
  /** What to do next, or why it failed. */
  installNote: string | null;
}

const NO_INSTALL: InstallState = { version: null, installing: false, installNote: null };

export function useUpdateCheck(currentVersionSink?: (v: string) => void) {
  const [state, setState] = useState<UpdateState>({
    available: null,
    error: null,
    checking: false,
    upToDate: false,
  });

  const [installState, setInstall] = useState<InstallState>(NO_INSTALL);

  const install = useCallback(async (version: string) => {
    setInstall({ version, installing: true, installNote: null });
    let installNote: string;
    try {
      installNote = await api.updateInstall();
    } catch (e) {
      installNote = String(e instanceof Error ? e.message : e);
    }
    setInstall({ version, installing: false, installNote });
  }, []);

  const check = useCallback(
    async (manual: boolean) => {
      if (!manual) {
        const last = Number(localStorage.getItem(LAST_CHECK_KEY) ?? 0);
        if (Date.now() - last < THROTTLE_MS) return;
      }
      setState((s) => ({ ...s, checking: true, error: null, upToDate: false }));
      try {
        const query = await api.updateQuery();
        currentVersionSink?.(query.currentVersion);
        const res = await fetch(query.url, {
          headers: { Accept: "application/vnd.github+json" },
        });
        // Record the attempt even when it failed, so a rate-limited or
        // offline launch does not retry on every window focus.
        localStorage.setItem(LAST_CHECK_KEY, String(Date.now()));
        if (!res.ok) {
          throw new Error(
            res.status === 403
              ? "GitHub rate-limited the check — try again in a few minutes."
              : `Couldn't reach GitHub (HTTP ${res.status}).`
          );
        }
        const found = await api.updateEvaluate(await res.text());
        // "You are up to date" is an ANSWER, so it is only shown to someone
        // who asked. The automatic check on launch stays silent unless there
        // is actually something new.
        setState({ available: found, error: null, checking: false, upToDate: manual && !found });
      } catch (e) {
        // An automatic check fails silently; only a requested one reports.
        setState((s) => ({
          ...s,
          checking: false,
          error: manual ? String(e instanceof Error ? e.message : e) : null,
        }));
      }
    },
    [currentVersionSink]
  );

  useEffect(() => {
    check(false);
  }, [check]);

  return {
    ...state,
    installing: installState.installing,
    installNote: installState.version === state.available?.version ? installState.installNote : null,
    install,
    checkNow: () => check(true),
    dismiss: () => setState((s) => ({ ...s, available: null })),
  };
}
