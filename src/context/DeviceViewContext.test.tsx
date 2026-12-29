// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { DeviceViewProvider, useDeviceView } from "./DeviceViewContext";

const api = vi.hoisted(() => ({
  devicesGetPage: vi.fn(),
  devicesRefreshChannel: vi.fn(),
  devicesRefreshDeviceDirect: vi.fn(),
}));
vi.mock("../lib/tauri", () => api);

const page = (name: string) => ({
  channel: { configured: true, url_redacted: "fixture", branch: "test",
    local_device_id: "local", local_device_name: "local", online_threshold_secs: 60 },
  devices: [{ id: "remote", name, platform: null, created_at: 1, last_seen_at: 2,
    online: true, skill_records: [] }],
  instructions: [],
});

const directPage = () => ({
  channel: { configured: false, url_redacted: null, branch: "test",
    local_device_id: "local", local_device_name: "local", online_threshold_secs: 60 },
  devices: [{
    id: "remote-direct",
    name: "E470C",
    platform: "linux",
    created_at: 1,
    last_seen_at: 2,
    online: true,
    skill_records: [],
    direct_connection: {
      mode: "ssh_tunnel" as const,
      ssh_host: "E470C",
      ssh_port: null,
      remote_port: 17420,
      base_url: null,
      has_token: false,
      insecure_skip_tls_verify: false,
    },
  }],
  instructions: [],
});

function Probe() {
  const { devicesPage, setDevicesPage, refreshDevices, devicesError, devicesLoading, setView } = useDeviceView();
  return <div>
    <span data-testid="device">{devicesPage?.devices[0]?.name ?? "none"}</span>
    <span data-testid="error">{devicesError ?? ""}</span>
    <span data-testid="loading">{String(devicesLoading)}</span>
    <button data-testid="refresh-btn" onClick={() => void refreshDevices()}>refresh</button>
    <button data-testid="switch-direct" onClick={() => setView("remote-direct")}>switch</button>
    <button data-testid="switch-local" onClick={() => setView("local")}>local</button>
    <button
      data-testid="manual-update"
      onClick={() => {
        if (!devicesPage) return;
        setDevicesPage({
          ...devicesPage,
          devices: [{ ...devicesPage.devices[0], name: "E470C Manual Toggle" }],
        });
      }}
    >
      manual
    </button>
  </div>;
}

