import { useFocusEffect } from "expo-router";
import { useCallback, useRef, useState } from "react";
import { errorText } from "@pons/client";

export interface Polled<T> {
  data: T | null;
  error: string | null;
  loading: boolean;
  reload: () => Promise<void>;
}

/**
 * Load on focus, then every `intervalMs` while the screen is focused.
 * Keeps the last good data when a reload fails.
 */
export function usePoll<T>(load: () => Promise<T>, deps: readonly unknown[], intervalMs = 0): Polled<T> {
  const [data, setData] = useState<T | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const loadRef = useRef(load);
  loadRef.current = load;
  const seq = useRef(0);

  const reload = useCallback(async () => {
    const mine = ++seq.current;
    try {
      const next = await loadRef.current();
      if (mine !== seq.current) return;
      setData(next);
      setError(null);
    } catch (e) {
      if (mine === seq.current) setError(errorText(e));
    } finally {
      if (mine === seq.current) setLoading(false);
    }
  }, []);

  useFocusEffect(
    useCallback(() => {
      void reload();
      const id = intervalMs > 0 ? setInterval(() => void reload(), intervalMs) : null;
      return () => {
        seq.current++;
        if (id) clearInterval(id);
      };
      // eslint-disable-next-line react-hooks/exhaustive-deps
    }, [reload, intervalMs, ...deps]),
  );

  return { data, error, loading, reload };
}
