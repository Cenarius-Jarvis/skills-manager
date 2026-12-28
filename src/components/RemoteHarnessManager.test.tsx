// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { MemoryRouter } from "react-router-dom";
import { RemoteHarnessManager } from "./RemoteHarnessManager";
import { Settings } from "../views/Settings";
import type { DevicesPage, DeviceWithStatus } from "../lib/tauri";

const mocks = vi.hoisted(() => ({
  devicesSetRemoteAgentEnabled: vi.fn(),
  devicesGetPage: vi.fn(),
  refreshDevice: vi.fn(),
  setDevicesPage: vi.fn(),
  deviceView: "dev-e470c" as string,
  devicesPage: null as DevicesPage | null,
}));

vi.mock("../lib/tauri", () => ({
  devicesSetRemoteAgentEnabled: mocks.devicesSetRemoteAgentEnabled,
  devicesGetPage: mocks.devicesGetPage,
  checkLastPanic: vi.fn().mockResolvedValue(null),
  getCentralRepoWarnings: vi.fn().mockResolvedValue([]),
  getSettings: vi.fn().mockResolvedValue(null),
  getCentralRepoPath: vi.fn().mockResolvedValue("/home/win/.skills-manager"),
  getCentralRepoPathOverride: vi.fn().mockResolvedValue(null),
  getCentralRepoPendingPath: vi.fn().mockResolvedValue(null),
}));

vi.mock("@tauri-apps/api/app", () => ({
  getVersion: vi.fn().mockResolvedValue("1.47.0"),
}));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn().mockResolvedValue(() => {}),
}));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn() }));
vi.mock("@tauri-apps/plugin-clipboard-manager", () => ({ writeText: vi.fn() }));
vi.mock("@tauri-apps/plugin-updater", () => ({ check: vi.fn() }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn(), confirm: vi.fn() }));

vi.mock("react-i18next", () => ({
  useTranslation: () => ({ t: (key: string) => key, i18n: { language: "en", changeLanguage: vi.fn() } }),
}));

vi.mock("sonner", () => ({
  toast: { success: vi.fn(), error: vi.fn(), info: vi.fn(), warning: vi.fn(), message: vi.fn() },
}));

vi.mock("../context/AppContext", () => ({
  useApp: () => ({
    tools: [
      {
        key: "codex",
        display_name: "Codex",
        installed: true,
        skills_dir: "C:\\Users\\win\\.codex\\skills",
        enabled: true,
        is_custom: false,
        has_path_override: false,
        project_relative_skills_dir: null,
        has_project_path_override: false,
        category: "coding" as const,
        icon: null,
        read_by: [],
      },
    ],
    refreshTools: vi.fn(),
    refreshManagedSkills: vi.fn(),
    openHelp: vi.fn(),
    appUpdate: null,
    refreshAppUpdate: vi.fn(),
  }),
  useOptionalApp: () => null,
}));

vi.mock("../context/ThemeContext", () => ({
  useThemeContext: () => ({ theme: "dark", setTheme: vi.fn() }),
}));

vi.mock("../context/DeviceViewContext", () => ({
  useOptionalDeviceView: () => ({
    view: mocks.deviceView,
    setView: vi.fn(),
    devicesPage: mocks.devicesPage,
    setDevicesPage: mocks.setDevicesPage,
    refreshDevices: vi.fn(),
    refreshDevice: mocks.refreshDevice,
    devicesLoading: false,
    devicesError: null,
  }),
}));

