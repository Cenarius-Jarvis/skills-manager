// @vitest-environment jsdom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { beforeEach, expect, it, vi } from "vitest";
import { RemoteDeviceLibrary } from "./RemoteDeviceLibrary";
import type { DeviceWithStatus } from "../lib/tauri";

const mocks = vi.hoisted(() => ({
  devicesCreateSignedInstruction: vi.fn(),
  devicesGetPage: vi.fn(),
}));

vi.mock("../lib/tauri", () => ({
  devicesCreateSignedInstruction: mocks.devicesCreateSignedInstruction,
  devicesGetPage: mocks.devicesGetPage,
}));
vi.mock("../context/AppContext", () => ({ useOptionalApp: () => null }));
vi.mock("react-i18next", () => ({ useTranslation: () => ({ t: (key: string) => key, i18n: { language: "en" } }) }));
vi.mock("react-router-dom", () => ({ useNavigate: () => vi.fn() }));
vi.mock("../views/Devices", () => ({ StateBadge: () => null }));
vi.mock("./RemoteSkillWorkspace", () => ({ RemoteSkillWorkspace: () => null }));

beforeEach(() => {
  vi.clearAllMocks();
});

const richDevice: DeviceWithStatus = {
  id: "dev-remote",
  name: "E470C",
  platform: "linux",
  created_at: 1,
  last_seen_at: 200,
  online: true,
  skill_records: [
    {
      device_id: "dev-remote",
      agent_key: "codex",
      skill_name: "alpha-skill",
      content_hash: "h1",
      deployed_at: 100,
      reported_commit: "abc",
    },
    {
      device_id: "dev-remote",
      agent_key: "claude_code",
      skill_name: "beta-skill",
      content_hash: "h2",
      deployed_at: 100,
      reported_commit: "abc",
    },
  ],
  library: {
    state: "complete",
    reported_at: 200,
    skills: [
      { id: "s1", name: "alpha-skill", enabled: true },
      { id: "s2", name: "beta-skill", enabled: false },
    ],
  },
};

function setInputValue(input: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value")!.set!;
  setter.call(input, value);
  input.dispatchEvent(new Event("input", { bubbles: true }));
}

it("shows a fetch failure while keeping the last device report visible", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  const device = { id: "dev-remote", name: "fixture", platform: null, created_at: 1,
    last_seen_at: 2, online: false, skill_records: [] };
  try {
    await act(async () => root.render(<RemoteDeviceLibrary device={device}
      instructions={[]} loading={false} error="network unavailable" onRefresh={() => {}} />));
    expect(host.querySelector('[role="alert"]')?.textContent).toContain("network unavailable");
    expect(host.querySelector('[data-testid="remote-device-dev-remote"]')).not.toBeNull();
    expect(host.querySelector('[data-testid="remote-report-authenticity"]')?.textContent).toContain("devices.reportUnauthenticated");
  } finally {
    await act(async () => root.unmount());
    host.remove();
    vi.unstubAllGlobals();
  }
});

it("includes 0-skill authorized_agents in modal and refreshes immediately in direct mode", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  mocks.devicesCreateSignedInstruction.mockResolvedValue({ id: "cmd-direct-1", state: "success" });
  mocks.devicesGetPage.mockResolvedValue({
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
        ...richDevice,
        authorized_agents: [{ key: "hermes", name: "Hermes Agent", root_path: "/home/u/.hermes/skills" }],
        direct_connection: {
          mode: "ssh_tunnel",
          ssh_host: "E470C",
          ssh_port: null,
          remote_port: 17420,
          base_url: null,
          has_token: false,
          insecure_skip_tls_verify: false,
        },
      },
    ],
    instructions: [],
  });

  const directDevice: DeviceWithStatus = {
    ...richDevice,
    authorized_agents: [
      { key: "hermes", name: "Hermes Agent", root_path: "/home/u/.hermes/skills" },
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
  };

  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  try {
    await act(async () =>
      root.render(
        <RemoteDeviceLibrary device={directDevice} instructions={[]} loading={false} onRefresh={() => {}} />
      )
    );
    expect(host.querySelector('[data-testid="remote-snapshot-notice"]')).toBeNull();
    expect(host.querySelector('[data-testid="remote-transport-ssh_tunnel"]')).not.toBeNull();

    await act(async () => {
      host.querySelector<HTMLButtonElement>('[data-testid="assign-agents-btn-alpha-skill"]')?.click();
    });
    const dialog = host.querySelector('[data-testid="agent-assignment-dialog"]')!;
    const hermesSwitch = dialog.querySelector<HTMLButtonElement>('button[role="switch"][title="hermes"]')!;
    expect(hermesSwitch).not.toBeNull();
    expect(hermesSwitch.getAttribute("aria-checked")).toBe("false");

    await act(async () => {
      hermesSwitch.click();
    });
    expect(mocks.devicesCreateSignedInstruction).toHaveBeenCalledWith({
      deviceId: "dev-remote",
      action: "link-local",
      skillName: "alpha-skill",
      agentKey: "hermes",
    });
    expect(mocks.devicesGetPage).toHaveBeenCalledOnce();
    expect(dialog.querySelector('[data-testid="agent-assignment-feedback"]')?.textContent)
      .toContain("devices.directApplied");
  } finally {
    await act(async () => root.unmount());
    host.remove();
    vi.unstubAllGlobals();
  }
});

