import { useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import {
  AlertTriangle,
  ArrowUpCircle,
  CheckCircle2,
  Loader2,
  RefreshCw,
  Terminal,
  X,
} from "lucide-react";
import * as api from "../lib/tauri";
import type {
  CompanionSuiteStatus,
  CompanionSuiteUpgradeResult,
  DevicesPage,
} from "../lib/tauri";
import { getErrorMessage } from "../lib/error";
import { cn } from "../utils";

export interface CompanionSuitesPanelProps {
  mode: "remote" | "local";
  deviceId?: string;
  deviceName?: string;
  directEnabled?: boolean;
  suites: CompanionSuiteStatus[];
  onSuitesUpdated?: (suites: CompanionSuiteStatus[]) => void;
  onRemotePageUpdated?: (page: DevicesPage) => void;
  onLocalUpgraded?: () => Promise<void> | void;
}

export function CompanionSuitesPanel({
  mode,
  deviceId,
  deviceName,
  directEnabled = true,
  suites,
  onSuitesUpdated,
  onRemotePageUpdated,
  onLocalUpgraded,
}: CompanionSuitesPanelProps) {
  const { t } = useTranslation();
  const [checkingKey, setCheckingKey] = useState<string | null>(null);
  const [upgradingSuiteId, setUpgradingSuiteId] = useState<string | null>(null);
  const [lastUpgrade, setLastUpgrade] = useState<CompanionSuiteUpgradeResult | null>(
    null
  );

  const updatesCount = useMemo(
    () =>
      suites.filter((s) => s.cli_update_available || s.skill_update_available)
        .length,
    [suites]
  );

  if (suites.length === 0) {
    return null;
  }

  const isBusy = checkingKey !== null || upgradingSuiteId !== null;
  const actionsDisabled =
    isBusy || (mode === "remote" && (!directEnabled || !deviceId));

  const handleCheck = async (suiteId?: string) => {
    if (mode === "remote" && (!directEnabled || !deviceId)) {
      toast.error(t("devices.companionSuites.directRequired"));
      return;
    }
    const key = suiteId ?? "__all__";
    setCheckingKey(key);
    try {
      if (mode === "remote" && deviceId) {
        const res = await api.devicesCompanionSuiteAction(deviceId, {
          op: "check",
          suite_id: suiteId ?? null,
        });
        onRemotePageUpdated?.(res.page);
        onSuitesUpdated?.(res.suites);
      } else {
        const nextSuites = await api.companionSuitesCheck(suiteId ?? null);
        onSuitesUpdated?.(nextSuites);
      }
      toast.success(t("devices.companionSuites.checkDone"));
    } catch (err) {
      toast.error(getErrorMessage(err, t("common.error")));
    } finally {
      setCheckingKey(null);
    }
  };

  const handleUpgrade = async (suite: CompanionSuiteStatus) => {
    if (mode === "remote" && (!directEnabled || !deviceId)) {
      toast.error(t("devices.companionSuites.directRequired"));
      return;
    }
    setUpgradingSuiteId(suite.id);
    try {
      let result: CompanionSuiteUpgradeResult | null = null;
      if (mode === "remote" && deviceId) {
        const res = await api.devicesCompanionSuiteAction(deviceId, {
          op: "upgrade",
          suite_id: suite.id,
        });
        onRemotePageUpdated?.(res.page);
        onSuitesUpdated?.(res.suites);
        result = res.upgrade_result ?? null;
      } else {
        result = await api.companionSuiteUpgrade(suite.id);
        const refreshed = await api.companionSuitesList().catch(() => [result!.status]);
        onSuitesUpdated?.(refreshed);
        await onLocalUpgraded?.();
      }
      if (result) {
        setLastUpgrade(result);
        const cliNote =
          result.cli_upgraded && result.cli_after
            ? `${suite.cli_name} ${result.cli_before ?? "—"} → ${result.cli_after}`
            : `${suite.cli_name} ${result.cli_after ?? t("devices.companionSuites.notInstalled")}`;
        toast.success(
          t("devices.companionSuites.upgradeSuccessToast", {
            suite: suite.display_name,
            cli: cliNote,
            updated: result.skills_updated.length,
            added: result.skills_added.length,
          })
        );
        if (result.warnings.length > 0) {
          toast.warning(result.warnings[0]);
        }
      }
    } catch (err) {
      toast.error(getErrorMessage(err, t("common.error")));
    } finally {
      setUpgradingSuiteId(null);
    }
  };

  return (
    <section
      className="app-panel p-4"
      data-testid="companion-suites-panel"
    >
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-2">
            <Terminal className="h-4 w-4 shrink-0 text-accent" />
            <h2 className="app-section-title">
              {t("devices.companionSuites.title")}
            </h2>
            <span className="app-badge text-[11px]">{suites.length}</span>
            {mode === "remote" && deviceName && (
              <span className="rounded-full bg-surface-hover px-2 py-0.5 text-[11px] text-muted">
                {deviceName}
              </span>
            )}
            {updatesCount > 0 && (
              <span
                data-testid="companion-suites-updates-badge"
                className="rounded-full bg-amber-500/12 px-2 py-0.5 text-[11px] font-medium text-amber-600 dark:text-amber-400"
              >
                {t("devices.companionSuites.updatesAvailable", {
                  count: updatesCount,
                })}
              </span>
            )}
          </div>
          <p className="mt-1 text-[12px] text-muted">
            {t("devices.companionSuites.subtitle")}
          </p>
        </div>

        <button
          type="button"
          onClick={() => void handleCheck()}
          disabled={actionsDisabled}
          data-testid="companion-suites-check-all"
          className="app-button-secondary inline-flex shrink-0 items-center gap-1.5"
        >
          {checkingKey === "__all__" ? (
            <Loader2 className="h-3.5 w-3.5 animate-spin" />
          ) : (
            <RefreshCw className="h-3.5 w-3.5" />
          )}
          {t("devices.companionSuites.checkAll")}
        </button>
      </div>

      {lastUpgrade && (
        <div
          data-testid="companion-suites-upgrade-summary"
          className="mt-3 flex items-start justify-between gap-2 rounded-lg border border-emerald-500/30 bg-emerald-500/10 px-3 py-2 text-[12px] text-emerald-700 dark:text-emerald-300"
        >
          <div className="min-w-0 flex-1 space-y-0.5">
            <div className="font-medium">
              {t("devices.companionSuites.upgradeSummaryLine", {
                suite: lastUpgrade.status.display_name,
                cli: lastUpgrade.cli_upgraded
                  ? `${lastUpgrade.cli_before ?? "—"} → ${lastUpgrade.cli_after ?? "—"}`
                  : lastUpgrade.cli_after ?? t("devices.companionSuites.notInstalled"),
                updated: lastUpgrade.skills_updated.length,
                added: lastUpgrade.skills_added.length,
                unchanged: lastUpgrade.skills_unchanged.length,
              })}
            </div>
            {lastUpgrade.warnings.length > 0 && (
              <div className="text-[11px] text-amber-700 dark:text-amber-300">
                {lastUpgrade.warnings.join(" · ")}
              </div>
            )}
          </div>
          <button
            type="button"
            onClick={() => setLastUpgrade(null)}
            aria-label={t("devices.closeModal")}
            className="rounded-md p-0.5 text-emerald-700/70 hover:text-emerald-700 dark:text-emerald-300/70 dark:hover:text-emerald-300"
          >
            <X className="h-3.5 w-3.5" />
          </button>
        </div>
      )}

      <div className="mt-3 grid grid-cols-1 gap-2.5 md:grid-cols-2">
        {suites.map((suite) => {
          const hasUpdate =
            suite.cli_update_available || suite.skill_update_available;
          const isChecking =
            checkingKey === "__all__" || checkingKey === suite.id;
          const isUpgrading = upgradingSuiteId === suite.id;

          return (
            <div
              key={suite.id}
              data-testid={`companion-suite-card-${suite.id}`}
              className="flex flex-col rounded-xl border border-border-subtle bg-surface p-3 transition-colors hover:border-border"
            >
              <div className="flex items-start justify-between gap-2">
                <div className="min-w-0 flex-1">
                  <div className="flex flex-wrap items-center gap-1.5">
                    <span className="truncate text-[13px] font-semibold text-primary">
                      {suite.display_name}
                    </span>
                    <span className="rounded-full bg-surface-hover px-1.5 py-px text-[11px] font-medium text-muted tabular-nums">
                      {t("devices.companionSuites.skillCount", {
                        count: suite.skill_names.length,
                      })}
                    </span>
                  </div>
                  <p
                    className="mt-0.5 truncate font-mono text-[11px] text-faint"
                    title={suite.source_summary}
                  >
                    {suite.source_summary}
                  </p>
                </div>

                {hasUpdate ? (
                  <span className="inline-flex shrink-0 items-center gap-1 rounded-full bg-amber-500/12 px-2 py-0.5 text-[11px] font-medium text-amber-600 dark:text-amber-400">
                    <ArrowUpCircle className="h-3 w-3" />
                    {t("devices.companionSuites.statusUpdateAvailable")}
                  </span>
                ) : suite.check_error ? (
                  <span className="inline-flex shrink-0 items-center gap-1 rounded-full bg-red-500/10 px-2 py-0.5 text-[11px] font-medium text-red-600 dark:text-red-400">
                    <AlertTriangle className="h-3 w-3" />
                    {t("devices.companionSuites.statusError")}
                  </span>
                ) : suite.checked_at ? (
                  <span className="inline-flex shrink-0 items-center gap-1 rounded-full bg-emerald-500/10 px-2 py-0.5 text-[11px] font-medium text-emerald-600 dark:text-emerald-400">
                    <CheckCircle2 className="h-3 w-3" />
                    {t("devices.companionSuites.statusUpToDate")}
                  </span>
                ) : (
                  <span className="shrink-0 rounded-full bg-surface-hover px-2 py-0.5 text-[11px] font-medium text-muted">
                    {t("devices.companionSuites.statusUnchecked")}
                  </span>
                )}
              </div>

              <div className="mt-2.5 space-y-1 rounded-lg bg-bg-secondary/60 px-2.5 py-2 font-mono text-[11px]">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <span className="text-muted">CLI · {suite.cli_name}</span>
                  <span
                    className={cn(
                      "font-medium",
                      suite.cli_update_available
                        ? "text-amber-600 dark:text-amber-400"
                        : "text-secondary"
                    )}
                  >
                    {suite.cli_installed
                      ? suite.cli_version ?? t("devices.companionSuites.installed")
                      : t("devices.companionSuites.notInstalled")}
                    {suite.cli_update_available && suite.latest_cli_version
                      ? ` → ${suite.latest_cli_version}`
                      : ""}
                  </span>
                </div>

                <div className="flex flex-wrap items-center justify-between gap-2">
                  <span className="text-muted">Skills</span>
                  <span
                    className={cn(
                      "font-medium",
                      suite.skill_update_available
                        ? "text-amber-600 dark:text-amber-400"
                        : "text-secondary"
                    )}
                  >
                    {suite.skill_version
                      ? suite.skill_update_available && suite.latest_skill_version
                        ? `${suite.skill_version} → ${suite.latest_skill_version}`
                        : suite.skill_version
                      : suite.skill_update_available
                        ? t("devices.companionSuites.statusUpdateAvailable")
                        : t("devices.companionSuites.skillCount", {
                            count: suite.skill_names.length,
                          })}
                  </span>
                </div>
              </div>

              {suite.check_error && (
                <p
                  className="mt-2 truncate text-[11px] text-red-600 dark:text-red-400"
                  title={suite.check_error}
                >
                  {suite.check_error}
                </p>
              )}

              <div className="mt-3 flex items-center justify-end gap-1.5">
                <button
                  type="button"
                  onClick={() => void handleCheck(suite.id)}
                  disabled={actionsDisabled}
                  data-testid={`companion-suite-check-${suite.id}`}
                  className="app-button-secondary inline-flex h-7 items-center gap-1 px-2.5 text-[11px]"
                >
                  {isChecking ? (
                    <Loader2 className="h-3 w-3 animate-spin" />
                  ) : (
                    <RefreshCw className="h-3 w-3" />
                  )}
                  {t("devices.companionSuites.check")}
                </button>
                <button
                  type="button"
                  onClick={() => void handleUpgrade(suite)}
                  disabled={actionsDisabled}
                  data-testid={`companion-suite-upgrade-${suite.id}`}
                  className={cn(
                    "inline-flex h-7 items-center gap-1 px-2.5 text-[11px]",
                    hasUpdate ? "app-button-primary" : "app-button-secondary"
                  )}
                >
                  {isUpgrading ? (
                    <Loader2 className="h-3 w-3 animate-spin" />
                  ) : (
                    <ArrowUpCircle className="h-3 w-3" />
                  )}
                  {isUpgrading
                    ? t("devices.companionSuites.upgrading")
                    : hasUpdate
                      ? t("devices.companionSuites.syncUpgrade")
                      : t("devices.companionSuites.resync")}
                </button>
              </div>
            </div>
          );
        })}
      </div>
    </section>
  );
}
