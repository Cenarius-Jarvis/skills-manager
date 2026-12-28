// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter } from "react-router-dom";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { RemotePresetView } from "./RemotePresetView";
import type { DevicesPage, DeviceWithStatus } from "../lib/tauri";

const mocks = vi.hoisted(() => ({
  devicesRemotePresetAction: vi.fn(),
}));

vi.mock("../lib/tauri", () => ({
  devicesRemotePresetAction: mocks.devicesRemotePresetAction,
}));

vi.mock("../context/AppContext", () => ({ useOptionalApp: () => null }));

vi.mock("react-i18next", () => ({
  useTranslation: () => ({ t: (key: string) => key, i18n: { language: "en" } }),
}));

vi.mock("sonner", () => ({
  toast: { success: vi.fn(), error: vi.fn(), info: vi.fn(), warning: vi.fn() },
}));

const deviceFixture: DeviceWithStatus = {
  id: "dev-e470c",
  name: "E470C",
  platform: "linux",
  created_at: 1,
  last_seen_at: 500,
  online: true,
  authorized_agents: [
    { key: "codex", name: "Codex", root_path: "/home/u/.codex/skills" },
    { key: "hermes-ppt-maker", name: "Hermes ppt-maker", root_path: "/home/u/.hermes/profiles/ppt-maker/skills" },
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
      description: "Daily skills",
      icon: "briefcase",
      sort_order: 0,
      skill_names: ["alpha-skill"],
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

describe("RemotePresetView", () => {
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

  it("renders skills with toggles and sends set_skill on toggle", async () => {
    const updatedDevice: DeviceWithStatus = {
      ...deviceFixture,
      presets: [
        {
          ...deviceFixture.presets![0],
          skill_names: ["alpha-skill", "beta-skill"],
        },
      ],
    };
    const updatedPage = makePage(updatedDevice);
    mocks.devicesRemotePresetAction.mockResolvedValue({
      page: updatedPage,
      preset_id: "rp-1",
      applied: 1,
      skipped: 0,
      errors: [],
    });
    const onPageUpdated = vi.fn();

    await act(async () =>
      root.render(
        <MemoryRouter>
          <RemotePresetView
            device={deviceFixture}
            presetId="rp-1"
            onPageUpdated={onPageUpdated}
          />
        </MemoryRouter>
      )
    );

    expect(host.querySelector('[data-testid="remote-preset-skill-alpha-skill"]')).not.toBeNull();
    expect(host.querySelector('[data-testid="remote-preset-skill-beta-skill"]')).not.toBeNull();

    const betaSwitch = host.querySelector<HTMLButtonElement>('button[role="switch"][title="beta-skill"]')!;
    await act(async () => {
      betaSwitch.click();
    });

    expect(mocks.devicesRemotePresetAction).toHaveBeenCalledWith("dev-e470c", {
      op: "set_skill",
      preset_id: "rp-1",
      skill_name: "beta-skill",
      included: true,
    });
    expect(onPageUpdated).toHaveBeenCalledWith(updatedPage);
  });

  it("opens deploy modal, allows selecting agents, and invokes deploy_to_agents & undeploy_from_agents", async () => {
    const updatedPage = makePage(deviceFixture);
    mocks.devicesRemotePresetAction.mockResolvedValue({
      page: updatedPage,
      preset_id: "rp-1",
      applied: 1,
      skipped: 0,
      errors: [],
    });
    const onPageUpdated = vi.fn();

    await act(async () =>
      root.render(
        <MemoryRouter>
          <RemotePresetView
            device={deviceFixture}
            presetId="rp-1"
            onPageUpdated={onPageUpdated}
          />
        </MemoryRouter>
      )
    );

    await act(async () => {
      host.querySelector<HTMLButtonElement>('[data-testid="remote-preset-apply-btn"]')?.click();
    });
    const dialog = host.querySelector('[data-testid="remote-preset-deploy-dialog"]');
    expect(dialog).not.toBeNull();

    // Filter down to Hermes sub-agents only.
    await act(async () => {
      host.querySelector<HTMLButtonElement>('[data-testid="remote-preset-select-hermes"]')?.click();
    });

    await act(async () => {
      host.querySelector<HTMLButtonElement>('[data-testid="remote-preset-modal-apply"]')?.click();
    });

    expect(mocks.devicesRemotePresetAction).toHaveBeenCalledWith("dev-e470c", {
      op: "deploy_to_agents",
      preset_id: "rp-1",
      agent_keys: ["hermes-ppt-maker"],
    });
    expect(onPageUpdated).toHaveBeenCalledWith(updatedPage);

    // Open again and undeploy from all selected agents.
    await act(async () => {
      host.querySelector<HTMLButtonElement>('[data-testid="remote-preset-undeploy-btn"]')?.click();
    });
    await act(async () => {
      host.querySelector<HTMLButtonElement>('[data-testid="remote-preset-modal-undeploy"]')?.click();
    });
    expect(mocks.devicesRemotePresetAction).toHaveBeenCalledWith("dev-e470c", {
      op: "undeploy_from_agents",
      preset_id: "rp-1",
      agent_keys: ["codex", "hermes-ppt-maker"],
    });
  });
});