describe("remote device refresh", () => {
  let host: HTMLDivElement;
  let root: Root;
  beforeEach(() => {
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    api.devicesGetPage.mockReset();
    api.devicesRefreshChannel.mockReset();
    api.devicesRefreshDeviceDirect.mockReset();
    localStorage.clear();
    host = document.createElement("div");
    document.body.append(host);
    root = createRoot(host);
  });
  afterEach(async () => {
    vi.useRealTimers();
    await act(async () => root.unmount());
    host.remove();
    vi.unstubAllGlobals();
  });
  it("loads cached state first, then actually fetches remote channel on refresh", async () => {
    api.devicesGetPage.mockResolvedValue(page("old"));
    api.devicesRefreshChannel.mockResolvedValue(page("new"));
    await act(async () => root.render(<DeviceViewProvider><Probe /></DeviceViewProvider>));
    expect(host.querySelector('[data-testid="device"]')?.textContent).toBe("old");
    expect(api.devicesRefreshChannel).not.toHaveBeenCalled();
    await act(async () => host.querySelector("button")!.click());
    expect(api.devicesRefreshChannel).toHaveBeenCalledOnce();
    expect(host.querySelector('[data-testid="device"]')?.textContent).toBe("new");
  });
  it("retains the last report and displays the actual fetch failure", async () => {
    api.devicesGetPage.mockResolvedValue(page("last-good"));
    api.devicesRefreshChannel.mockRejectedValue({ message: "network unavailable" });
    await act(async () => root.render(<DeviceViewProvider><Probe /></DeviceViewProvider>));
    await act(async () => host.querySelector("button")!.click());
    expect(host.querySelector('[data-testid="device"]')?.textContent).toBe("last-good");
    expect(host.querySelector('[data-testid="error"]')?.textContent).toBe("network unavailable");
  });
  it("auto-refreshes via direct transport when switching to a direct-connected device", async () => {
    const initial = directPage();
    const updated = {
      ...initial,
      devices: [{ ...initial.devices[0], name: "E470C Live" }],
    };
    api.devicesGetPage.mockResolvedValue(initial);
    api.devicesRefreshDeviceDirect.mockResolvedValue(updated);
    await act(async () => root.render(<DeviceViewProvider><Probe /></DeviceViewProvider>));
    await act(async () => host.querySelector<HTMLButtonElement>('[data-testid="switch-direct"]')!.click());
    expect(api.devicesRefreshDeviceDirect).toHaveBeenCalledWith("remote-direct");
    expect(host.querySelector('[data-testid="device"]')?.textContent).toBe("E470C Live");
  });
  it("silently polls every 15s and on window focus (throttled) while viewing a direct device, and stops on local", async () => {
    vi.useFakeTimers();
    const initial = directPage();
    const live1 = { ...initial, devices: [{ ...initial.devices[0], name: "E470C Live 1" }] };
    const live2 = { ...initial, devices: [{ ...initial.devices[0], name: "E470C Live 2" }] };
    const live3 = { ...initial, devices: [{ ...initial.devices[0], name: "E470C Live 3" }] };
    api.devicesGetPage.mockResolvedValue(initial);
    api.devicesRefreshDeviceDirect
      .mockResolvedValueOnce(live1)
      .mockResolvedValueOnce(live2)
      .mockRejectedValueOnce(new Error("transient blip"))
      .mockResolvedValueOnce(live3);

    await act(async () => root.render(<DeviceViewProvider><Probe /></DeviceViewProvider>));
    await act(async () => host.querySelector<HTMLButtonElement>('[data-testid="switch-direct"]')!.click());
    expect(api.devicesRefreshDeviceDirect).toHaveBeenCalledTimes(1);
    expect(host.querySelector('[data-testid="device"]')?.textContent).toBe("E470C Live 1");

    // Window focus within 3s should be throttled.
    await act(async () => {
      window.dispatchEvent(new Event("focus"));
    });
    expect(api.devicesRefreshDeviceDirect).toHaveBeenCalledTimes(1);

    // Advance 15s -> silent background poll runs without flipping devicesLoading.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(15_000);
    });
    expect(api.devicesRefreshDeviceDirect).toHaveBeenCalledTimes(2);
    expect(host.querySelector('[data-testid="device"]')?.textContent).toBe("E470C Live 2");
    expect(host.querySelector('[data-testid="loading"]')?.textContent).toBe("false");

    // Next 15s poll fails silently -> does not clobber devicesError.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(15_000);
    });
    expect(api.devicesRefreshDeviceDirect).toHaveBeenCalledTimes(3);
    expect(host.querySelector('[data-testid="error"]')?.textContent).toBe("");
    expect(host.querySelector('[data-testid="device"]')?.textContent).toBe("E470C Live 2");

    // After >3s, window focus triggers an immediate silent sync.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3_100);
      window.dispatchEvent(new Event("focus"));
    });
    expect(api.devicesRefreshDeviceDirect).toHaveBeenCalledTimes(4);
    expect(host.querySelector('[data-testid="device"]')?.textContent).toBe("E470C Live 3");

    // Switching back to local stops polling and focus listeners.
    await act(async () => host.querySelector<HTMLButtonElement>('[data-testid="switch-local"]')!.click());
    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
      window.dispatchEvent(new Event("focus"));
    });
    expect(api.devicesRefreshDeviceDirect).toHaveBeenCalledTimes(4);
  });

  it("discards an in-flight silent poll response if a newer manual update landed first", async () => {
    vi.useFakeTimers();
    const initial = directPage();
    const live1 = { ...initial, devices: [{ ...initial.devices[0], name: "E470C Live 1" }] };
    const stalePoll = { ...initial, devices: [{ ...initial.devices[0], name: "E470C Stale Poll" }] };

    let resolveSlowPoll!: (value: ReturnType<typeof directPage>) => void;
    const slowPollPromise = new Promise<ReturnType<typeof directPage>>((resolve) => {
      resolveSlowPoll = resolve;
    });

    api.devicesGetPage.mockResolvedValue(initial);
    api.devicesRefreshDeviceDirect
      .mockResolvedValueOnce(live1)
      .mockReturnValueOnce(slowPollPromise);

    await act(async () => root.render(<DeviceViewProvider><Probe /></DeviceViewProvider>));
    await act(async () => host.querySelector<HTMLButtonElement>('[data-testid="switch-direct"]')!.click());
    expect(host.querySelector('[data-testid="device"]')?.textContent).toBe("E470C Live 1");

    // Start the 15s silent poll (remains pending).
    await act(async () => {
      await vi.advanceTimersByTimeAsync(15_000);
    });
    expect(api.devicesRefreshDeviceDirect).toHaveBeenCalledTimes(2);

    // Meanwhile a manual toggle updates the page state.
    await act(async () => host.querySelector<HTMLButtonElement>('[data-testid="manual-update"]')!.click());
    expect(host.querySelector('[data-testid="device"]')?.textContent).toBe("E470C Manual Toggle");

    // Now the stale silent poll resolves — it must NOT clobber the newer manual update.
    await act(async () => {
      resolveSlowPoll(stalePoll);
      await slowPollPromise;
    });
    expect(host.querySelector('[data-testid="device"]')?.textContent).toBe("E470C Manual Toggle");
  });
});
