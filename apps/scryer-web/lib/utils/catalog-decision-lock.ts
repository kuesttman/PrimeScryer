/**
 * Which offer keys have a decision in flight, so the comparison screens never
 * send a second decision on a key before the first one answers. The server
 * replaces a key's decision with the newest one, so two in flight on the same
 * key would let the order they land in decide between them.
 *
 * Each key is locked from the moment its decision starts until that same
 * decision ends; a decision on another key neither frees it nor waits for it.
 */
export type CatalogDecisionLock = {
  /** The keys with a decision in flight; the same set until one changes. */
  pending: () => ReadonlySet<string>;
  /** Calls `listener` whenever the pending keys change. */
  subscribe: (listener: () => void) => () => void;
  /**
   * Runs `task` with `key` locked, and frees the key when it ends, however
   * it ends. Resolves false without running it when `key` is already locked.
   */
  run: (key: string, task: () => Promise<void>) => Promise<boolean>;
};

export function createCatalogDecisionLock(): CatalogDecisionLock {
  let pending: ReadonlySet<string> = new Set();
  const listeners = new Set<() => void>();
  const publish = (next: ReadonlySet<string>) => {
    pending = next;
    for (const listener of listeners) listener();
  };

  return {
    pending: () => pending,
    subscribe(listener) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    async run(key, task) {
      if (pending.has(key)) return false;
      publish(new Set([...pending, key]));
      try {
        await task();
      } finally {
        const next = new Set(pending);
        next.delete(key);
        publish(next);
      }
      return true;
    },
  };
}
