import { useState } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import { AlertTriangle, Sparkles } from "lucide-react";
import * as api from "../lib/tauri";
import type { DevicesPage, DeviceWithStatus, RemoteToolOption } from "../lib/tauri";
import { isDirectConnectionEnabled } from "../lib/remoteAgents";
import { getErrorMessage } from "../lib/error";
import { cn, compactHomePath } from "../utils";
import { AgentIcon } from "./AgentIcon";
import { ToggleSwitch } from "./ToggleSwitch";

export function RemoteHarnessManager({
  device,
  onPageUpdated,
  gridClassName = "grid grid-cols-1 gap-2 md:grid-cols-2 xl:grid-cols-3",
}: {
  device: DeviceWithStatus;
  onPageUpdated: (page: DevicesPage) => void;
  gridClassName?: string;
}) {
  const { t } = useTranslation();
  const [busyKey, setBusyKey] = useState<string | null>(null);

  const tools = device.available_tools ?? [];
  const isDirect = isDirectConnectionEnabled(device);

  const handleToggle = async (tool: RemoteToolOption) => {
    if (!isDirect || busyKey !== null) return;
    const nextEnabled = !tool.authorized;
    setBusyKey(tool.key);
    try {
      await api.devicesSetRemoteAgentEnabled(device.id, tool.key, nextEnabled);
      const updatedPage = await api.devicesGetPage();
      onPageUpdated(updatedPage);
      toast.success(
        nextEnabled
          ? t("devices.harnessManager.enabledToast", {
              tool: tool.name,
              device: device.name,
            })
          : t("devices.harnessManager.disabledToast", {
              tool: tool.name,
              device: device.name,
            }),
      );
    } catch (err) {
      toast.error(getErrorMessage(err, t("common.error")));
    } finally {
      setBusyKey(null);
    }
  };

  return (
    <div className="space-y-2.5" data-testid="remote-harness-manager">
      {!isDirect && (
        <div
          className="app-panel flex items-center gap-2 border-amber-500/30 bg-amber-500/5 px-3.5 py-2.5 text-[12px] text-amber-700 dark:text-amber-300"
          data-testid="remote-harness-direct-required"
        >
          <AlertTriangle className="h-3.5 w-3.5 shrink-0" />
          <span>{t("devices.harnessManager.directRequired")}</span>
        </div>
      )}

      {isDirect && !device.online && (
        <div
          className="app-panel flex items-center gap-2 border-amber-500/30 bg-amber-500/5 px-3.5 py-2.5 text-[12px] text-amber-700 dark:text-amber-300"
          data-testid="remote-harness-offline-hint"
        >
          <AlertTriangle className="h-3.5 w-3.5 shrink-0" />
          <span>{t("devices.harnessManager.offlineHint")}</span>
        </div>
      )}

      {tools.length === 0 ? (
        <div
          className="app-panel flex flex-col items-center justify-center px-4 py-8 text-center"
          data-testid="remote-harness-empty"
        >
          <p className="text-[13px] text-muted">
            {t("devices.harnessManager.emptyHint")}
          </p>
        </div>
      ) : (
        <div className={gridClassName}>
          {tools.map((tool) => {
            const isBusy = busyKey === tool.key;
            return (
              <div
                key={tool.key}
                data-testid={`remote-harness-card-${tool.key}`}
                className={cn(
                  "flex h-full flex-col gap-1.5 rounded-xl border px-3.5 py-3 transition-colors",
                  tool.authorized
                    ? "border-border bg-surface"
                    : "border-border-subtle bg-bg-secondary",
                )}
              >
                <div className="flex items-start gap-2.5">
                  <AgentIcon
                    agentKey={tool.key}
                    displayName={tool.name}
                    className="mt-px h-6 w-6 shrink-0 rounded-md"
                  />
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center gap-1.5">
                      <h3
                        className={cn(
                          "truncate text-[14px] font-semibold",
                          tool.authorized || tool.detected
                            ? "text-primary"
                            : "text-muted",
                        )}
                        title={tool.name}
                      >
                        {tool.name}
                      </h3>
                    </div>
                    <div className="mt-0.5 flex flex-wrap items-center gap-1">
                      <span
                        className={cn(
                          "rounded-full px-2 py-0.5 text-[11px] font-medium",
                          tool.detected
                            ? "bg-emerald-500/10 text-emerald-600 dark:text-emerald-400"
                            : "bg-surface-hover text-muted",
                        )}
                      >
                        {tool.detected
                          ? t("devices.harnessManager.detected")
                          : t("devices.harnessManager.notDetected")}
                      </span>
                      {tool.managed_by_hermes_discovery && (
                        <span className="inline-flex items-center gap-1 rounded-full bg-sky-500/10 px-2 py-0.5 text-[11px] font-medium text-sky-700 dark:text-sky-300">
                          <Sparkles className="h-2.5 w-2.5" />
                          {t("devices.harnessManager.hermesAutoDiscovered")}
                        </span>
                      )}
                    </div>
                  </div>
                  <ToggleSwitch
                    className="mt-0.5"
                    checked={tool.authorized}
                    loading={isBusy}
                    disabled={!isDirect || (busyKey !== null && !isBusy)}
                    title={tool.name}
                    onChange={() => void handleToggle(tool)}
                  />
                </div>
                <p
                  className="truncate font-mono text-[12px] leading-tight text-muted"
                  title={tool.skills_dir}
                >
                  {compactHomePath(tool.skills_dir)}
                </p>
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}