it("distinguishes unchecked, clean, and incomplete channel snapshots", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  const device = { id: "dev-remote", name: "fixture", platform: null, created_at: 1,
    last_seen_at: 2, online: false, skill_records: [] };
  const render = (snapshotWarnings: string[] | null) =>
    root.render(<RemoteDeviceLibrary device={device} instructions={[]} loading={false}
      snapshotWarnings={snapshotWarnings} onRefresh={() => {}} />);
  try {
    await act(async () => render(null));
    expect(host.querySelector('[data-testid="remote-snapshot-notice"]')?.textContent).toContain("devices.channelNotChecked");
    await act(async () => render([]));
    expect(host.querySelector('[data-testid="remote-snapshot-notice"]')?.textContent).toContain("devices.channelNoWarnings");
    await act(async () => render(["bad device report"]));
    const notice = host.querySelector('[data-testid="remote-snapshot-notice"]');
    expect(notice?.getAttribute("role")).toBe("alert");
    expect(notice?.textContent).toContain("bad device report");
  } finally {
    await act(async () => root.unmount());
    host.remove();
    vi.unstubAllGlobals();
  }
});

it("includes 0-skill authorized_agents in modal and refreshes immediately in direct mode", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  mocks.devicesCreateSignedInstruction.mockResolvedValue({ id: "cmd-direct-1", state: "success" });
  mocks.devicesGetPage.mockResolvedValue({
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
        ...richDevice,
        authorized_agents: [{ key: "hermes", name: "Hermes Agent", root_path: "/home/u/.hermes/skills" }],
        direct_connection: {
          mode: "ssh_tunnel",
          ssh_host: "E470C",
          ssh_port: null,
          remote_port: 17420,
          base_url: null,
          has_token: false,
          insecure_skip_tls_verify: false,
        },
      },
    ],
    instructions: [],
  });

  const directDevice: DeviceWithStatus = {
    ...richDevice,
    authorized_agents: [
      { key: "hermes", name: "Hermes Agent", root_path: "/home/u/.hermes/skills" },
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
  };

  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  try {
    await act(async () =>
      root.render(
        <RemoteDeviceLibrary device={directDevice} instructions={[]} loading={false} onRefresh={() => {}} />
      )
    );
    expect(host.querySelector('[data-testid="remote-snapshot-notice"]')).toBeNull();
    expect(host.querySelector('[data-testid="remote-transport-ssh_tunnel"]')).not.toBeNull();

    await act(async () => {
      host.querySelector<HTMLButtonElement>('[data-testid="assign-agents-btn-alpha-skill"]')?.click();
    });
    const dialog = host.querySelector('[data-testid="agent-assignment-dialog"]')!;
    const hermesSwitch = dialog.querySelector<HTMLButtonElement>('button[role="switch"][title="hermes"]')!;
    expect(hermesSwitch).not.toBeNull();
    expect(hermesSwitch.getAttribute("aria-checked")).toBe("false");

    await act(async () => {
      hermesSwitch.click();
    });
    expect(mocks.devicesCreateSignedInstruction).toHaveBeenCalledWith({
      deviceId: "dev-remote",
      action: "link-local",
      skillName: "alpha-skill",
      agentKey: "hermes",
    });
    expect(mocks.devicesGetPage).toHaveBeenCalledOnce();
    expect(dialog.querySelector('[data-testid="agent-assignment-feedback"]')?.textContent)
      .toContain("devices.directApplied");
  } finally {
    await act(async () => root.unmount());
    host.remove();
    vi.unstubAllGlobals();
  }
});

