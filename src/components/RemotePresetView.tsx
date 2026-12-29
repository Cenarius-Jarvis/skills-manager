import { useMemo, useState } from "react";
import { Navigate } from "react-router-dom";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import {
  Check,
  LayoutGrid,
  List,
  Loader2,
  Monitor,
  Play,
  RotateCcw,
  Search,
  ShieldCheck,
  X,
} from "lucide-react";
import * as api from "../lib/tauri";
import type { DevicesPage, DeviceWithStatus, RemotePresetInfo } from "../lib/tauri";
import {
  getRemoteAgentLabel,
  getRemoteTransportKind,
  isDirectConnectionEnabled,
  mergeRemoteAgents,
  partitionRemoteAgents,
  type MergedRemoteAgent,
} from "../lib/remoteAgents";
import { getPresetIconOption } from "../lib/presetIcons";
import { getErrorMessage } from "../lib/error";
import {
  delayedExitClassName,
  useDelayedFilterExit,
} from "../hooks/useDelayedFilterExit";
import { cn } from "../utils";
import { AgentIcon } from "./AgentIcon";
import { ToggleSwitch } from "./ToggleSwitch";

type FilterMode = "all" | "enabled" | "available";

export function RemotePresetView({
  device,
  presetId,
  onPageUpdated,
}: {
  device: DeviceWithStatus;
  presetId: string;
  onPageUpdated: (page: DevicesPage) => void;
}) {
  const { t } = useTranslation();
  const [search, setSearch] = useState("");
  const [filterMode, setFilterMode] = useState<FilterMode>("all");
  const [viewMode, setViewMode] = useState<"grid" | "list">("grid");
  const [busySkill, setBusySkill] = useState<string | null>(null);
  const [deployModalOpen, setDeployModalOpen] = useState(false);
  const [selectedAgents, setSelectedAgents] = useState<Set<string>>(new Set());
  const [batchBusy, setBatchBusy] = useState<"deploy" | "undeploy" | null>(null);

  const skillExit = useDelayedFilterExit(
    filterMode !== "all",
    `${device.id}:${presetId}:${filterMode}`
  );

  const preset: RemotePresetInfo | undefined = useMemo(
    () => (device.presets ?? []).find((p) => p.id === presetId),
    [device.presets, presetId]
  );

  const mergedAgents = useMemo(() => mergeRemoteAgents(device), [device]);
  const { harnessAgents, projectAgents } = useMemo(
    () => partitionRemoteAgents(mergedAgents),
    [mergedAgents]
  );

  const isDirect = isDirectConnectionEnabled(device);
  const transport = getRemoteTransportKind(device);
  const transportBadgeClass = isDirect
    ? "border-emerald-500/30 bg-emerald-500/10 text-emerald-600 dark:text-emerald-400"
    : "border-border-subtle bg-surface text-muted";

  const librarySkills = useMemo(() => device.library?.skills ?? [], [device.library]);
  const descriptions = useMemo(
    () => device.skill_descriptions ?? {},
    [device.skill_descriptions]
  );

  const presetSkillSet = useMemo(
    () => new Set(preset?.skill_names ?? []),
    [preset]
  );

  const deployedAgentsBySkill = useMemo(() => {
    const map = new Map<string, MergedRemoteAgent[]>();
    for (const agent of mergedAgents) {
      for (const skillName of agent.deployedSkills) {
        const list = map.get(skillName);
        if (list) list.push(agent);
        else map.set(skillName, [agent]);
      }
    }
    return map;
  }, [mergedAgents]);

  const filteredSkills = useMemo(() => {
    const q = search.trim().toLowerCase();
    return librarySkills.filter((skill) => {
      const included = presetSkillSet.has(skill.name);
      const matchesFilter =
        filterMode === "all" ||
        (filterMode === "enabled" && included) ||
        (filterMode === "available" && !included);
      if (!matchesFilter && !skillExit.isHeldVisible(skill.name)) return false;
      if (!q) return true;
      const desc = descriptions[skill.name] ?? "";
      return skill.name.toLowerCase().includes(q) || desc.toLowerCase().includes(q);
    });
  }, [librarySkills, presetSkillSet, filterMode, search, descriptions, skillExit]);

  if (!preset) {
    return <Navigate to="/my-skills" replace />;
  }

  const presetIcon = getPresetIconOption(preset);
  const PresetIcon = presetIcon.icon;

  const openDeployModal = () => {
    setSelectedAgents(new Set(mergedAgents.map((a) => a.key)));
    setDeployModalOpen(true);
  };

  const toggleAgentSelection = (key: string) => {
    setSelectedAgents((prev) => {
      const next = new Set(prev);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  };

  const handleToggleSkill = async (skillName: string, included: boolean) => {
    if (!isDirect) {
      toast.error(t("remotePreset.directRequired"));
      return;
    }
    setBusySkill(skillName);
    try {
      const res = await api.devicesRemotePresetAction(device.id, {
        op: "set_skill",
        preset_id: preset.id,
        skill_name: skillName,
        included,
      });
      const willLeaveFilter =
        (filterMode === "enabled" && !included) ||
        (filterMode === "available" && included);
      skillExit.markToggled(skillName, willLeaveFilter);
      onPageUpdated(res.page);
      toast.success(
        included ? t("mySkills.enabledInPreset") : t("mySkills.disabledInPreset")
      );
    } catch (err) {
      toast.error(getErrorMessage(err, t("common.error")));
    } finally {
      setBusySkill(null);
    }
  };

  const handleBatchAction = async (kind: "deploy" | "undeploy") => {
    const agentKeys = Array.from(selectedAgents);
    if (agentKeys.length === 0) {
      toast.error(t("presetActions.selectAgents"));
      return;
    }
    setBatchBusy(kind);
    try {
      const res = await api.devicesRemotePresetAction(device.id, {
        op: kind === "deploy" ? "deploy_to_agents" : "undeploy_from_agents",
        preset_id: preset.id,
        agent_keys: agentKeys,
      });
      onPageUpdated(res.page);
      toast.success(
        t(
          kind === "deploy"
            ? "remotePreset.deploySummary"
            : "remotePreset.undeploySummary",
          {
            agents: agentKeys.length,
            applied: res.applied,
            skipped: res.skipped,
          }
        )
      );
      if (res.errors.length > 0) {
        toast.warning(
          t("remotePreset.partialWarning", {
            count: res.errors.length,
            first: res.errors[0],
          })
        );
      }
      setDeployModalOpen(false);
    } catch (err) {
      toast.error(getErrorMessage(err, t("common.error")));
    } finally {
      setBatchBusy(null);
    }
  };

  const agentBadgeLabel = (agent: MergedRemoteAgent) =>
    getRemoteAgentLabel(agent);

  const canBatchOperate =
    isDirect && preset.skill_names.length > 0 && mergedAgents.length > 0;

  return (
    <div className="app-page" data-testid={`remote-preset-view-${preset.id}`}>
      <div className="app-page-header flex flex-wrap items-start justify-between gap-3 pr-2 pb-1">
        <div className="min-w-0 flex-1">
          <h1 className="app-page-title flex items-center gap-2">
            <PresetIcon className={cn("h-5 w-5 shrink-0", presetIcon.colorClass)} />
            <span className="truncate">{preset.name}</span>
            <span className="app-badge" data-testid="remote-preset-skill-count">
              {preset.skill_names.length}
            </span>
          </h1>
          <p className="app-page-subtitle">
            {preset.description || t("mySkills.presetHint")}
          </p>
          <div className="mt-1.5 flex flex-wrap items-center gap-2 text-[12px] text-muted">
            <span className="inline-flex items-center gap-1">
              <Monitor className="h-3.5 w-3.5" />
              {device.name}
            </span>
            <span
              className={cn(
                "inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[11px]",
                transportBadgeClass
              )}
            >
              {isDirect && <ShieldCheck className="h-3 w-3" />}
              {t(`devices.transport.${transport}`)}
            </span>
          </div>
        </div>

        <div className="flex shrink-0 flex-wrap items-center gap-2">
          <button
            type="button"
            data-testid="remote-preset-undeploy-btn"
            disabled={!canBatchOperate}
            onClick={openDeployModal}
            className="app-button-secondary inline-flex items-center gap-1.5 disabled:opacity-50"
          >
            <RotateCcw className="h-3.5 w-3.5" />
            {t("remotePreset.undeployFromAgents")}
          </button>
          <button
            type="button"
            data-testid="remote-preset-apply-btn"
            disabled={!canBatchOperate}
            onClick={openDeployModal}
            className="app-button-primary inline-flex items-center gap-1.5 disabled:opacity-50"
          >
            <Play className="h-3.5 w-3.5" />
            {t("remotePreset.applyToAgents")}
          </button>
        </div>
      </div>

      {!isDirect && (
        <div className="app-panel mb-2 border-amber-500/30 bg-amber-500/5 px-3.5 py-2.5 text-[12px] text-amber-700 dark:text-amber-300">
          {t("remotePreset.directRequired")}
        </div>
      )}

      <div className="app-toolbar">
        <div className="flex flex-1 flex-wrap items-center gap-3">
          <div className="relative w-full min-w-[200px] max-w-[280px]">
            <Search className="absolute left-3 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-muted" />
            <input
              type="text"
              value={search}
              onChange={(e) => setSearch(e.target.value)}
              placeholder={t("devices.remoteSearchPlaceholder")}
              data-testid="remote-preset-search"
              className="app-input w-full pl-9 font-medium"
              autoCapitalize="none"
              autoCorrect="off"
              spellCheck={false}
            />
          </div>

          <div className="app-segmented app-toolbar-segmented shrink-0">
            {(["all", "enabled", "available"] as const).map((mode) => (
              <button
                key={mode}
                type="button"
                data-testid={`remote-preset-filter-${mode}`}
                onClick={() => setFilterMode(mode)}
                className={cn(
                  "app-segmented-button",
                  filterMode === mode && "app-segmented-button-active"
                )}
              >
                {t(`mySkills.filters.${mode}`)}
              </button>
            ))}
          </div>
        </div>

        <div className="app-segmented app-toolbar-segmented shrink-0">
          <button
            type="button"
            data-testid="remote-preset-view-grid"
            aria-pressed={viewMode === "grid"}
            onClick={() => setViewMode("grid")}
            className={cn(
              "rounded-md p-2 transition-colors outline-none",
              viewMode === "grid"
                ? "bg-surface-active text-secondary"
                : "text-muted hover:text-tertiary"
            )}
          >
            <LayoutGrid className="h-4 w-4" />
          </button>
          <button
            type="button"
            data-testid="remote-preset-view-list"
            aria-pressed={viewMode === "list"}
            onClick={() => setViewMode("list")}
            className={cn(
              "rounded-md p-2 transition-colors outline-none",
              viewMode === "list"
                ? "bg-surface-active text-secondary"
                : "text-muted hover:text-tertiary"
            )}
          >
            <List className="h-4 w-4" />
          </button>
        </div>
      </div>

      {librarySkills.length === 0 ? (
        <div className="app-panel flex flex-col items-center justify-center py-14 text-center">
          <p className="text-[13px] text-muted">{t("devices.libraryEmpty")}</p>
        </div>
      ) : filteredSkills.length === 0 ? (
        <div className="app-panel flex flex-col items-center justify-center py-12 text-center">
          <p className="text-[13px] text-muted">{t("mySkills.noMatch")}</p>
          <button
            type="button"
            onClick={() => {
              setSearch("");
              setFilterMode("all");
            }}
            className="app-button-secondary mt-3"
          >
            {t("mySkills.clearFilters")}
          </button>
        </div>
      ) : (
        <div
          className={cn(
            "pb-8",
            viewMode === "grid"
              ? "grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3"
              : "flex flex-col gap-1.5"
          )}
        >
          {filteredSkills.map((skill) => {
            const included = presetSkillSet.has(skill.name);
            const desc = descriptions[skill.name] ?? "";
            const deployedAgents = deployedAgentsBySkill.get(skill.name) ?? [];
            const isBusy = busySkill === skill.name;
            const exitPhase = skillExit.getPhase(skill.name);

            if (viewMode === "list") {
              return (
                <div
                  key={skill.id}
                  data-testid={`remote-preset-skill-${skill.name}`}
                  data-exit-phase={exitPhase ?? undefined}
                  className={cn(
                    "app-panel flex items-center justify-between gap-3 px-3.5 py-2.5 transition-colors hover:border-border hover:bg-surface-hover",
                    delayedExitClassName(exitPhase)
                  )}
                >
                  <div className="flex min-w-0 flex-1 items-center gap-2.5">
                    <span
                      className={cn(
                        "h-2 w-2 shrink-0 rounded-full",
                        included
                          ? "bg-accent-light shadow-[0_0_0_3px_var(--color-accent-bg)]"
                          : "bg-surface-active"
                      )}
                    />
                    <span className="truncate text-[14px] font-semibold text-primary">
                      {skill.name}
                    </span>
                    {desc && (
                      <span className="min-w-0 flex-1 truncate text-[12px] text-muted">
                        {desc}
                      </span>
                    )}
                  </div>
                  <div className="flex shrink-0 items-center gap-2">
                    {deployedAgents.slice(0, 3).map((agent) => (
                      <span
                        key={agent.key}
                        className="inline-flex items-center gap-1 rounded-full bg-surface-hover px-2 py-0.5 text-[11px] text-muted"
                      >
                        <AgentIcon
                          agentKey={agent.key}
                          displayName={agent.displayName}
                          className="h-3.5 w-3.5 rounded-full border-0"
                        />
                        {agentBadgeLabel(agent)}
                      </span>
                    ))}
                    {deployedAgents.length > 3 && (
                      <span className="text-[11px] text-faint">
                        +{deployedAgents.length - 3}
                      </span>
                    )}
                    <ToggleSwitch
                      checked={included}
                      loading={isBusy}
                      disabled={!isDirect || (busySkill !== null && !isBusy)}
                      title={skill.name}
                      onChange={() => void handleToggleSkill(skill.name, !included)}
                    />
                  </div>
                </div>
              );
            }

            return (
              <div
                key={skill.id}
                data-testid={`remote-preset-skill-${skill.name}`}
                data-exit-phase={exitPhase ?? undefined}
                className={cn(
                  "app-panel flex h-full flex-col shadow-card transition-all hover:border-border hover:shadow-card-hover",
                  delayedExitClassName(exitPhase)
                )}
              >
                <div className="flex items-center gap-2.5 px-3.5 pt-3 pb-1.5">
                  <span
                    className={cn(
                      "h-2 w-2 shrink-0 rounded-full",
                      included
                        ? "bg-accent-light shadow-[0_0_0_3px_var(--color-accent-bg)]"
                        : "bg-surface-active"
                    )}
                  />
                  <h3
                    className="flex-1 truncate text-[14px] font-semibold text-primary"
                    title={skill.name}
                  >
                    {skill.name}
                  </h3>
                  <ToggleSwitch
                    checked={included}
                    loading={isBusy}
                    disabled={!isDirect || (busySkill !== null && !isBusy)}
                    title={skill.name}
                    onChange={() => void handleToggleSkill(skill.name, !included)}
                  />
                </div>

                <div className="px-3.5 pb-3">
                  <p className="truncate text-[13px] leading-[18px] text-muted" title={desc}>
                    {desc || "—"}
                  </p>
                </div>

                <div className="mt-auto flex flex-wrap items-center gap-1.5 border-t border-border-faint px-3.5 py-2.5">
                  {deployedAgents.length === 0 ? (
                    <span className="text-[11px] text-faint">
                      {t("remotePreset.noDeployedAgents")}
                    </span>
                  ) : (
                    <>
                      {deployedAgents.slice(0, 4).map((agent) => (
                        <span
                          key={agent.key}
                          className="inline-flex items-center gap-1 rounded-full border border-border-subtle bg-bg-secondary px-2 py-0.5 text-[11px] text-secondary"
                        >
                          <AgentIcon
                            agentKey={agent.key}
                            displayName={agent.displayName}
                            className="h-3.5 w-3.5 rounded-full border-0"
                          />
                          <span className="max-w-[90px] truncate">
                            {agentBadgeLabel(agent)}
                          </span>
                        </span>
                      ))}
                      {deployedAgents.length > 4 && (
                        <span className="text-[11px] text-faint">
                          +{deployedAgents.length - 4}
                        </span>
                      )}
                    </>
                  )}
                </div>
              </div>
            );
          })}
        </div>
      )}

      {deployModalOpen && (
        <div
          className="fixed inset-0 z-50 flex items-center justify-center"
          data-testid="remote-preset-deploy-dialog"
        >
          <div
            className="absolute inset-0 bg-black/70 backdrop-blur-sm"
            onClick={() => !batchBusy && setDeployModalOpen(false)}
          />
          <div className="relative flex max-h-[calc(85vh/var(--app-scale))] w-full max-w-[480px] flex-col rounded-xl border border-border bg-surface p-5 shadow-2xl">
            <div className="mb-2 flex items-center justify-between gap-2">
              <h2 className="truncate text-[14px] font-semibold text-primary">
                {t("remotePreset.modalTitle", { name: preset.name })}
              </h2>
              <button
                type="button"
                disabled={batchBusy !== null}
                onClick={() => setDeployModalOpen(false)}
                className="rounded-md p-1 text-muted transition-colors hover:text-secondary disabled:opacity-50"
              >
                <X className="h-4 w-4" />
              </button>
            </div>
            <p className="mb-3 text-[12px] text-muted">
              {t("remotePreset.modalHint", {
                device: device.name,
                count: preset.skill_names.length,
              })}
            </p>

            <div className="mb-3 flex flex-wrap items-center gap-1.5">
              <button
                type="button"
                data-testid="remote-preset-select-all"
                onClick={() =>
                  setSelectedAgents(new Set(mergedAgents.map((a) => a.key)))
                }
                className="rounded-full bg-surface-hover px-2.5 py-1 text-[11px] font-medium text-secondary transition-colors hover:bg-surface-active"
              >
                {t("remotePreset.selectAll")}
              </button>
              {projectAgents.length > 0 && (
                <button
                  type="button"
                  data-testid="remote-preset-select-hermes"
                  onClick={() =>
                    setSelectedAgents(
                      new Set(projectAgents.map((a) => a.key))
                    )
                  }
                  className="rounded-full bg-surface-hover px-2.5 py-1 text-[11px] font-medium text-secondary transition-colors hover:bg-surface-active"
                >
                  {t("remotePreset.selectHermesOnly")}
                </button>
              )}
              <button
                type="button"
                data-testid="remote-preset-clear-selection"
                onClick={() => setSelectedAgents(new Set())}
                className="rounded-full bg-surface-hover px-2.5 py-1 text-[11px] font-medium text-muted transition-colors hover:bg-surface-active hover:text-secondary"
              >
                {t("remotePreset.clearSelection")}
              </button>
            </div>

            <div className="min-h-0 flex-1 space-y-3 overflow-y-auto pr-1">
              {harnessAgents.length > 0 && (
                <div>
                  <div className="mb-1.5 text-[11px] font-semibold uppercase tracking-wide text-muted">
                    {t("sidebar.globalWorkspace")}
                  </div>
                  <div className="space-y-1">
                    {harnessAgents.map((agent) => {
                      const checked = selectedAgents.has(agent.key);
                      const label = getRemoteAgentLabel(agent);
                      return (
                        <label
                          key={agent.key}
                          className="flex cursor-pointer items-center gap-2.5 rounded-lg border border-border-subtle bg-bg-secondary px-3 py-2 text-[13px] transition-colors hover:border-border"
                        >
                          <input
                            type="checkbox"
                            checked={checked}
                            data-testid={`remote-preset-agent-checkbox-${agent.key}`}
                            onChange={() => toggleAgentSelection(agent.key)}
                            className="h-3.5 w-3.5 accent-accent"
                          />
                          <AgentIcon
                            agentKey={agent.key}
                            displayName={label}
                            className="h-5 w-5 rounded-md"
                          />
                          <span className="flex-1 truncate font-medium text-secondary">
                            {label}
                          </span>
                          <span className="text-[11px] text-faint tabular-nums">
                            {agent.deployedSkills.length}
                          </span>
                        </label>
                      );
                    })}
                  </div>
                </div>
              )}

              {projectAgents.length > 0 && (
                <div>
                  <div className="mb-1.5 text-[11px] font-semibold uppercase tracking-wide text-muted">
                    {t("sidebar.projects")}
                  </div>
                  <div className="space-y-1">
                    {projectAgents.map((agent) => {
                      const checked = selectedAgents.has(agent.key);
                      const label = getRemoteAgentLabel(agent);
                      return (
                        <label
                          key={agent.key}
                          className="flex cursor-pointer items-center gap-2.5 rounded-lg border border-border-subtle bg-bg-secondary px-3 py-2 text-[13px] transition-colors hover:border-border"
                        >
                          <input
                            type="checkbox"
                            checked={checked}
                            data-testid={`remote-preset-agent-checkbox-${agent.key}`}
                            onChange={() => toggleAgentSelection(agent.key)}
                            className="h-3.5 w-3.5 accent-accent"
                          />
                          <AgentIcon
                            agentKey={agent.key}
                            displayName={label}
                            className="h-5 w-5 rounded-md"
                          />
                          <span className="flex-1 truncate font-medium text-secondary">
                            {label}
                          </span>
                          <span className="text-[11px] text-faint tabular-nums">
                            {agent.deployedSkills.length}
                          </span>
                        </label>
                      );
                    })}
                  </div>
                </div>
              )}
            </div>

            <div className="mt-4 flex flex-wrap items-center justify-end gap-2 border-t border-border-subtle pt-3">
              <button
                type="button"
                disabled={batchBusy !== null}
                onClick={() => setDeployModalOpen(false)}
                className="rounded-lg px-3 py-1.5 text-[13px] font-medium text-tertiary transition-colors hover:bg-surface-hover hover:text-secondary disabled:opacity-50"
              >
                {t("common.cancel")}
              </button>
              <button
                type="button"
                data-testid="remote-preset-modal-undeploy"
                disabled={batchBusy !== null || selectedAgents.size === 0}
                onClick={() => void handleBatchAction("undeploy")}
                className="app-button-secondary inline-flex items-center gap-1.5 disabled:opacity-50"
              >
                {batchBusy === "undeploy" ? (
                  <Loader2 className="h-3.5 w-3.5 animate-spin" />
                ) : (
                  <RotateCcw className="h-3.5 w-3.5" />
                )}
                {t("remotePreset.undeployButton")}
              </button>
              <button
                type="button"
                data-testid="remote-preset-modal-apply"
                disabled={batchBusy !== null || selectedAgents.size === 0}
                onClick={() => void handleBatchAction("deploy")}
                className="app-button-primary inline-flex items-center gap-1.5 disabled:opacity-50"
              >
                {batchBusy === "deploy" ? (
                  <Loader2 className="h-3.5 w-3.5 animate-spin" />
                ) : (
                  <Check className="h-3.5 w-3.5" />
                )}
                {t("remotePreset.applyButton")}
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
