import { describe, expect, it } from "vitest";
import {
  getRemoteAgentLabel,
  isHermesInstanceAgent,
  isHermesSharedAgent,
  mergeRemoteAgents,
  partitionRemoteAgents,
  type MergedRemoteAgent,
} from "./remoteAgents";
import type { DeviceWithStatus } from "./tauri";

describe("remoteAgents", () => {
  it("identifies hermes-shared vs hermes instances and computes unified labels", () => {
    const shared: MergedRemoteAgent = {
      key: "hermes-shared",
      displayName: "Hermes Shared",
      rootPath: "/home/u/.hermes/shared-skills",
      deployedSkills: [],
    };
    const main: MergedRemoteAgent = {
      key: "hermes",
      displayName: "Hermes Agent",
      rootPath: "/home/u/.hermes/skills",
      deployedSkills: [],
    };
    const profile: MergedRemoteAgent = {
      key: "hermes-ppt-maker",
      displayName: "Hermes ppt-maker",
      rootPath: "/home/u/.hermes/profiles/ppt-maker/skills",
      deployedSkills: [],
    };
    const codex: MergedRemoteAgent = {
      key: "codex",
      displayName: "Codex",
      rootPath: "/home/u/.codex/skills",
      deployedSkills: [],
    };

    expect(isHermesSharedAgent(shared)).toBe(true);
    expect(isHermesInstanceAgent(shared)).toBe(false);
    expect(getRemoteAgentLabel(shared)).toBe("Hermes");

    expect(isHermesSharedAgent(main)).toBe(false);
    expect(isHermesInstanceAgent(main)).toBe(true);
    expect(getRemoteAgentLabel(main)).toBe("default");

    expect(isHermesSharedAgent(profile)).toBe(false);
    expect(isHermesInstanceAgent(profile)).toBe(true);
    expect(getRemoteAgentLabel(profile)).toBe("ppt-maker");

    expect(isHermesSharedAgent(codex)).toBe(false);
    expect(isHermesInstanceAgent(codex)).toBe(false);
    expect(getRemoteAgentLabel(codex)).toBe("Codex");
  });

  it("partitions and sorts harnessAgents and projectAgents accurately", () => {
    const device: DeviceWithStatus = {
      id: "dev-1",
      name: "E470C",
      platform: "linux",
      created_at: 1,
      last_seen_at: 100,
      online: true,
      authorized_agents: [
        { key: "hermes-shared", name: "Hermes Shared", root_path: "/home/u/.hermes/shared-skills" },
        { key: "hermes-ppt-maker", name: "Hermes ppt-maker", root_path: "/home/u/.hermes/profiles/ppt-maker/skills" },
        { key: "opencode", name: "OpenCode", root_path: "/home/u/.config/opencode/skills" },
        { key: "hermes-agent-hr", name: "Hermes agent-hr", root_path: "/home/u/.hermes/profiles/agent-hr/skills" },
        { key: "antigravity", name: "Antigravity", root_path: "/home/u/.gemini/antigravity/skills" },
        { key: "hermes", name: "Hermes Agent", root_path: "/home/u/.hermes/skills" },
        { key: "claude_code", name: "Claude Code", root_path: "/home/u/.claude/skills" },
        { key: "codex", name: "Codex", root_path: "/home/u/.codex/skills" },
        { key: "cursor", name: "Cursor", root_path: "/home/u/.cursor/skills" },
      ],
      skill_records: [],
    };

    const merged = mergeRemoteAgents(device);
    const { harnessAgents, projectAgents, hermesProfileAgents } = partitionRemoteAgents(merged);

    expect(harnessAgents.map((a) => a.key)).toEqual([
      "codex",
      "claude_code",
      "antigravity",
      "opencode",
      "hermes-shared",
      "cursor",
    ]);
    expect(harnessAgents.map((a) => getRemoteAgentLabel(a))).toEqual([
      "Codex",
      "Claude Code",
      "Antigravity",
      "OpenCode",
      "Hermes",
      "Cursor",
    ]);

    expect(projectAgents.map((a) => a.key)).toEqual([
      "hermes",
      "hermes-agent-hr",
      "hermes-ppt-maker",
    ]);
    expect(projectAgents.map((a) => getRemoteAgentLabel(a))).toEqual([
      "default",
      "agent-hr",
      "ppt-maker",
    ]);
    expect(hermesProfileAgents).toEqual(projectAgents);
  });
});
