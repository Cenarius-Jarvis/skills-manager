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
  devicesToggleHermesBundledSkill: vi.fn(),
  devicesSetRemoteAgentEnabled: vi.fn(),
  devicesRemoteAdoptAction: vi.fn(),
}));

vi.mock("../lib/tauri", () => ({
  devicesCreateSignedInstruction: mocks.devicesCreateSignedInstruction,
  devicesGetPage: mocks.devicesGetPage,
  devicesRemotePresetAction: mocks.devicesRemotePresetAction,
  devicesToggleHermesBundledSkill: mocks.devicesToggleHermesBundledSkill,
  devicesSetRemoteAgentEnabled: mocks.devicesSetRemoteAgentEnabled,
  devicesRemoteAdoptAction: mocks.devicesRemoteAdoptAction,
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

function setInputValue(input: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value")!.set!;
  setter.call(input, value);
  input.dispatchEvent(new Event("input", { bubbles: true }));
}

const deviceFixture: DeviceWithStatus = {
  id: "dev-e470c",
  name: "E470C",
  platform: "linux",
  created_at: 1,
  last_seen_at: 500,
  online: true,
  authorized_agents: [
    { key: "codex", name: "Codex", root_path: "/home/user/.codex/skills" },
    { key: "hermes-shared", name: "Hermes Shared", root_path: "/home/user/.hermes/shared-skills" },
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
    {
      device_id: "dev-e470c",
      agent_key: "hermes",
      skill_name: "agy-session-cleanup",
      content_hash: "h3",
      deployed_at: 450,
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
  hermes_bundled: {
    hermes: [
      {
        name: "memory-manager",
        category: "memory",
        description: "Manage persistent memory",
        enabled: true,
        essential: true,
      },
      {
        name: "web-search",
        category: "research",
        description: "Search the web",
        enabled: true,
        essential: false,
      },
      {
        name: "canvas-draw",
        category: "creative",
        description: "Drawing helper",
        enabled: false,
        essential: false,
      },
    ],
  },
  available_tools: [
    {
      key: "codex",
      name: "Codex",
      skills_dir: "/home/user/.codex/skills",
      detected: true,
      authorized: true,
      managed_by_hermes_discovery: false,
    },
    {
      key: "opencode",
      name: "OpenCode",
      skills_dir: "/home/user/.config/opencode/skills",
      detected: true,
      authorized: false,
      managed_by_hermes_discovery: true,
    },
  ],
};

function makePage(device: DeviceWithStatus): DevicesPage {
  return {
    channel: {
      configured: false,
      url_redacted: null,
      branch: "skills-manager-devices",
      local_device_id: "dev-win",
      local_device_name: "win",
      online_threshold_secs: 900,
    },
    devices: [device],
    instructions: [],
  };
}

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

  it("unifies overview into Global Workspace and Project Workspaces, and opens harness modal", async () => {
    mocks.devicesSetRemoteAgentEnabled.mockResolvedValue({
      ok: true,
      agent_key: "opencode",
      enabled: true,
      state_snapshot: {},
    });
    const updatedPage = makePage(deviceFixture);
    mocks.devicesGetPage.mockResolvedValue(updatedPage);
    const onPageUpdated = vi.fn();

    await act(async () =>
      root.render(
        <MemoryRouter>
          <RemoteAgentWorkspace
            device={deviceFixture}
            loading={false}
            onRefresh={async () => {}}
            onPageUpdated={onPageUpdated}
          />
        </MemoryRouter>
      )
    );

    expect(host.querySelector('[data-testid="remote-agent-overview"]')).not.toBeNull();
    const harnessSection = host.querySelector('[data-testid="remote-overview-harness-section"]');
    const projectSection = host.querySelector('[data-testid="remote-overview-hermes-section"]');
    expect(harnessSection?.textContent).toContain("sidebar.globalWorkspace");
    expect(projectSection?.textContent).toContain("sidebar.projects");

    const codexCard = harnessSection?.querySelector('[data-testid="remote-agent-card-codex"]');
    const hermesSharedCard = harnessSection?.querySelector('[data-testid="remote-agent-card-hermes-shared"]');
    const hermesCard = projectSection?.querySelector('[data-testid="remote-agent-card-hermes"]');
    const pptCard = projectSection?.querySelector('[data-testid="remote-agent-card-hermes-ppt-maker"]');

    expect(codexCard?.textContent).toContain("Codex");
    expect(hermesSharedCard?.textContent).toContain("Hermes");
    expect(hermesSharedCard?.textContent).toContain("devices.hermesSharedTag");
    expect(hermesCard?.textContent).toContain("default");
    expect(hermesCard?.textContent).toContain("devices.hermesDefaultTag");
    expect(pptCard?.textContent).toContain("ppt-maker");
    expect(pptCard?.textContent).not.toContain("Hermes ppt-maker");

    expect(host.querySelector('[data-testid="remote-overview-preset-bar"]')).not.toBeNull();

    // Open Manage Harnesses modal and toggle a tool.
    await act(async () => {
      host.querySelector<HTMLButtonElement>('[data-testid="remote-manage-harnesses-btn"]')?.click();
    });
    expect(host.querySelector('[data-testid="remote-harness-modal"]')).not.toBeNull();
    const opencodeSwitch = host.querySelector<HTMLButtonElement>(
      '[data-testid="remote-harness-modal"] button[role="switch"][title="OpenCode"]'
    )!;
    await act(async () => {
      opencodeSwitch.click();
    });
    expect(mocks.devicesSetRemoteAgentEnabled).toHaveBeenCalledWith("dev-e470c", "opencode", true);
    expect(onPageUpdated).toHaveBeenCalledWith(updatedPage);

    await act(async () => {
      host.querySelector<HTMLButtonElement>('[data-testid="remote-harness-modal-close"]')?.click();
    });
    expect(host.querySelector('[data-testid="remote-harness-modal"]')).toBeNull();

    await act(async () => {
      hermesCard?.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    expect(mockNavigate).toHaveBeenCalledWith("/global-workspace/hermes");
  });

  it("shows quick preset apply and undeploy pills in single-agent view", async () => {
    const updatedPage = makePage(deviceFixture);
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
    const updatedPage = makePage({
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
    });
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

  it("shows local-only custom skills and supports Hermes dual-track bundled skill toggling", async () => {
    const updatedPage = makePage({
      ...deviceFixture,
      hermes_bundled: {
        hermes: [
          deviceFixture.hermes_bundled!.hermes[0],
          { ...deviceFixture.hermes_bundled!.hermes[1], enabled: false },
          deviceFixture.hermes_bundled!.hermes[2],
        ],
      },
    });
    mocks.devicesToggleHermesBundledSkill.mockResolvedValue({
      ok: true,
      agent_key: "hermes",
      skill_name: "web-search",
      enabled: false,
      state_snapshot: {},
    });
    mocks.devicesGetPage.mockResolvedValue(updatedPage);
    const onPageUpdated = vi.fn();

    await act(async () =>
      root.render(
        <MemoryRouter>
          <RemoteAgentWorkspace
            device={deviceFixture}
            agentKey="hermes"
            loading={false}
            onRefresh={async () => {}}
            onPageUpdated={onPageUpdated}
          />
        </MemoryRouter>
      )
    );

    // Local-only skill `agy-session-cleanup` is visible by default (in assigned view)
    // with an inline "Adopt to Library" button for direct-connected devices.
    expect(host.querySelector('[data-testid="remote-agent-deployed-count"]')?.textContent).toBe("1");
    const localOnlyCard = host.querySelector('[data-testid="remote-agent-skill-card-agy-session-cleanup"]');
    expect(localOnlyCard).not.toBeNull();
    expect(localOnlyCard?.textContent).toContain("devices.localOnlySkill");
    const adoptBtn = localOnlyCard?.querySelector<HTMLButtonElement>(
      '[data-testid="remote-agent-adopt-btn-agy-session-cleanup"]'
    );
    expect(adoptBtn).not.toBeNull();

    mocks.devicesRemoteAdoptAction.mockResolvedValue({
      page: updatedPage,
      adopted: ["agy-session-cleanup"],
      skipped: [],
      errors: [],
    });
    await act(async () => {
      adoptBtn?.click();
    });
    expect(mocks.devicesRemoteAdoptAction).toHaveBeenCalledWith("dev-e470c", {
      op: "adopt_agent_skill",
      agent_key: "hermes",
      skill_name: "agy-session-cleanup",
    });
    expect(onPageUpdated).toHaveBeenCalledWith(updatedPage);

    // Track switcher is present with counts.
    const myTrackBtn = host.querySelector<HTMLButtonElement>('[data-testid="remote-track-my"]');
    const bundledTrackBtn = host.querySelector<HTMLButtonElement>('[data-testid="remote-track-bundled"]');
    expect(myTrackBtn?.textContent).toContain("1");
    expect(bundledTrackBtn?.textContent).toContain("2/3");

    // Switch to Bundled tab.
    await act(async () => {
      bundledTrackBtn?.click();
    });
    expect(host.querySelector('[data-testid="remote-bundled-banner"]')).not.toBeNull();
    expect(host.querySelector('[data-testid="remote-bundled-card-memory-manager"]')).not.toBeNull();
    expect(host.querySelector('[data-testid="remote-bundled-card-web-search"]')).not.toBeNull();
    expect(host.querySelector('[data-testid="remote-bundled-card-canvas-draw"]')).not.toBeNull();

    // Essential skill switch is locked/disabled and clicking it does nothing.
    const essentialCard = host.querySelector('[data-testid="remote-bundled-card-memory-manager"]')!;
    expect(essentialCard.textContent).toContain("devices.bundledSkills.essential");
    const essentialSwitch = essentialCard.querySelector<HTMLButtonElement>('button[role="switch"]')!;
    expect(essentialSwitch.disabled).toBe(true);
    await act(async () => {
      essentialSwitch.click();
    });
    expect(mocks.devicesToggleHermesBundledSkill).not.toHaveBeenCalled();

    // Filter by category `research`.
    await act(async () => {
      host.querySelector<HTMLButtonElement>('[data-testid="remote-bundled-category-research"]')?.click();
    });
    expect(host.querySelector('[data-testid="remote-bundled-card-web-search"]')).not.toBeNull();
    expect(host.querySelector('[data-testid="remote-bundled-card-canvas-draw"]')).toBeNull();

    // Reset category and filter by status `disabled`.
    await act(async () => {
      host.querySelector<HTMLButtonElement>('[data-testid="remote-bundled-category-all"]')?.click();
      host.querySelector<HTMLButtonElement>('[data-testid="remote-bundled-status-disabled"]')?.click();
    });
    expect(host.querySelector('[data-testid="remote-bundled-card-canvas-draw"]')).not.toBeNull();
    expect(host.querySelector('[data-testid="remote-bundled-card-web-search"]')).toBeNull();

    // Reset status to all and search for `web`.
    await act(async () => {
      host.querySelector<HTMLButtonElement>('[data-testid="remote-bundled-status-all"]')?.click();
    });
    const searchInput = host.querySelector<HTMLInputElement>('[data-testid="remote-agent-search"]')!;
    await act(async () => {
      setInputValue(searchInput, "web");
    });
    expect(host.querySelector('[data-testid="remote-bundled-card-web-search"]')).not.toBeNull();
    expect(host.querySelector('[data-testid="remote-bundled-card-canvas-draw"]')).toBeNull();

    // Toggle web-search OFF -> calls devicesToggleHermesBundledSkill.
    const webSwitch = host.querySelector<HTMLButtonElement>('button[role="switch"][title="web-search"]')!;
    await act(async () => {
      webSwitch.click();
    });
    expect(mocks.devicesToggleHermesBundledSkill).toHaveBeenCalledWith(
      "dev-e470c",
      "hermes",
      "web-search",
      false
    );
    expect(mocks.devicesGetPage).toHaveBeenCalledOnce();
    expect(onPageUpdated).toHaveBeenCalledTimes(2);
  });

  it("holds toggled bundled skill card in place for 900ms + 250ms fade under enabled filter", async () => {
    vi.useFakeTimers();
    try {
      const updatedDevice: DeviceWithStatus = {
        ...deviceFixture,
        hermes_bundled: {
          hermes: [
            deviceFixture.hermes_bundled!.hermes[0],
            { ...deviceFixture.hermes_bundled!.hermes[1], enabled: false },
            deviceFixture.hermes_bundled!.hermes[2],
          ],
        },
      };
      const updatedPage = makePage(updatedDevice);
      mocks.devicesToggleHermesBundledSkill.mockResolvedValue({
        ok: true,
        agent_key: "hermes",
        skill_name: "web-search",
        enabled: false,
        state_snapshot: {},
      });
      mocks.devicesGetPage.mockResolvedValue(updatedPage);

      let currentDevice = deviceFixture;
      const rerender = () =>
        root.render(
          <MemoryRouter>
            <RemoteAgentWorkspace
              device={currentDevice}
              agentKey="hermes"
              loading={false}
              onRefresh={async () => {}}
              onPageUpdated={(page) => {
                currentDevice = page.devices[0];
                rerender();
              }}
            />
          </MemoryRouter>
        );

      await act(async () => rerender());
      await act(async () => {
        host.querySelector<HTMLButtonElement>('[data-testid="remote-track-bundled"]')?.click();
      });
      await act(async () => {
        host.querySelector<HTMLButtonElement>('[data-testid="remote-bundled-status-enabled"]')?.click();
      });

      const webSwitch = host.querySelector<HTMLButtonElement>(
        'button[role="switch"][title="web-search"]'
      )!;
      await act(async () => {
        webSwitch.click();
      });

      // Immediately after toggling OFF, card remains mounted in pausing phase.
      const card = host.querySelector('[data-testid="remote-bundled-card-web-search"]');
      expect(card).not.toBeNull();
      expect(card?.getAttribute("data-exit-phase")).toBe("pausing");

      await act(async () => {
        vi.advanceTimersByTime(900);
      });
      expect(
        host
          .querySelector('[data-testid="remote-bundled-card-web-search"]')
          ?.getAttribute("data-exit-phase")
      ).toBe("fading");

      await act(async () => {
        vi.advanceTimersByTime(250);
      });
      expect(host.querySelector('[data-testid="remote-bundled-card-web-search"]')).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it("hides globally shared Hermes skills inside Hermes sub-agents and defaults to assigned view", async () => {
    const deviceWithShared: DeviceWithStatus = {
      ...deviceFixture,
      skill_records: [
        ...deviceFixture.skill_records,
        {
          device_id: "dev-e470c",
          agent_key: "hermes-shared",
          skill_name: "alpha-skill",
          content_hash: "h1",
          deployed_at: 420,
          reported_commit: "direct",
        },
      ],
    };

    await act(async () =>
      root.render(
        <MemoryRouter>
          <RemoteAgentWorkspace
            device={deviceWithShared}
            agentKey="hermes-ppt-maker"
            loading={false}
            onRefresh={async () => {}}
            onPageUpdated={() => {}}
          />
        </MemoryRouter>
      )
    );

    // Default filter is assigned -> empty for ppt-maker, and shared skill alpha-skill is hidden.
    expect(host.querySelector('[data-testid="remote-agent-skill-card-alpha-skill"]')).toBeNull();
    expect(host.querySelector('[data-testid="remote-agent-skill-card-beta-skill"]')).toBeNull();

    // Switch to all -> alpha-skill (shared in hermes-shared) MUST stay hidden; only beta-skill is shown.
    await act(async () => {
      host.querySelector<HTMLButtonElement>('[data-testid="remote-agent-filter-all"]')?.click();
    });
    expect(host.querySelector('[data-testid="remote-agent-skill-card-alpha-skill"]')).toBeNull();
    const betaCard = host.querySelector('[data-testid="remote-agent-skill-card-beta-skill"]');
    expect(betaCard).not.toBeNull();
    expect(betaCard?.textContent).toContain("devices.unassigned");

    // Counts reflect only non-shared skills (1 total: beta-skill).
    expect(host.querySelector('[data-testid="remote-agent-filter-all"]')?.textContent).toContain("1");
    expect(host.querySelector('[data-testid="remote-agent-filter-unassigned"]')?.textContent).toContain("1");
  });
});