it("renders card grid by default, supports list toggle, and filters by skill name or agent key", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  try {
    await act(async () => root.render(
      <RemoteDeviceLibrary device={richDevice} instructions={[]} loading={false} onRefresh={() => {}} />
    ));

    // Card grid is default.
    expect(host.querySelector('[data-testid="remote-skill-card-alpha-skill"]')).not.toBeNull();
    expect(host.querySelector('[data-testid="remote-skill-card-beta-skill"]')).not.toBeNull();
    expect(host.querySelector('[data-testid="skill-agents-alpha-skill"]')?.textContent).toContain("codex");
    expect(host.querySelector('[data-testid="skill-agents-beta-skill"]')?.textContent).toContain("claude_code");

    // Toggle to list view.
    await act(async () => {
      host.querySelector<HTMLButtonElement>('[data-testid="remote-view-list"]')?.click();
    });
    expect(host.querySelector('[data-testid="remote-skill-row-alpha-skill"]')).not.toBeNull();
    expect(host.querySelector('[data-testid="remote-skill-card-alpha-skill"]')).toBeNull();

    // Toggle back to card view.
    await act(async () => {
      host.querySelector<HTMLButtonElement>('[data-testid="remote-view-grid"]')?.click();
    });
    expect(host.querySelector('[data-testid="remote-skill-card-alpha-skill"]')).not.toBeNull();

    // Filter by assigned agent key.
    const search = host.querySelector<HTMLInputElement>('[data-testid="remote-library-search"]')!;
    await act(async () => {
      setInputValue(search, "claude");
    });
    expect(host.querySelector('[data-testid="remote-skill-card-alpha-skill"]')).toBeNull();
    expect(host.querySelector('[data-testid="remote-skill-card-beta-skill"]')).not.toBeNull();

    // Filter by skill name.
    await act(async () => {
      setInputValue(search, "alpha");
    });
    expect(host.querySelector('[data-testid="remote-skill-card-alpha-skill"]')).not.toBeNull();
    expect(host.querySelector('[data-testid="remote-skill-card-beta-skill"]')).toBeNull();
  } finally {
    await act(async () => root.unmount());
    host.remove();
    vi.unstubAllGlobals();
  }
});

it("includes 0-skill authorized_agents in modal and refreshes immediately in direct mode", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  mocks.devicesCreateSignedInstruction.mockResolvedValue({ id: "cmd-direct-1", state: "success" });
  mocks.devicesGetPage.mockResolvedValue({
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
        ...richDevice,
        authorized_agents: [{ key: "hermes", name: "Hermes Agent", root_path: "/home/u/.hermes/skills" }],
        direct_connection: {
          mode: "ssh_tunnel",
          ssh_host: "E470C",
          ssh_port: null,
          remote_port: 17420,
          base_url: null,
          has_token: false,
          insecure_skip_tls_verify: false,
        },
      },
    ],
    instructions: [],
  });

  const directDevice: DeviceWithStatus = {
    ...richDevice,
    authorized_agents: [
      { key: "hermes", name: "Hermes Agent", root_path: "/home/u/.hermes/skills" },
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
  };

  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  try {
    await act(async () =>
      root.render(
        <RemoteDeviceLibrary device={directDevice} instructions={[]} loading={false} onRefresh={() => {}} />
      )
    );
    expect(host.querySelector('[data-testid="remote-snapshot-notice"]')).toBeNull();
    expect(host.querySelector('[data-testid="remote-transport-ssh_tunnel"]')).not.toBeNull();

    await act(async () => {
      host.querySelector<HTMLButtonElement>('[data-testid="assign-agents-btn-alpha-skill"]')?.click();
    });
    const dialog = host.querySelector('[data-testid="agent-assignment-dialog"]')!;
    const hermesSwitch = dialog.querySelector<HTMLButtonElement>('button[role="switch"][title="hermes"]')!;
    expect(hermesSwitch).not.toBeNull();
    expect(hermesSwitch.getAttribute("aria-checked")).toBe("false");

    await act(async () => {
      hermesSwitch.click();
    });
    expect(mocks.devicesCreateSignedInstruction).toHaveBeenCalledWith({
      deviceId: "dev-remote",
      action: "link-local",
      skillName: "alpha-skill",
      agentKey: "hermes",
    });
    expect(mocks.devicesGetPage).toHaveBeenCalledOnce();
    expect(dialog.querySelector('[data-testid="agent-assignment-feedback"]')?.textContent)
      .toContain("devices.directApplied");
  } finally {
    await act(async () => root.unmount());
    host.remove();
    vi.unstubAllGlobals();
  }
});