const remoteDevice: DeviceWithStatus = {
  id: "dev-e470c",
  name: "E470C",
  platform: "linux",
  created_at: 1,
  last_seen_at: 500,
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
  skill_records: [],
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

describe("RemoteHarnessManager", () => {
  let host: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    vi.clearAllMocks();
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    mocks.deviceView = "dev-e470c";
    mocks.devicesPage = makePage(remoteDevice);
    host = document.createElement("div");
    document.body.append(host);
    root = createRoot(host);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    host.remove();
    vi.unstubAllGlobals();
  });

  it("renders tool cards and calls devicesSetRemoteAgentEnabled on toggle", async () => {
    const updatedPage = makePage({
      ...remoteDevice,
      available_tools: [
        remoteDevice.available_tools![0],
        { ...remoteDevice.available_tools![1], authorized: true },
      ],
    });
    mocks.devicesSetRemoteAgentEnabled.mockResolvedValue({
      ok: true,
      agent_key: "opencode",
      enabled: true,
      state_snapshot: {},
    });
    mocks.devicesGetPage.mockResolvedValue(updatedPage);
    const onPageUpdated = vi.fn();

    await act(async () =>
      root.render(
        <RemoteHarnessManager device={remoteDevice} onPageUpdated={onPageUpdated} />
      )
    );

    const codexCard = host.querySelector('[data-testid="remote-harness-card-codex"]');
    const opencodeCard = host.querySelector('[data-testid="remote-harness-card-opencode"]');
    expect(codexCard?.textContent).toContain("Codex");
    expect(codexCard?.textContent).toContain("devices.harnessManager.detected");
    expect(opencodeCard?.textContent).toContain("OpenCode");
    expect(opencodeCard?.textContent).toContain("devices.harnessManager.hermesAutoDiscovered");

    const opencodeSwitch = host.querySelector<HTMLButtonElement>(
      'button[role="switch"][title="OpenCode"]'
    )!;
    expect(opencodeSwitch.getAttribute("aria-checked")).toBe("false");

    await act(async () => {
      opencodeSwitch.click();
    });

    expect(mocks.devicesSetRemoteAgentEnabled).toHaveBeenCalledWith(
      "dev-e470c",
      "opencode",
      true
    );
    expect(mocks.devicesGetPage).toHaveBeenCalledOnce();
    expect(onPageUpdated).toHaveBeenCalledWith(updatedPage);
  });

  it("renders empty state when available_tools is empty and blocks toggles when not direct", async () => {
    const nonDirectDevice: DeviceWithStatus = {
      ...remoteDevice,
      direct_connection: {
        mode: "disabled",
        ssh_host: null,
        ssh_port: null,
        remote_port: 17420,
        base_url: null,
        has_token: false,
        insecure_skip_tls_verify: false,
      },
      available_tools: [],
    };

    await act(async () =>
      root.render(
        <RemoteHarnessManager device={nonDirectDevice} onPageUpdated={() => {}} />
      )
    );

    expect(host.querySelector('[data-testid="remote-harness-direct-required"]')).not.toBeNull();
    expect(host.querySelector('[data-testid="remote-harness-empty"]')).not.toBeNull();
  });

  it("displays RemoteHarnessManager at the top of Settings when a remote device is active", async () => {
    const updatedPage = makePage({
      ...remoteDevice,
      available_tools: [
        remoteDevice.available_tools![0],
        { ...remoteDevice.available_tools![1], authorized: true },
      ],
    });
    mocks.devicesSetRemoteAgentEnabled.mockResolvedValue({
      ok: true,
      agent_key: "opencode",
      enabled: true,
      state_snapshot: {},
    });
    mocks.devicesGetPage.mockResolvedValue(updatedPage);

    await act(async () =>
      root.render(
        <MemoryRouter>
          <Settings />
        </MemoryRouter>
      )
    );

    const section = host.querySelector('[data-testid="settings-remote-harness-section"]');
    expect(section).not.toBeNull();
    expect(section!.textContent).toContain("E470C");
    expect(host.textContent).toContain("devices.harnessManager.localMachineTag");

    const opencodeSwitch = section!.querySelector<HTMLButtonElement>(
      'button[role="switch"][title="OpenCode"]'
    )!;
    await act(async () => {
      opencodeSwitch.click();
    });
    expect(mocks.devicesSetRemoteAgentEnabled).toHaveBeenCalledWith(
      "dev-e470c",
      "opencode",
      true
    );
    expect(mocks.setDevicesPage).toHaveBeenCalledWith(updatedPage);

    // Local-only mode hides the remote harness section.
    mocks.deviceView = "local";
    await act(async () =>
      root.render(
        <MemoryRouter>
          <Settings />
        </MemoryRouter>
      )
    );
    expect(host.querySelector('[data-testid="settings-remote-harness-section"]')).toBeNull();
  });
});
