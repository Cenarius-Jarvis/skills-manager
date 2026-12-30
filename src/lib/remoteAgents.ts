import type { DeviceWithStatus } from "./tauri";

export interface MergedRemoteAgent {
  key: string;
  displayName: string;
  rootPath: string | null;
  deployedSkills: string[];
}

const HARNESS_PRIORITY = [
  "codex",
  "claude_code",
  "antigravity",
  "opencode",
  "hermes-shared",
];

function harnessSortRank(key: string): number {
  const idx = HARNESS_PRIORITY.indexOf(key);
  return idx === -1 ? HARNESS_PRIORITY.length : idx;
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
      const rankDiff = harnessSortRank(a.key) - harnessSortRank(b.key);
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

export function isHermesSharedAgent(agent: MergedRemoteAgent): boolean {
  return agent.key === "hermes-shared";
}

export function isHermesInstanceAgent(agent: MergedRemoteAgent): boolean {
  return (
    agent.key === "hermes" ||
    (agent.key.startsWith("hermes-") && agent.key !== "hermes-shared")
  );
}

export function isHermesProfileAgent(agent: MergedRemoteAgent): boolean {
  return agent.key.startsWith("hermes-") && agent.key !== "hermes-shared";
}

export function getHermesProfileShortName(agent: MergedRemoteAgent): string {
  const trimmedName = agent.displayName.trim();
  if (/^hermes\s+/i.test(trimmedName)) {
    const stripped = trimmedName.replace(/^hermes\s+/i, "").trim();
    if (stripped) return stripped;
  }
  if (agent.key.startsWith("hermes-")) {
    return agent.key.slice("hermes-".length) || trimmedName;
  }
  return trimmedName || agent.key;
}

export function getRemoteAgentLabel(agent: MergedRemoteAgent): string {
  if (agent.key === "hermes-shared") return "Hermes";
  if (agent.key === "hermes") return "default";
  if (agent.key.startsWith("hermes-")) return getHermesProfileShortName(agent);
  return agent.displayName;
}

export function partitionRemoteAgents(agents: MergedRemoteAgent[]): {
  harnessAgents: MergedRemoteAgent[];
  projectAgents: MergedRemoteAgent[];
  /** Alias for `projectAgents` retained for backwards compatibility. */
  hermesProfileAgents: MergedRemoteAgent[];
} {
  const harnessAgents: MergedRemoteAgent[] = [];
  const projectAgents: MergedRemoteAgent[] = [];
  for (const agent of agents) {
    if (isHermesInstanceAgent(agent)) {
      projectAgents.push(agent);
    } else {
      harnessAgents.push(agent);
    }
  }
  harnessAgents.sort((a, b) => {
    const rankDiff = harnessSortRank(a.key) - harnessSortRank(b.key);
    if (rankDiff !== 0) return rankDiff;
    return getRemoteAgentLabel(a).localeCompare(getRemoteAgentLabel(b));
  });
  projectAgents.sort((a, b) => {
    if (a.key === "hermes" && b.key !== "hermes") return -1;
    if (b.key === "hermes" && a.key !== "hermes") return 1;
    return getRemoteAgentLabel(a).localeCompare(getRemoteAgentLabel(b));
  });
  return {
    harnessAgents,
    projectAgents,
    hermesProfileAgents: projectAgents,
  };
}

export type RemoteTransportKind =
  | "ssh_tunnel"
  | "https_direct"
  | "http_direct"
  | "unconfigured";

export function getRemoteTransportKind(device: DeviceWithStatus): RemoteTransportKind {
  const dc = device.direct_connection;
  if (!dc || dc.mode === "disabled") return "unconfigured";
  if (dc.mode === "ssh_tunnel") return "ssh_tunnel";
  return dc.base_url?.startsWith("https://") ? "https_direct" : "http_direct";
}

export function isDirectConnectionEnabled(device: DeviceWithStatus): boolean {
  return Boolean(device.direct_connection && device.direct_connection.mode !== "disabled");
}

export interface RemoteUnmanagedSkillItem {
  key: string;
  kind: "agent" | "central";
  skillName: string;
  agentKey?: string;
  agentLabel?: string;
  rootPath?: string | null;
}

/**
 * Collects skills that exist on a remote device (created by an Agent inside
 * an authorized agent directory, or dropped directly inside the central library
 * folder) but are not yet registered in the device's central skill database.
 */
export function collectRemoteUnmanagedSkills(
  device: DeviceWithStatus
): RemoteUnmanagedSkillItem[] {
  const libraryNames = new Set((device.library?.skills ?? []).map((s) => s.name));
  const items: RemoteUnmanagedSkillItem[] = [];
  const seenKeys = new Set<string>();

  for (const centralName of device.unregistered_central_skills ?? []) {
    if (!centralName || libraryNames.has(centralName)) continue;
    const key = `central:${centralName}`;
    if (seenKeys.has(key)) continue;
    seenKeys.add(key);
    items.push({
      key,
      kind: "central",
      skillName: centralName,
    });
  }

  for (const agent of mergeRemoteAgents(device)) {
    for (const skillName of agent.deployedSkills) {
      if (libraryNames.has(skillName)) continue;
      const key = `agent:${agent.key}:${skillName}`;
      if (seenKeys.has(key)) continue;
      seenKeys.add(key);
      items.push({
        key,
        kind: "agent",
        skillName,
        agentKey: agent.key,
        agentLabel: getRemoteAgentLabel(agent),
        rootPath: agent.rootPath,
      });
    }
  }

  items.sort(
    (a, b) =>
      a.skillName.localeCompare(b.skillName) ||
      (a.agentLabel ?? "").localeCompare(b.agentLabel ?? "")
  );
  return items;
}