it("publishes signed link-local and remove instructions when toggling agents", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  mocks.devicesCreateSignedInstruction.mockResolvedValue({ id: "cmd-1" });
  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  try {
    await act(async () => root.render(
      <RemoteDeviceLibrary device={richDevice} instructions={[]} loading={false} onRefresh={() => {}} />
    ));

    // Open assignment modal for alpha-skill (currently deployed to codex, NOT claude_code).
    await act(async () => {
      host.querySelector<HTMLButtonElement>('[data-testid="assign-agents-btn-alpha-skill"]')?.click();
    });
    const dialog = host.querySelector('[data-testid="agent-assignment-dialog"]');
    expect(dialog).not.toBeNull();

    // Toggle unassigned agent (claude_code) ON -> link-local.
    const claudeSwitch = dialog!.querySelector<HTMLButtonElement>('button[role="switch"][title="claude_code"]')!;
    expect(claudeSwitch.getAttribute("aria-checked")).toBe("false");
    await act(async () => {
      claudeSwitch.click();
    });
    expect(mocks.devicesCreateSignedInstruction).toHaveBeenCalledWith({
      deviceId: "dev-remote",
      action: "link-local",
      skillName: "alpha-skill",
      agentKey: "claude_code",
    });
    expect(dialog!.querySelector('[data-testid="agent-assignment-feedback"]')?.textContent)
      .toContain("devices.instructionQueued");

    // Toggle assigned agent (codex) OFF -> remove.
    const codexSwitch = dialog!.querySelector<HTMLButtonElement>('button[role="switch"][title="codex"]')!;
    expect(codexSwitch.getAttribute("aria-checked")).toBe("true");
    await act(async () => {
      codexSwitch.click();
    });
    expect(mocks.devicesCreateSignedInstruction).toHaveBeenCalledWith({
      deviceId: "dev-remote",
      action: "remove",
      skillName: "alpha-skill",
      agentKey: "codex",
    });

    // Assign a custom authorized agent key not yet in skill_records.
    const customInput = dialog!.querySelector<HTMLInputElement>('[data-testid="custom-agent-input"]')!;
    await act(async () => {
      setInputValue(customInput, "openclaw");
    });
    await act(async () => {
      dialog!.querySelector<HTMLButtonElement>('[data-testid="custom-agent-assign"]')?.click();
    });
    expect(mocks.devicesCreateSignedInstruction).toHaveBeenCalledWith({
      deviceId: "dev-remote",
      action: "link-local",
      skillName: "alpha-skill",
      agentKey: "openclaw",
    });

    // Surface publish error inline when channel fails.
    mocks.devicesCreateSignedInstruction.mockRejectedValueOnce({ message: "Device channel is not configured" });
    await act(async () => {
      claudeSwitch.click();
    });
    expect(dialog!.querySelector('[data-testid="agent-assignment-error"]')?.textContent)
      .toContain("Device channel is not configured");
  } finally {
    await act(async () => root.unmount());
    host.remove();
    vi.unstubAllGlobals();
  }
});

it("includes 0-skill authorized_agents in modal and refreshes immediately in direct mode", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  mocks.devicesCreateSignedInstruction.mockResolvedValue({ id: "cmd-direct-1", state: "success" });
  mocks.devicesGetPage.mockResolvedValue({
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
        ...richDevice,
        authorized_agents: [{ key: "hermes", name: "Hermes Agent", root_path: "/home/u/.hermes/skills" }],
        direct_connection: {
          mode: "ssh_tunnel",
          ssh_host: "E470C",
          ssh_port: null,
          remote_port: 17420,
          base_url: null,
          has_token: false,
          insecure_skip_tls_verify: false,
        },
      },
    ],
    instructions: [],
  });

  const directDevice: DeviceWithStatus = {
    ...richDevice,
    authorized_agents: [
      { key: "hermes", name: "Hermes Agent", root_path: "/home/u/.hermes/skills" },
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
  };

  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  try {
    await act(async () =>
      root.render(
        <RemoteDeviceLibrary device={directDevice} instructions={[]} loading={false} onRefresh={() => {}} />
      )
    );
    expect(host.querySelector('[data-testid="remote-snapshot-notice"]')).toBeNull();
    expect(host.querySelector('[data-testid="remote-transport-ssh_tunnel"]')).not.toBeNull();

    await act(async () => {
      host.querySelector<HTMLButtonElement>('[data-testid="assign-agents-btn-alpha-skill"]')?.click();
    });
    const dialog = host.querySelector('[data-testid="agent-assignment-dialog"]')!;
    const hermesSwitch = dialog.querySelector<HTMLButtonElement>('button[role="switch"][title="hermes"]')!;
    expect(hermesSwitch).not.toBeNull();
    expect(hermesSwitch.getAttribute("aria-checked")).toBe("false");

    await act(async () => {
      hermesSwitch.click();
    });
    expect(mocks.devicesCreateSignedInstruction).toHaveBeenCalledWith({
      deviceId: "dev-remote",
      action: "link-local",
      skillName: "alpha-skill",
      agentKey: "hermes",
    });
    expect(mocks.devicesGetPage).toHaveBeenCalledOnce();
    expect(dialog.querySelector('[data-testid="agent-assignment-feedback"]')?.textContent)
      .toContain("devices.directApplied");
  } finally {
    await act(async () => root.unmount());
    host.remove();
    vi.unstubAllGlobals();
  }
});
