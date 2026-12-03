// Pairing a phone with a host: the desktop's "Pair a phone" card shows a QR
// code of `pons://pair?url=<host>&token=<device token>&name=<device>`, with
// optional `cf_id`/`cf_secret` (a Cloudflare Access service token). The phone
// app parses it here, or takes the same fields typed in by hand.

export interface Pairing {
  /** The host's base URL, without a trailing slash. */
  url: string;
  /** A device token, `pons_<64 hex>`. */
  token: string;
  /** The device name the token was made for (shown, not trusted). */
  name: string | null;
  /** Cloudflare Access service-token headers, when the host uses them. */
  cfId: string | null;
  cfSecret: string | null;
}

export class PairingError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "PairingError";
  }
}

const TOKEN = /^pons_[0-9a-f]{64}$/;

/** Whether `token` looks like a Pons device token. */
export function isDeviceToken(token: string): boolean {
  return TOKEN.test(token.trim());
}

/**
 * Check and normalise a host address: `https://` (or `http://` for a LAN or
 * tailnet address), a host, no query or fragment; a bare host gets
 * `https://`. Trailing slashes are dropped.
 */
export function normalizeHostUrl(input: string): string {
  let url = input.trim();
  if (!url) throw new PairingError("Enter the host's address.");
  if (!/^[a-z][a-z0-9+.-]*:\/\//i.test(url)) url = `https://${url}`;
  const m = /^(https?):\/\/([^/?#\s]+)(\/[^?#\s]*)?$/i.exec(url);
  if (!m) throw new PairingError("The address must look like https://pons.example.com.");
  const [, scheme, host, path = ""] = m;
  if (host.includes("@")) throw new PairingError("The address can't contain a user name or password.");
  if (scheme.toLowerCase() === "http" && !isPrivateHost(host)) {
    throw new PairingError("Plain http:// only works for a tailnet or local address; use https://.");
  }
  return `${scheme.toLowerCase()}://${host}${path}`.replace(/\/+$/, "");
}

/**
 * Whether `host` (with an optional port) is a loopback, LAN or tailnet
 * address, the only places plain `http://` is allowed: `localhost`, `*.local`,
 * `*.ts.net`, 127/8, 10/8, 172.16/12, 192.168/16, 169.254/16, Tailscale's
 * 100.64/10, and IPv6 loopback or Tailscale's fd7a:115c:a1e0::/48.
 */
export function isPrivateHost(host: string): boolean {
  let name = host.toLowerCase();
  const v6 = /^\[([^\]]+)\](:\d+)?$/.exec(name);
  if (v6) {
    const a = v6[1];
    return a === "::1" || a.startsWith("fd7a:115c:a1e0:");
  }
  name = name.replace(/:\d+$/, "").replace(/\.$/, "");
  if (name === "localhost" || name.endsWith(".local") || name.endsWith(".ts.net")) return true;
  const ip = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(name);
  if (!ip) return false;
  const [a, b] = [Number(ip[1]), Number(ip[2])];
  return (
    a === 127 ||
    a === 10 ||
    (a === 172 && b >= 16 && b <= 31) ||
    (a === 192 && b === 168) ||
    (a === 169 && b === 254) ||
    (a === 100 && b >= 64 && b <= 127)
  );
}

function decode(value: string): string {
  try {
    return decodeURIComponent(value.replace(/\+/g, " "));
  } catch {
    throw new PairingError("The pairing link is damaged (bad %-encoding).");
  }
}

function query(text: string): Map<string, string> {
  const out = new Map<string, string>();
  for (const part of text.split("&")) {
    if (!part) continue;
    const eq = part.indexOf("=");
    const key = decode(eq < 0 ? part : part.slice(0, eq));
    const value = eq < 0 ? "" : decode(part.slice(eq + 1));
    if (!out.has(key)) out.set(key, value);
  }
  return out;
}

/**
 * Parse a pairing link (`pons://pair?...`, also `pons:///pair?...` and the
 * `exp+pons://` and `https://.../pair?...` forms Expo dev builds produce).
 * Throws a [`PairingError`] saying what's wrong.
 */
export function parsePairingUrl(link: string): Pairing {
  const text = link.trim();
  const m = /^([a-z][a-z0-9+.-]*):\/\/([^?#]*)\?([^#]*)/i.exec(text);
  if (!m) throw new PairingError("That isn't a Pons pairing code.");
  const [, scheme, path] = m;
  const isPair = /(^|\/)pair\/?$/.test(path) || path.replace(/\/+$/, "").endsWith("/--/pair");
  if (!/^(pons|exp\+pons|https?|exp)$/i.test(scheme) || !isPair) {
    throw new PairingError("That isn't a Pons pairing code.");
  }
  const q = query(m[3]);
  const url = q.get("url");
  const token = q.get("token");
  if (!url) throw new PairingError("The pairing code has no host address.");
  if (!token) throw new PairingError("The pairing code has no token.");
  return checkPairing({
    url,
    token,
    name: q.get("name") || null,
    cfId: q.get("cf_id") || null,
    cfSecret: q.get("cf_secret") || null,
  });
}

/** Check fields typed in by hand (or parsed): normalised URL, a real token. */
export function checkPairing(p: Pairing): Pairing {
  const url = normalizeHostUrl(p.url);
  const token = p.token.trim();
  if (!isDeviceToken(token)) {
    throw new PairingError("The token should be pons_ followed by 64 hex characters (from `pons remote token create`).");
  }
  const cfId = p.cfId?.trim() || null;
  const cfSecret = p.cfSecret?.trim() || null;
  if (!!cfId !== !!cfSecret) throw new PairingError("A Cloudflare Access service token needs both the client id and the secret.");
  return { url, token, name: p.name?.trim() || null, cfId, cfSecret };
}

/** Request headers for a pairing's Cloudflare Access service token, if any. */
export function accessHeaders(p: Pick<Pairing, "cfId" | "cfSecret">): Record<string, string> {
  return p.cfId && p.cfSecret ? { "CF-Access-Client-Id": p.cfId, "CF-Access-Client-Secret": p.cfSecret } : {};
}
