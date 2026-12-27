// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter } from "react-router-dom";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { Sidebar } from "./Sidebar";
import type { DevicesPage } from "../lib/tauri";

const mocks = vi.hoisted(() => {
  const devicesPage: DevicesPage = {
    channel: {
      configured: false,
      url_redacted: null,
      branch: "skills-manager-devices",
      local_device_id: "dev-win",
      local_device_name: "win",
      online_threshold_secs: 900,
    },
    devices: [
      {
        id: "dev-e470c",
        name: "E470C",
        platform: "linux",
        created_at: 1,
        last_seen_at: 200,
        online: true,
        authorized_agents: [
          { key: "codex", name: "Codex", root_path: "/home/u/.codex/skills" },
          { key: "hermes-shared", name: "Hermes Shared", root_path: "/home/u/.hermes/skills" },
        ],
        skill_records: [
          {
            device_id: "dev-e470c",
            agent_key: "codex",
            skill_name: "demo-skill",
            content_hash: "h1",
            deployed_at: 100,
            reported_commit: "direct",
          },
        ],
      },
    ],
    instructions: [],
  };

  const appValue = {
    presets: [
      {
        id: "p1",
        name: "Local Preset",
        description: null,
        icon: null,
        sort_order: 0,
        skill_count: 1,
        created_at: 1,
        updated_at: 1,
      },
    ],
    projects: [
      {
        id: "proj1",
        name: "Local Project",
        path: "/tmp/proj",
        workspace_type: "project" as const,
        linked_agent_name: null,
        supports_skill_toggle: true,
        sort_order: 0,
        skill_count: 1,
        sync_health: {
          in_sync: 1,
          project_newer: 0,
          center_newer: 0,
          diverged: 0,
          project_only: 0,
        },
        created_at: 1,
        updated_at: 1,
      },
    ],
    tools: [
      {
        key: "claude_code",
        display_name: "Claude Code",
        installed: true,
        enabled: true,
        skills_dir: "/tmp/c",
        is_custom: false,
        has_path_override: false,
        project_relative_skills_dir: null,
        has_project_path_override: false,
        category: "coding" as const,
        icon: null,
        read_by: [],
      },
    ],
    managedSkills: [],
    appUpdate: null,
    closeSkillDetail: vi.fn(),
    refreshPresets: vi.fn(),
    refreshManagedSkills: vi.fn(),
    refreshProjects: vi.fn(),
  };

  const deviceViewValue = {
    view: "dev-e470c",
    setView: vi.fn(),
    devicesPage,
    setDevicesPage: vi.fn(),
    refreshDevices: vi.fn(),
    refreshDevice: vi.fn(),
    devicesLoading: false,
    devicesError: null,
  };

  return {
    navigate: vi.fn(),
    appValue,
    deviceViewValue,
  };
});

vi.mock("react-i18next", () => ({
  useTranslation: () => ({ t: (key: string) => key, i18n: { language: "en" } }),
}));

vi.mock("react-router-dom", async (importOriginal) => {
  const actual = await importOriginal<typeof import("react-router-dom")>();
  return { ...actual, useNavigate: () => mocks.navigate };
});

vi.mock("../context/AppContext", () => ({
  useApp: () => mocks.appValue,
  useOptionalApp: () => null,
}));

vi.mock("../context/DeviceViewContext", () => ({
  useDeviceView: () => mocks.deviceViewValue,
  useOptionalDeviceView: () => mocks.deviceViewValue,
}));

describe("Sidebar in remote device view", () => {
  let host: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    vi.clearAllMocks();
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    host = document.createElement("div");
    document.body.append(host);
    root = createRoot(host);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    host.remove();
    vi.unstubAllGlobals();
  });

  it("shows remote authorized agents including 0-skill agents and hides local projects & presets", async () => {
    await act(async () =>
      root.render(
        <MemoryRouter initialEntries={["/my-skills"]}>
          <Sidebar />
        </MemoryRouter>
      )
    );

    const list = host.querySelector('[data-testid="sidebar-remote-agents"]');
    expect(list).not.toBeNull();
    const codexBtn = host.querySelector<HTMLButtonElement>('[data-testid="sidebar-remote-agent-codex"]');
    const hermesBtn = host.querySelector<HTMLButtonElement>('[data-testid="sidebar-remote-agent-hermes-shared"]');
    expect(codexBtn?.textContent).toContain("Codex");
    expect(codexBtn?.textContent).toContain("1");
    expect(hermesBtn?.textContent).toContain("Hermes Shared");
    expect(hermesBtn?.textContent).toContain("0");

    // Local-only Projects and Presets are hidden when viewing a remote device.
    expect(host.textContent).not.toContain("Local Project");
    expect(host.textContent).not.toContain("Local Preset");

    await act(async () => {
      hermesBtn?.click();
    });
    expect(mocks.navigate).toHaveBeenCalledWith("/global-workspace/hermes-shared");
  });
});
