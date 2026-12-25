import type { Host, HostSecrets } from "./hosts";

export interface HostSelection {
  list: Host[];
  host: Host | null;
  secrets: HostSecrets | null;
  error?: string;
}

type Store = Pick<typeof import("./hosts"), "loadHosts" | "activeHostId" | "loadSecrets" | "setActiveHostId">;

// Publish the URL and its credentials in one state update. Serialize selection
// writes, but never wait for an obsolete keychain read to finish before a switch.
export function hostSelection(store: Store, publish: (next: HostSelection) => void) {
  let generation = 0;
  let write = Promise.resolve();
  let known: Host[] = [];
  return async (select?: string | null) => {
    const mine = ++generation;
    if (select !== undefined) {
      const save = () => store.setActiveHostId(select);
      write = write.then(save, save);
    }
    let list = known;
    try {
      await write;
      if (mine !== generation) return;
      list = await store.loadHosts();
      const id = await store.activeHostId();
      if (mine !== generation) return;
      known = list;
      if (select !== undefined && id !== (select ?? "")) throw new Error("Selection was not saved");
      // No saved choice retains the original first-use behavior. An explicit
      // sign-out or a stale id never selects a different saved host.
      const host = id === null ? list[0] : id ? list.find(h => h.id === id) : undefined;
      if (!host) {
        publish({ list, host: null, secrets: null });
        return;
      }
      const secrets = await store.loadSecrets(host.id);
      if (mine !== generation) return;
      if (!secrets?.token) throw new Error("No host credentials");
      publish({ list, host, secrets });
    } catch {
      // Do not leak keychain errors or retain the previous host on failure.
      if (mine === generation) publish({
        list, host: null, secrets: null,
        error: "Couldn’t load this pairing. Select a host in Settings to retry.",
      });
    }
  };
}
