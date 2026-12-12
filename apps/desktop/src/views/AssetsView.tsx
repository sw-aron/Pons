// Shared assets: every MCP server, skill, agent, instruction file and .env
// key list across your config and your repos, so you can see what each
// project has and what's duplicated. Sharing them comes in milestone 6.
// Machines (#134) live here too: the owner's computers and where checks run.
// So do secrets and MCP connections (L127), the machine-level things agents use,
// and connectors (L143): Claude Code's and Codex's own MCP servers and sign-ins.

import { useEffect, useMemo, useState } from "react";
import { api, type Asset, type AssetKind } from "../api";
import { Empty, ErrorBox, Spinner, usePoll } from "../ui";
import { TopBar } from "./LaneView";
import { SecretsSection } from "./Secrets";
import { MCP_CONNECTIONS_ID, McpConnectionsSection } from "./McpConnections";
import { CONNECTORS_ID, ConnectorsSection } from "./Connectors";
import { MachinesSection, YourMachines } from "./Machines";

const KINDS: { kind: AssetKind | "all"; label: string }[] = [
  { kind: "all", label: "All" },
  { kind: "mcp_server", label: "MCP servers" },
  { kind: "skill", label: "Skills" },
  { kind: "agent", label: "Agents" },
  { kind: "instructions", label: "Instructions" },
  { kind: "env_keys", label: "Env keys" },
];

export type AssetsSection = "machines" | "mcp-connections" | "connectors";

export function AssetsView({ section, at }: { section?: AssetsSection; at?: number } = {}) {
  const assets = usePoll(() => api.assets(), [], 0);
  const [kind, setKind] = useState<AssetKind | "all">("all");
  const [query, setQuery] = useState("");

  const shown = useMemo(() => {
    const q = query.trim().toLowerCase();
    return (assets.data ?? []).filter(
      (a) => (kind === "all" || a.kind === kind) &&
        (!q || `${a.name} ${a.detail} ${a.scope} ${a.tool}`.toLowerCase().includes(q)),
    );
  }, [assets.data, kind, query]);

  // The same MCP server or skill configured in more than one place.
  const shared = useMemo(() => {
    const places = new Map<string, Set<string>>();
    for (const a of assets.data ?? []) {
      if (a.kind !== "mcp_server" && a.kind !== "skill") continue;
      const key = `${a.kind}:${a.name}`;
      if (!places.has(key)) places.set(key, new Set());
      places.get(key)!.add(a.scope);
    }
    return places;
  }, [assets.data]);

  useEffect(() => {
    if (section === "machines") document.getElementById("assets-machines")?.scrollIntoView({ block: "start" });
    if (section === "mcp-connections") document.getElementById(MCP_CONNECTIONS_ID)?.scrollIntoView({ block: "start" });
    if (section === "connectors") document.getElementById(CONNECTORS_ID)?.scrollIntoView({ block: "start" });
  }, [section, at]);

  const groups = useMemo(() => {
    const byScope = new Map<string, Asset[]>();
    for (const a of shown) {
      if (!byScope.has(a.scope)) byScope.set(a.scope, []);
      byScope.get(a.scope)!.push(a);
    }
    return [...byScope.entries()].sort(([a], [b]) => (a === "user" ? -1 : b === "user" ? 1 : a.localeCompare(b)));
  }, [shown]);

  return (
    <>
      <TopBar title="Shared assets">
        <button className="btn ghost small" onClick={() => void assets.reload()}>Refresh</button>
      </TopBar>
      <div className="content">
        <div className="page">
          <p className="muted" style={{ marginTop: 0 }}>
            What your agents can use, across your own config and every project Pons knows. Secret values are never read,
            only names. Sharing these between projects is coming next.
          </p>
          <SecretsSection />
          <ConnectorsSection />
          <McpConnectionsSection />
          <YourMachines />
          <MachinesSection />
          <div className="row wrap" style={{ margin: "14px 0" }}>
            <div className="tabs">
              {KINDS.map((k) => (
                <button key={k.kind} className={`tab ${kind === k.kind ? "active" : ""}`} onClick={() => setKind(k.kind)}>
                  {k.label}
                </button>
              ))}
            </div>
            <span className="grow" />
            <input className="input" style={{ width: 220 }} placeholder="Search" value={query} onChange={(e) => setQuery(e.target.value)} />
          </div>
          <ErrorBox error={assets.error} />
          {!assets.data && !assets.error && <Spinner />}
          {assets.data && groups.length === 0 && <Empty title="Nothing found" />}
          {groups.map(([scope, items]) => (
            <div className="card" key={scope}>
              <div className="card-head">
                <span className="grow ellipsis">{scope === "user" ? "Your config" : scope.split("/").pop()}</span>
                <span className="faint mono" style={{ fontWeight: 400 }}>{scope === "user" ? "~" : scope}</span>
              </div>
              <table className="plain">
                <tbody>
                  {items.map((a) => {
                    const where = shared.get(`${a.kind}:${a.name}`);
                    return (
                      <tr key={`${a.source}:${a.name}`}>
                        <td style={{ width: 120 }} className="faint small-text">{KINDS.find((k) => k.kind === a.kind)?.label.replace(/s$/, "")}</td>
                        <td style={{ width: 200, fontWeight: 500 }}>
                          {a.name}
                          {where && where.size > 1 && <span className="chip acc" style={{ marginLeft: 6 }} title={[...where].join("\n")}>in {where.size} places</span>}
                        </td>
                        <td style={{ width: 70 }} className="faint small-text">{a.tool}</td>
                        <td className="muted" title={a.source}>{a.detail}</td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
          ))}
        </div>
      </div>
    </>
  );
}
