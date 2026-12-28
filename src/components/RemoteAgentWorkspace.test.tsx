// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter } from "react-router-dom";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { RemoteAgentWorkspace } from "./RemoteAgentWorkspace";
import type { DevicesPage, DeviceWithStatus } from "../lib/tauri";

const mocks = vi.hoisted(() => ({
  devicesCreateSignedInstruction: vi.fn(),
  devicesGetPage: vi.fn(),
  devicesRemotePresetAction: vi.fn(),
}));

vi.mock("../lib/tauri", () => ({
  devicesCreateSignedInstruction: mocks.devicesCreateSignedInstruction,
  devicesGetPage: mocks.devicesGetPage,
  devicesRemotePresetAction: mocks.devicesRemotePresetAction,
  getSettings: vi.fn().mockResolvedValue(null),
}));
vi.mock("../context/AppContext", () => ({ useOptionalApp: () => null }));

vi.mock("react-i18next", () => ({
  useTranslation: () => ({ t: (key: string) => key, i18n: { language: "en" } }),
}));

vi.mock("sonner", () => ({
  toast: { success: vi.fn(), error: vi.fn(), info: vi.fn(), warning: vi.fn() },
}));

const mockNavigate = vi.fn();
vi.mock("react-router-dom", async (importOriginal) => {
  const actual = await importOriginal<typeof import("react-router-dom")>();
  return { ...actual, useNavigate: () => mockNavigate };
});

const deviceFixture: DeviceWithStatus = {
  id: "dev-e470c",
  name: "E470C",
  platform: "linux",
  created_at: 1,
  last_seen_at: 500,
  online: true,
  authorized_agents: [
    { key: "codex", name: "Codex", root_path: "/home/user/.codex/skills" },
    { key: "hermes", name: "Hermes Agent", root_path: "/home/user/.hermes/skills" },
    { key: "hermes-ppt-maker", name: "Hermes ppt-maker", root_path: "/home/user/.hermes/profiles/ppt-maker/skills" },
  ],
  direct_connection: {
    mode: "ssh_tunnel",
    ssh_host: "E470C",
    ssh_port: null,
    remote_port: 17420,
    base_url: null,
    has_token: false,
    insecure_skip_tls_verify: false,
  },
  skill_records: [
    {
      device_id: "dev-e470c",
      agent_key: "codex",
      skill_name: "alpha-skill",
      content_hash: "h1",
      deployed_at: 400,
      reported_commit: "direct",
    },
  ],
  library: {
    state: "complete",
    reported_at: 500,
    skills: [
      { id: "s1", name: "alpha-skill", enabled: true },
      { id: "s2", name: "beta-skill", enabled: true },
    ],
  },
  skill_descriptions: {
    "alpha-skill": "Alpha description",
    "beta-skill": "Beta description",
  },
  presets: [
    {
      id: "rp-1",
      name: "Work Flow",
      description: "Work skills",
      icon: "briefcase",
      sort_order: 0,
      skill_names: ["alpha-skill", "beta-skill"],
    },
  ],
};

