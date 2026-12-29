/* eslint-disable react-refresh/only-export-components */
import { createContext, useCallback, useContext, useEffect, useRef, useState } from "react";
import type { ReactNode } from "react";
import { isDirectConnectionEnabled } from "../lib/remoteAgents";
import * as api from "../lib/tauri";
import type { DevicesPage } from "../lib/tauri";

/** Which machine the library-facing UI is looking at: "local" or a device id
 * from the channel registry. Persisted; falls back to "local" if the stored
 * device stops existing. */
export type DeviceView = "local" | string;

interface DeviceViewContextValue {
  view: DeviceView;
  setView: (v: DeviceView) => void;
  devicesPage: DevicesPage | null;
  setDevicesPage: (page: DevicesPage) => void;
  refreshDevices: () => Promise<void>;
  refreshDevice: (deviceId: string) => Promise<DevicesPage | null>;
  devicesLoading: boolean;
  devicesError: string | null;
}

const Ctx = createContext<DeviceViewContextValue | null>(null);

const STORAGE_KEY = "skills-manager:device-view";

function formatDeviceError(err: unknown): string {
  if (err instanceof Error) return err.message;
  if (typeof err === "object" && err !== null && "message" in err) {
    const message = (err as { message: unknown }).message;
    if (typeof message === "string" && message) return message;
  }
  return String(err);
}

