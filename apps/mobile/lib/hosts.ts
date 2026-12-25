// Paired hosts. The list (names, addresses) is one entry; each host's
// secrets (its device token and Cloudflare Access secret) are their own
// keychain entry, so they're never written anywhere else.
import { checkPairing, type Pairing } from "@pons/client";
import { deleteItem, getItem, setItem } from "./storage";

export interface Host {
  id: string;
  /** What the person calls it ("Work Mac"); defaults to the address's host. */
  label: string;
  url: string;
  /** The device name the token was made for; approvals record human:<it>. */
  deviceName: string | null;
  cfId: string | null;
  addedAt: number;
  /** Pushes were turned on for this host from this phone. */
  push?: boolean;
}

export interface HostSecrets {
  token: string;
  cfSecret: string | null;
}

const LIST = "pons.hosts";
const ACTIVE = "pons.active";
const secretKey = (id: string) => `pons.host.${id}`;

export async function loadHosts(): Promise<Host[]> {
  try {
    const raw = await getItem(LIST);
    const list = raw ? (JSON.parse(raw) as Host[]) : [];
    return Array.isArray(list) ? list : [];
  } catch {
    return [];
  }
}

async function saveHosts(hosts: Host[]): Promise<void> {
  await setItem(LIST, JSON.stringify(hosts));
}

export async function loadSecrets(id: string): Promise<HostSecrets | null> {
  try {
    const raw = await getItem(secretKey(id));
    return raw ? (JSON.parse(raw) as HostSecrets) : null;
  } catch {
    return null;
  }
}

export async function activeHostId(): Promise<string | null> {
  return getItem(ACTIVE);
}

export async function setActiveHostId(id: string | null): Promise<void> {
  // Missing means no prior choice. Empty means explicitly disconnected.
  await setItem(ACTIVE, id ?? "");
}

function hostLabel(url: string): string {
  return url.replace(/^https?:\/\//, "").split(/[/:]/)[0];
}

/** Add a host (or update the one with the same address). Returns it. */
export async function addHost(input: Pairing, label?: string): Promise<Host> {
  const p = checkPairing(input);
  const hosts = await loadHosts();
  const existing = hosts.find((h) => h.url === p.url);
  const host: Host = {
    id: existing?.id ?? `${Date.now().toString(36)}${Math.random().toString(36).slice(2, 6)}`,
    label: label?.trim() || existing?.label || hostLabel(p.url),
    url: p.url,
    deviceName: p.name,
    cfId: p.cfId,
    addedAt: existing?.addedAt ?? Date.now(),
    push: existing?.push ?? false,
  };
  await setItem(secretKey(host.id), JSON.stringify({ token: p.token, cfSecret: p.cfSecret } satisfies HostSecrets));
  await saveHosts(existing ? hosts.map((h) => (h.id === host.id ? host : h)) : [...hosts, host]);
  return host;
}

export async function updateHost(id: string, change: Partial<Pick<Host, "label" | "push">>): Promise<void> {
  const hosts = await loadHosts();
  await saveHosts(hosts.map((h) => (h.id === id ? { ...h, ...change } : h)));
}

export async function removeHost(id: string): Promise<void> {
  const hosts = await loadHosts();
  await deleteItem(secretKey(id));
  await saveHosts(hosts.filter((h) => h.id !== id));
  if ((await activeHostId()) === id) await setActiveHostId(null);
}
