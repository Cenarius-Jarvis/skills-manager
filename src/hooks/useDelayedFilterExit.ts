import { useCallback, useEffect, useMemo, useRef, useState } from "react";

/** Hold a toggled item in place so adjacent cards do not shift under the cursor. */
export const FILTER_EXIT_PAUSE_MS = 900;
/** Smooth fade-out duration before removing the item from the filtered list. */
export const FILTER_EXIT_FADE_MS = 250;

export type DelayedExitPhase = "pausing" | "fading";

interface ExitTimers {
  pauseId: number;
  fadeId?: number;
}

interface ScopedPhases {
  resetKey: string;
  phases: Record<string, DelayedExitPhase>;
}

/**
 * Keeps recently toggled items visible in a filtered view for a short grace
 * window (`900ms` pause + `250ms` fade-out) to prevent accidental clicks when
 * cards shift immediately. Re-toggling the same item during the pause cancels
 * the exit so the user can undo effortlessly.
 */
export function useDelayedFilterExit(isFiltered: boolean, resetKey: string) {
  const [scoped, setScoped] = useState<ScopedPhases>({
    resetKey,
    phases: {},
  });
  const timersRef = useRef<Map<string, ExitTimers>>(new Map());

  const clearTimersFor = useCallback((key: string) => {
    const entry = timersRef.current.get(key);
    if (!entry) return;
    window.clearTimeout(entry.pauseId);
    if (entry.fadeId !== undefined) {
      window.clearTimeout(entry.fadeId);
    }
    timersRef.current.delete(key);
  }, []);

  const clearAllTimers = useCallback(() => {
    for (const entry of timersRef.current.values()) {
      window.clearTimeout(entry.pauseId);
      if (entry.fadeId !== undefined) {
        window.clearTimeout(entry.fadeId);
      }
    }
    timersRef.current.clear();
  }, []);

  useEffect(() => {
    clearAllTimers();
  }, [resetKey, clearAllTimers]);

  useEffect(() => clearAllTimers, [clearAllTimers]);

  const activePhases = useMemo(
    () => (scoped.resetKey === resetKey ? scoped.phases : {}),
    [scoped, resetKey]
  );

  const cancel = useCallback(
    (key: string) => {
      clearTimersFor(key);
      setScoped((prev) => {
        if (prev.resetKey !== resetKey) {
          return { resetKey, phases: {} };
        }
        if (!(key in prev.phases)) return prev;
        const next = { ...prev.phases };
        delete next[key];
        return { resetKey, phases: next };
      });
    },
    [clearTimersFor, resetKey]
  );

  const clearAll = useCallback(() => {
    clearAllTimers();
    setScoped({ resetKey, phases: {} });
  }, [clearAllTimers, resetKey]);

  const markToggled = useCallback(
    (key: string, willLeaveFilter: boolean) => {
      if (!isFiltered || !willLeaveFilter) {
        cancel(key);
        return;
      }

      clearTimersFor(key);
      setScoped((prev) => ({
        resetKey,
        phases: {
          ...(prev.resetKey === resetKey ? prev.phases : {}),
          [key]: "pausing",
        },
      }));

      const pauseId = window.setTimeout(() => {
        setScoped((prev) => {
          if (prev.resetKey !== resetKey || !(key in prev.phases)) return prev;
          return {
            resetKey,
            phases: { ...prev.phases, [key]: "fading" },
          };
        });

        const fadeId = window.setTimeout(() => {
          timersRef.current.delete(key);
          setScoped((prev) => {
            if (prev.resetKey !== resetKey || !(key in prev.phases)) return prev;
            const next = { ...prev.phases };
            delete next[key];
            return { resetKey, phases: next };
          });
        }, FILTER_EXIT_FADE_MS);

        const existing = timersRef.current.get(key);
        if (existing) {
          existing.fadeId = fadeId;
        }
      }, FILTER_EXIT_PAUSE_MS);

      timersRef.current.set(key, { pauseId });
    },
    [isFiltered, cancel, clearTimersFor, resetKey]
  );

  const getPhase = useCallback(
    (key: string): DelayedExitPhase | undefined => activePhases[key],
    [activePhases]
  );

  const isHeldVisible = useCallback(
    (key: string): boolean => key in activePhases,
    [activePhases]
  );

  return {
    markToggled,
    cancel,
    clearAll,
    getPhase,
    isHeldVisible,
  };
}

export function delayedExitClassName(phase: DelayedExitPhase | undefined): string {
  if (phase === "pausing") {
    return "opacity-75 border-dashed transition-all duration-200";
  }
  if (phase === "fading") {
    return "opacity-0 scale-[0.98] pointer-events-none transition-all duration-[250ms]";
  }
  return "";
}