describe("RemoteAgentWorkspace", () => {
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

  it("separates harness tools and hermes sub-agents in overview and renders preset bar", async () => {
    await act(async () =>
      root.render(
        <MemoryRouter>
          <RemoteAgentWorkspace
            device={deviceFixture}
            loading={false}
            onRefresh={async () => {}}
            onPageUpdated={() => {}}
          />
        </MemoryRouter>
      )
    );

    expect(host.querySelector('[data-testid="remote-agent-overview"]')).not.toBeNull();
    const harnessSection = host.querySelector('[data-testid="remote-overview-harness-section"]');
    const hermesSection = host.querySelector('[data-testid="remote-overview-hermes-section"]');
    expect(harnessSection).not.toBeNull();
    expect(hermesSection).not.toBeNull();

    const codexCard = harnessSection?.querySelector('[data-testid="remote-agent-card-codex"]');
    const hermesCard = harnessSection?.querySelector('[data-testid="remote-agent-card-hermes"]');
    const pptCard = hermesSection?.querySelector('[data-testid="remote-agent-card-hermes-ppt-maker"]');
    expect(codexCard?.textContent).toContain("Codex");
    expect(hermesCard?.textContent).toContain("Hermes Agent");
    expect(pptCard?.textContent).toContain("ppt-maker");
    expect(pptCard?.textContent).not.toContain("Hermes ppt-maker");

    expect(host.querySelector('[data-testid="remote-overview-preset-bar"]')).not.toBeNull();

    await act(async () => {
      hermesCard?.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    expect(mockNavigate).toHaveBeenCalledWith("/global-workspace/hermes");
  });

  it("shows quick preset apply and undeploy pills in single-agent view", async () => {
    const updatedPage: DevicesPage = {
      channel: {
        configured: false,
        url_redacted: null,
        branch: "skills-manager-devices",
        local_device_id: "dev-win",
        local_device_name: "win",
        online_threshold_secs: 900,
      },
      devices: [deviceFixture],
      instructions: [],
    };
    mocks.devicesRemotePresetAction.mockResolvedValue({
      page: updatedPage,
      preset_id: "rp-1",
      applied: 1,
      skipped: 1,
      errors: [],
    });
    const onPageUpdated = vi.fn();

    await act(async () =>
      root.render(
        <MemoryRouter>
          <RemoteAgentWorkspace
            device={deviceFixture}
            agentKey="codex"
            loading={false}
            onRefresh={async () => {}}
            onPageUpdated={onPageUpdated}
          />
        </MemoryRouter>
      )
    );

    const presetApplyBtn = host.querySelector<HTMLButtonElement>(
      '[data-testid="remote-agent-preset-apply-rp-1"]'
    );
    expect(presetApplyBtn?.textContent).toContain("Work Flow");
    expect(presetApplyBtn?.textContent).toContain("1/2");

    await act(async () => {
      presetApplyBtn?.click();
    });
    expect(mocks.devicesRemotePresetAction).toHaveBeenCalledWith("dev-e470c", {
      op: "deploy_to_agents",
      preset_id: "rp-1",
      agent_keys: ["codex"],
    });
    expect(onPageUpdated).toHaveBeenCalledWith(updatedPage);

    const presetUndeployBtn = host.querySelector<HTMLButtonElement>(
      '[data-testid="remote-agent-preset-undeploy-rp-1"]'
    );
    await act(async () => {
      presetUndeployBtn?.click();
    });
    expect(mocks.devicesRemotePresetAction).toHaveBeenCalledWith("dev-e470c", {
      op: "undeploy_from_agents",
      preset_id: "rp-1",
      agent_keys: ["codex"],
    });
  });

  it("filters skills and toggles link-local / remove with immediate page sync", async () => {
    const updatedPage: DevicesPage = {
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
          ...deviceFixture,
          skill_records: [
            ...deviceFixture.skill_records,
            {
              device_id: "dev-e470c",
              agent_key: "codex",
              skill_name: "beta-skill",
              content_hash: "h2",
              deployed_at: 600,
              reported_commit: "direct",
            },
          ],
        },
      ],
      instructions: [],
    };
    mocks.devicesCreateSignedInstruction.mockResolvedValue({ id: "cmd-1", state: "success" });
    mocks.devicesGetPage.mockResolvedValue(updatedPage);
    const onPageUpdated = vi.fn();

    await act(async () =>
      root.render(
        <MemoryRouter>
          <RemoteAgentWorkspace
            device={deviceFixture}
            agentKey="codex"
            loading={false}
            onRefresh={async () => {}}
            onPageUpdated={onPageUpdated}
          />
        </MemoryRouter>
      )
    );

    expect(host.querySelector('[data-testid="remote-agent-deployed-count"]')?.textContent).toBe("1");

    // Filter to unassigned only -> beta-skill visible, alpha-skill hidden.
    await act(async () => {
      host.querySelector<HTMLButtonElement>('[data-testid="remote-agent-filter-unassigned"]')?.click();
    });
    expect(host.querySelector('[data-testid="remote-agent-skill-card-alpha-skill"]')).toBeNull();
    expect(host.querySelector('[data-testid="remote-agent-skill-card-beta-skill"]')).not.toBeNull();

    // Toggle beta-skill ON -> link-local.
    const betaSwitch = host.querySelector<HTMLButtonElement>('button[role="switch"][title="beta-skill"]')!;
    await act(async () => {
      betaSwitch.click();
    });
    expect(mocks.devicesCreateSignedInstruction).toHaveBeenCalledWith({
      deviceId: "dev-e470c",
      action: "link-local",
      skillName: "beta-skill",
      agentKey: "codex",
    });
    expect(mocks.devicesGetPage).toHaveBeenCalledOnce();
    expect(onPageUpdated).toHaveBeenCalledWith(updatedPage);

    // Filter to assigned -> alpha-skill visible, toggle OFF -> remove.
    await act(async () => {
      host.querySelector<HTMLButtonElement>('[data-testid="remote-agent-filter-assigned"]')?.click();
    });
    const alphaSwitch = host.querySelector<HTMLButtonElement>('button[role="switch"][title="alpha-skill"]')!;
    await act(async () => {
      alphaSwitch.click();
    });
    expect(mocks.devicesCreateSignedInstruction).toHaveBeenCalledWith({
      deviceId: "dev-e470c",
      action: "remove",
      skillName: "alpha-skill",
      agentKey: "codex",
    });
  });
});
