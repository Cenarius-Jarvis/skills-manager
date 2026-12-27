import type { DeviceWithStatus } from "./tauri";

export interface MergedRemoteAgent {
  key: string;
  displayName: string;
  rootPath: string | null;
  deployedSkills: string[];
}

const AGENT_PRIORITY = ["codex", "hermes-shared", "claude_code", "cursor", "openclaw", "hermes"];

function agentSortRank(key: string): number {
  const idx = AGENT_PRIORITY.indexOf(key);
  return idx === -1 ? AGENT_PRIORITY.length : idx;
}

export function mergeRemoteAgents(device: DeviceWithStatus): MergedRemoteAgent[] {
  const map = new Map<
    string,
    { key: string; displayName: string; rootPath: string | null; skills: Set<string> }
  >();

  for (const agent of device.authorized_agents ?? []) {
    map.set(agent.key, {
      key: agent.key,
      displayName: agent.name?.trim() || agent.key,
      rootPath: agent.root_path ?? null,
      skills: new Set(),
    });
  }

  for (const record of device.skill_records) {
    let entry = map.get(record.agent_key);
    if (!entry) {
      entry = {
        key: record.agent_key,
        displayName: record.agent_key,
        rootPath: null,
        skills: new Set(),
      };
      map.set(record.agent_key, entry);
    }
    entry.skills.add(record.skill_name);
  }

  return Array.from(map.values())
    .sort((a, b) => {
      const rankDiff = agentSortRank(a.key) - agentSortRank(b.key);
      if (rankDiff !== 0) return rankDiff;
      return a.displayName.localeCompare(b.displayName);
    })
    .map((entry) => ({
      key: entry.key,
      displayName: entry.displayName,
      rootPath: entry.rootPath,
      deployedSkills: Array.from(entry.skills).sort((a, b) => a.localeCompare(b)),
    }));
}

export type RemoteTransportKind =
  | "ssh_tunnel"
  | "https_direct"
  | "http_direct"
  | "github_channel";

export function getRemoteTransportKind(device: DeviceWithStatus): RemoteTransportKind {
  const dc = device.direct_connection;
  if (!dc || dc.mode === "disabled") return "github_channel";
  if (dc.mode === "ssh_tunnel") return "ssh_tunnel";
  return dc.base_url?.startsWith("https://") ? "https_direct" : "http_direct";
}

export function isDirectConnectionEnabled(device: DeviceWithStatus): boolean {
  return Boolean(device.direct_connection && device.direct_connection.mode !== "disabled");
}
