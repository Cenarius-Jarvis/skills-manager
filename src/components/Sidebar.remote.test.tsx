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
        direct_connection: {
          mode: "ssh_tunnel",
          ssh_host: "E470C",
          ssh_port: null,
          remote_port: 17420,
          base_url: null,
          has_token: false,
          insecure_skip_tls_verify: false,
        },
        authorized_agents: [
          { key: "codex", name: "Codex", root_path: "/home/u/.codex/skills" },
          { key: "hermes", name: "Hermes Agent", root_path: "/home/u/.hermes/skills" },
          { key: "hermes-shared", name: "Hermes Shared", root_path: "/home/u/.hermes/shared-skills" },
          { key: "hermes-ppt-maker", name: "Hermes ppt-maker", root_path: "/home/u/.hermes/profiles/ppt-maker/skills" },
          { key: "hermes-agent-hr", name: "Hermes agent-hr", root_path: "/home/u/.hermes/profiles/agent-hr/skills" },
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
          {
            device_id: "dev-e470c",
            agent_key: "hermes-ppt-maker",
            skill_name: "demo-skill",
            content_hash: "h1",
            deployed_at: 100,
            reported_commit: "direct",
          },
        ],
        presets: [
          {
            id: "rp-1",
            name: "Remote Flow",
            description: "Remote workflow",
            icon: "rocket",
            sort_order: 0,
            skill_names: ["demo-skill"],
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
    devicesRemotePresetAction: vi.fn(),
    appValue,
    deviceViewValue,
  };
});

vi.mock("../lib/tauri", () => ({
  devicesRemotePresetAction: mocks.devicesRemotePresetAction,
}));

vi.mock("sonner", () => ({
  toast: { success: vi.fn(), error: vi.fn(), info: vi.fn(), warning: vi.fn() },
}));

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

  it("groups harness vs hermes sub-agents, shows remote presets, and supports creating a remote preset", async () => {
    const updatedPage: DevicesPage = {
      ...mocks.deviceViewValue.devicesPage,
      devices: [
        {
          ...mocks.deviceViewValue.devicesPage.devices[0],
          presets: [
            ...(mocks.deviceViewValue.devicesPage.devices[0].presets ?? []),
            {
              id: "rp-new",
              name: "Daily Ops",
              description: null,
              icon: "briefcase",
              sort_order: 999,
              skill_names: [],
            },
          ],
        },
      ],
    };
    mocks.devicesRemotePresetAction.mockResolvedValue({
      page: updatedPage,
      preset_id: "rp-new",
      applied: 1,
      skipped: 0,
      errors: [],
    });

    await act(async () =>
      root.render(
        <MemoryRouter initialEntries={["/my-skills"]}>
          <Sidebar />
        </MemoryRouter>
      )
    );

    // Top-level harness agents appear in Global Workspace, including hermes-shared labeled "Hermes".
    const globalList = host.querySelector('[data-testid="sidebar-remote-agents"]');
    expect(globalList).not.toBeNull();
    const codexBtn = globalList?.querySelector<HTMLButtonElement>('[data-testid="sidebar-remote-agent-codex"]');
    const hermesSharedBtn = globalList?.querySelector<HTMLButtonElement>('[data-testid="sidebar-remote-agent-hermes-shared"]');
    expect(codexBtn?.textContent).toContain("Codex");
    expect(codexBtn?.textContent).toContain("1");
    expect(hermesSharedBtn?.textContent).toContain("Hermes");
    expect(hermesSharedBtn?.textContent).not.toContain("Hermes Shared");
    expect(hermesSharedBtn?.textContent).toContain("0");
    expect(hermesSharedBtn?.querySelector("img")?.getAttribute("src")).toBe("/agent-icons/hermes.png");
    // Hermes instances (default + sub-agents) are NOT in the Global Workspace list.
    expect(globalList?.querySelector('[data-testid="sidebar-remote-agent-hermes"]')).toBeNull();
    expect(globalList?.querySelector('[data-testid="sidebar-remote-agent-hermes-ppt-maker"]')).toBeNull();

    // Hermes instances appear in Project Workspaces: `default` first, then sub-agents alphabetically.
    const hermesList = host.querySelector('[data-testid="sidebar-remote-hermes-agents"]');
    expect(hermesList).not.toBeNull();
    const projectButtons = Array.from(hermesList?.querySelectorAll("button") ?? []);
    expect(projectButtons.map((b) => b.getAttribute("data-testid"))).toEqual([
      "sidebar-remote-agent-hermes",
      "sidebar-remote-agent-hermes-agent-hr",
      "sidebar-remote-agent-hermes-ppt-maker",
    ]);
    const hermesMainBtn = hermesList?.querySelector<HTMLButtonElement>('[data-testid="sidebar-remote-agent-hermes"]');
    const pptBtn = hermesList?.querySelector<HTMLButtonElement>('[data-testid="sidebar-remote-agent-hermes-ppt-maker"]');
    const hrBtn = hermesList?.querySelector<HTMLButtonElement>('[data-testid="sidebar-remote-agent-hermes-agent-hr"]');
    expect(hermesMainBtn?.textContent).toContain("default");
    expect(hermesMainBtn?.querySelector("img")?.getAttribute("src")).toBe("/agent-icons/hermes.png");
    expect(pptBtn?.textContent).toContain("ppt-maker");
    expect(pptBtn?.textContent).not.toContain("Hermes ppt-maker");
    expect(pptBtn?.querySelector("img")?.getAttribute("src")).toBe("/agent-icons/hermes.png");
    expect(hrBtn?.textContent).toContain("agent-hr");

    // Local-only Projects and Presets are hidden when viewing a remote device.
    expect(host.textContent).not.toContain("Local Project");
    expect(host.textContent).not.toContain("Local Preset");
    expect(host.textContent).toContain("sidebar.projects");

    // Remote presets section renders remote preset and navigates on click.
    const presetsList = host.querySelector('[data-testid="sidebar-remote-presets"]');
    expect(presetsList).not.toBeNull();
    const remotePresetBtn = host.querySelector<HTMLButtonElement>('[data-testid="sidebar-remote-preset-rp-1"]');
    expect(remotePresetBtn?.textContent).toContain("Remote Flow");

    await act(async () => {
      pptBtn?.click();
    });
    expect(mocks.navigate).toHaveBeenCalledWith("/global-workspace/hermes-ppt-maker");

    await act(async () => {
      remotePresetBtn?.click();
    });
    expect(mocks.navigate).toHaveBeenCalledWith("/preset/rp-1");

    // Clicking "+ New Preset" opens dialog and invokes devicesRemotePresetAction.
    await act(async () => {
      host.querySelector<HTMLButtonElement>('[data-testid="sidebar-remote-create-preset"]')?.click();
    });
    const nameInput = host.querySelector<HTMLInputElement>('input[placeholder="preset.namePlaceholder"]');
    expect(nameInput).not.toBeNull();
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set;
      setter?.call(nameInput, "Daily Ops");
      nameInput?.dispatchEvent(new Event("input", { bubbles: true }));
    });
    const createBtn = Array.from(host.querySelectorAll("button")).find(
      (b) => b.textContent === "common.create"
    );
    await act(async () => {
      createBtn?.click();
    });
    expect(mocks.devicesRemotePresetAction).toHaveBeenCalledWith("dev-e470c", {
      op: "create",
      name: "Daily Ops",
      description: null,
      icon: "briefcase",
    });
    expect(mocks.deviceViewValue.setDevicesPage).toHaveBeenCalledWith(updatedPage);
    expect(mocks.navigate).toHaveBeenCalledWith("/preset/rp-new");
  });
});