export function DeviceViewProvider({ children }: { children: ReactNode }) {
  const [view, setViewState] = useState<DeviceView>(() => {
    try {
      return localStorage.getItem(STORAGE_KEY) || "local";
    } catch {
      return "local";
    }
  });
  const [devicesPage, setDevicesPageState] = useState<DevicesPage | null>(null);
  const [devicesLoading, setDevicesLoading] = useState(false);
  const [devicesError, setDevicesError] = useState<string | null>(null);
  const lastAutoRefreshedViewRef = useRef<string | null>(null);
  const devicesLoadingRef = useRef(false);
  const silentInFlightRef = useRef(false);
  const lastSilentSyncAtRef = useRef(0);
  const pageRevisionRef = useRef(0);

  const updateDevicesLoading = useCallback((next: boolean) => {
    devicesLoadingRef.current = next;
    setDevicesLoading(next);
  }, []);

  const applyPage = useCallback((page: DevicesPage) => {
    pageRevisionRef.current += 1;
    setDevicesPageState(page);
    // Only a successful page read can invalidate a remembered selection.
    setViewState((current) => {
      if (current !== "local" && !page.devices.some((d) => d.id === current)) {
        try { localStorage.setItem(STORAGE_KEY, "local"); } catch { /* unavailable */ }
        return "local";
      }
      return current;
    });
  }, []);

  // Load the local projection at startup without requiring network access.
  useEffect(() => {
    let active = true;
    updateDevicesLoading(true);
    void api.devicesGetPage()
      .then((page) => {
        if (active) { applyPage(page); setDevicesError(null); }
      })
      .catch((err: unknown) => {
        if (active) setDevicesError(formatDeviceError(err));
      })
      .finally(() => { if (active) updateDevicesLoading(false); });
    return () => { active = false; };
  }, [applyPage, updateDevicesLoading]);

  const refreshDevice = useCallback(async (deviceId: string): Promise<DevicesPage | null> => {
    updateDevicesLoading(true);
    setDevicesError(null);
    try {
      const dev = devicesPage?.devices.find((d) => d.id === deviceId);
      const isDirect = Boolean(dev && isDirectConnectionEnabled(dev));
      const page = isDirect
        ? await api.devicesRefreshDeviceDirect(deviceId)
        : await api.devicesRefreshChannel();
      applyPage(page);
      return page;
    } catch (err) {
      setDevicesError(formatDeviceError(err));
      return null;
    } finally {
      updateDevicesLoading(false);
    }
  }, [applyPage, devicesPage, updateDevicesLoading]);

  const silentRefreshDevice = useCallback(async (deviceId: string) => {
    if (silentInFlightRef.current || devicesLoadingRef.current) return;
    silentInFlightRef.current = true;
    lastSilentSyncAtRef.current = Date.now();
    const startRevision = pageRevisionRef.current;
    try {
      const page = await api.devicesRefreshDeviceDirect(deviceId);
      if (pageRevisionRef.current === startRevision) {
        applyPage(page);
      }
    } catch {
      // Transient background sync errors must not flicker UI or clobber explicit error state.
    } finally {
      silentInFlightRef.current = false;
    }
  }, [applyPage]);

  const activeDevice = view !== "local"
    ? devicesPage?.devices.find((d) => d.id === view) ?? null
    : null;
  const activeDirectDeviceId =
    activeDevice && isDirectConnectionEnabled(activeDevice) ? activeDevice.id : null;

  // Automatically fetch live state when switching to a direct-connected device.
  useEffect(() => {
    if (view === "local") {
      lastAutoRefreshedViewRef.current = null;
      return;
    }
    if (!activeDirectDeviceId || lastAutoRefreshedViewRef.current === activeDirectDeviceId) return;
    lastAutoRefreshedViewRef.current = activeDirectDeviceId;
    lastSilentSyncAtRef.current = Date.now();
    void refreshDevice(activeDirectDeviceId);
  }, [view, activeDirectDeviceId, refreshDevice]);

  // Lightweight silent background sync while viewing a direct-connected device.
  useEffect(() => {
    if (!activeDirectDeviceId) return;

    const intervalId = window.setInterval(() => {
      if (typeof document !== "undefined" && document.visibilityState === "hidden") {
        return;
      }
      void silentRefreshDevice(activeDirectDeviceId);
    }, 15_000);

    const triggerImmediateIfReady = () => {
      if (typeof document !== "undefined" && document.visibilityState === "hidden") {
        return;
      }
      if (Date.now() - lastSilentSyncAtRef.current < 3_000) {
        return;
      }
      void silentRefreshDevice(activeDirectDeviceId);
    };

    const handleFocus = () => {
      triggerImmediateIfReady();
    };

    const handleVisibilityChange = () => {
      if (typeof document !== "undefined" && document.visibilityState === "visible") {
        triggerImmediateIfReady();
      }
    };

    window.addEventListener("focus", handleFocus);
    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", handleVisibilityChange);
    }

    return () => {
      window.clearInterval(intervalId);
      window.removeEventListener("focus", handleFocus);
      if (typeof document !== "undefined") {
        document.removeEventListener("visibilitychange", handleVisibilityChange);
      }
    };
  }, [activeDirectDeviceId, silentRefreshDevice]);

  // A user refresh refreshes all direct devices (or legacy fallback in backend).
  const refreshDevices = useCallback(async () => {
    updateDevicesLoading(true);
    setDevicesError(null);
    try {
      applyPage(await api.devicesRefreshChannel());
    } catch (err) {
      // Retain the previous projection and its original reported timestamps.
      setDevicesError(formatDeviceError(err));
    } finally {
      updateDevicesLoading(false);
    }
  }, [applyPage, updateDevicesLoading]);

  const setView = useCallback((v: DeviceView) => {
    setViewState(v);
    try {
      localStorage.setItem(STORAGE_KEY, v);
    } catch {
      /* ignore */
    }
  }, []);

  return (
    <Ctx.Provider
      value={{
        view,
        setView,
        devicesPage,
        setDevicesPage: applyPage,
        refreshDevices,
        refreshDevice,
        devicesLoading,
        devicesError,
      }}
    >
      {children}
    </Ctx.Provider>
  );
}

const DEFAULT_DEVICE_VIEW: DeviceViewContextValue = {
  view: "local",
  setView: () => {},
  devicesPage: null,
  setDevicesPage: () => {},
  refreshDevices: async () => {},
  refreshDevice: async () => null,
  devicesLoading: false,
  devicesError: null,
};

export function useDeviceView(): DeviceViewContextValue {
  const ctx = useContext(Ctx);
  if (!ctx) throw new Error("useDeviceView must be used within DeviceViewProvider");
  return ctx;
}

/** Falls back to the read-only local view when rendered without a provider (e.g. unit tests). */
export function useOptionalDeviceView(): DeviceViewContextValue {
  return useContext(Ctx) ?? DEFAULT_DEVICE_VIEW;
}
