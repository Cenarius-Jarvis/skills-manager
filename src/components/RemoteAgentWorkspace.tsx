import { useMemo, useState } from "react";
import { useNavigate } from "react-router-dom";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import {
  ChevronRight,
  Globe,
  LayoutGrid,
  List,
  Loader2,
  Monitor,
  RefreshCw,
  Search,
  ShieldCheck,
} from "lucide-react";
import * as api from "../lib/tauri";
import type { DevicesPage, DeviceWithStatus } from "../lib/tauri";
import {
  getRemoteTransportKind,
  isDirectConnectionEnabled,
  mergeRemoteAgents,
} from "../lib/remoteAgents";
import { cn } from "../utils";
import { AgentIcon } from "./AgentIcon";
import { ToggleSwitch } from "./ToggleSwitch";

type FilterTab = "all" | "assigned" | "unassigned";

function errorMessage(err: unknown): string {
  if (err instanceof Error) return err.message;
  if (typeof err === "object" && err !== null && "message" in err) {
    const msg = (err as { message: unknown }).message;
    if (typeof msg === "string" && msg) return msg;
  }
  return String(err);
}

export function RemoteAgentWorkspace({
  device,
  agentKey,
  loading,
  onRefresh,
  onPageUpdated,
}: {
  device: DeviceWithStatus;
  agentKey?: string;
  loading: boolean;
  onRefresh: () => Promise<void>;
  onPageUpdated: (page: DevicesPage) => void;
}) {
  const { t } = useTranslation();
  const navigate = useNavigate();

  const [viewMode, setViewMode] = useState<"grid" | "list">("grid");
  const [search, setSearch] = useState("");
  const [filterTab, setFilterTab] = useState<FilterTab>("all");
  const [busySkill, setBusySkill] = useState<string | null>(null);

  const mergedAgents = useMemo(() => mergeRemoteAgents(device), [device]);
  const transport = getRemoteTransportKind(device);
  const isDirect = isDirectConnectionEnabled(device);
  const transportBadgeClass = isDirect
    ? "border-emerald-500/30 bg-emerald-500/10 text-emerald-600 dark:text-emerald-400"
    : "border-border-subtle bg-surface text-muted";

  const selectedAgent = useMemo(() => {
    if (!agentKey) return null;
    return (
      mergedAgents.find((a) => a.key === agentKey) ?? {
        key: agentKey,
        displayName: agentKey,
        rootPath: null,
        deployedSkills: [],
      }
    );
  }, [agentKey, mergedAgents]);

  const deployedSet = useMemo(
    () => new Set(selectedAgent?.deployedSkills ?? []),
    [selectedAgent]
  );

  const librarySkills = useMemo(() => device.library?.skills ?? [], [device.library]);
  const descriptions = useMemo(
    () => device.skill_descriptions ?? {},
    [device.skill_descriptions]
  );

  const counts = useMemo(() => {
    let assigned = 0;
    for (const skill of librarySkills) {
      if (deployedSet.has(skill.name)) assigned += 1;
    }
    return {
      all: librarySkills.length,
      assigned,
      unassigned: librarySkills.length - assigned,
    };
  }, [librarySkills, deployedSet]);

  const filteredSkills = useMemo(() => {
    const q = search.trim().toLowerCase();
    return librarySkills.filter((skill) => {
      const isAssigned = deployedSet.has(skill.name);
      if (filterTab === "assigned" && !isAssigned) return false;
      if (filterTab === "unassigned" && isAssigned) return false;
      if (!q) return true;
      const desc = descriptions[skill.name] ?? "";
      return (
        skill.name.toLowerCase().includes(q) || desc.toLowerCase().includes(q)
      );
    });
  }, [librarySkills, deployedSet, filterTab, search, descriptions]);

  const handleToggleSkill = async (skillName: string, assign: boolean) => {
    if (!selectedAgent) return;
    setBusySkill(skillName);
    try {
      await api.devicesCreateSignedInstruction({
        deviceId: device.id,
        action: assign ? "link-local" : "remove",
        skillName,
        agentKey: selectedAgent.key,
      });
      if (isDirect) {
        const updatedPage = await api.devicesGetPage();
        onPageUpdated(updatedPage);
        toast.success(
          assign
            ? t("devices.directAssigned", {
                skill: skillName,
                agent: selectedAgent.displayName,
              })
            : t("devices.directUnassigned", {
                skill: skillName,
                agent: selectedAgent.displayName,
              })
        );
      } else {
        toast.success(
          t("devices.instructionQueued", { agent: selectedAgent.displayName })
        );
      }
    } catch (err) {
      toast.error(errorMessage(err));
    } finally {
      setBusySkill(null);
    }
  };

  if (!selectedAgent) {
    return (
      <div className="app-page" data-testid="remote-agent-overview">
        <div className="app-page-header flex flex-wrap items-center justify-between gap-3 pb-3">
          <div className="min-w-0 flex-1">
            <h1 className="app-page-title flex items-center gap-2.5">
              <Globe className="h-5 w-5 text-accent" />
              {t("globalWorkspace.title")}
              <span className="app-badge">{mergedAgents.length}</span>
            </h1>
            <div className="mt-1 flex flex-wrap items-center gap-2 text-[12px] text-muted">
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
              <span
                className={cn(
                  "inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[11px]",
                  device.online
                    ? "border-emerald-500/30 bg-emerald-500/10 text-emerald-600 dark:text-emerald-400"
                    : "border-border-subtle bg-surface text-muted"
                )}
              >
                {device.online ? t("devices.online") : t("devices.offline")}
              </span>
            </div>
          </div>

          <button
            type="button"
            className="app-button-secondary inline-flex items-center gap-2"
            onClick={() => void onRefresh()}
            disabled={loading}
            data-testid="remote-workspace-refresh"
          >
            {loading ? (
              <Loader2 className="h-4 w-4 animate-spin" />
            ) : (
              <RefreshCw className="h-4 w-4" />
            )}
            {t("devices.refresh")}
          </button>
        </div>

        {mergedAgents.length === 0 ? (
          <div className="app-panel flex flex-col items-center justify-center py-14 text-center">
            <Globe className="mb-3 h-8 w-8 text-faint" />
            <p className="text-[13px] font-medium text-secondary">
              {t("devices.noKnownAgents")}
            </p>
            <button
              type="button"
              onClick={() => navigate("/devices")}
              className="app-button-secondary mt-3"
            >
              {t("mySkills.remoteManageLink")}
            </button>
          </div>
        ) : (
          <div className="grid grid-cols-1 gap-2 sm:grid-cols-2 lg:grid-cols-3">
            {mergedAgents.map((agent) => (
              <button
                key={agent.key}
                type="button"
                data-testid={`remote-agent-card-${agent.key}`}
                onClick={() => navigate(`/global-workspace/${agent.key}`)}
                className="app-panel group flex items-center gap-3 p-3.5 text-left transition-all hover:border-border hover:bg-surface-hover"
              >
                <AgentIcon
                  agentKey={agent.key}
                  displayName={agent.displayName}
                  className="h-9 w-9 rounded-lg transition-colors group-hover:border-border"
                />
                <div className="min-w-0 flex-1">
                  <p className="truncate text-[13px] font-semibold text-secondary">
                    {agent.displayName}
                  </p>
                  <p className="text-[12px] text-muted">
                    {t("globalWorkspace.skillCount", {
                      count: agent.deployedSkills.length,
                    })}
                  </p>
                  {agent.rootPath && (
                    <p
                      className="truncate font-mono text-[11px] text-faint"
                      title={agent.rootPath}
                    >
                      {agent.rootPath}
                    </p>
                  )}
                </div>
                <ChevronRight className="h-4 w-4 shrink-0 text-faint transition-transform group-hover:translate-x-0.5" />
              </button>
            ))}
          </div>
        )}
      </div>
    );
  }

  return (
    <div className="app-page" data-testid={`remote-agent-workspace-${selectedAgent.key}`}>
      <div className="app-page-header flex flex-col gap-2.5 pb-3 pr-2">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="min-w-0 flex-[1_1_360px]">
            <h1 className="app-page-title flex items-center gap-2.5">
              <AgentIcon
                agentKey={selectedAgent.key}
                displayName={selectedAgent.displayName}
                className="h-7 w-7 rounded-lg"
              />
              {selectedAgent.displayName}
              <span className="app-badge" data-testid="remote-agent-deployed-count">
                {counts.assigned}
              </span>
            </h1>
            <div className="mt-1 flex flex-wrap items-center gap-2 text-[12px] text-muted">
              <span>{device.name}</span>
              {selectedAgent.rootPath && (
                <span className="truncate font-mono" title={selectedAgent.rootPath}>
                  · {selectedAgent.rootPath}
                </span>
              )}
              <span
                className={cn(
                  "inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[11px]",
                  transportBadgeClass
                )}
              >
                {isDirect && <ShieldCheck className="h-3 w-3" />}
                {t(`devices.transport.${transport}`)}
              </span>
              <span
                className={cn(
                  "inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[11px]",
                  device.online
                    ? "border-emerald-500/30 bg-emerald-500/10 text-emerald-600 dark:text-emerald-400"
                    : "border-border-subtle bg-surface text-muted"
                )}
              >
                {device.online ? t("devices.online") : t("devices.offline")}
              </span>
            </div>
          </div>

          <div className="flex min-w-0 flex-[2_1_460px] flex-wrap items-center justify-end gap-2">
            <div className="relative w-full min-w-[200px] max-w-[300px]">
              <Search className="absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-muted" />
              <input
                type="text"
                value={search}
                onChange={(e) => setSearch(e.target.value)}
                placeholder={t("devices.remoteSearchPlaceholder")}
                data-testid="remote-agent-search"
                className="app-input w-full pl-8 font-medium"
                autoCapitalize="none"
                autoCorrect="off"
                spellCheck={false}
              />
            </div>

            <div className="app-segmented app-toolbar-segmented shrink-0">
              <button
                type="button"
                onClick={() => void onRefresh()}
                disabled={loading}
                data-testid="remote-workspace-refresh"
                className="rounded-md p-2 text-muted transition-colors outline-none hover:text-tertiary disabled:opacity-50"
                title={t("devices.refresh")}
              >
                <RefreshCw className={cn("h-4 w-4", loading && "animate-spin")} />
              </button>
              <button
                type="button"
                onClick={() => setViewMode("grid")}
                aria-pressed={viewMode === "grid"}
                data-testid="remote-agent-view-grid"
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
                onClick={() => setViewMode("list")}
                aria-pressed={viewMode === "list"}
                data-testid="remote-agent-view-list"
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
        </div>

        {/* Filter pills */}
        <div className="flex flex-wrap items-center gap-1.5">
          {(
            [
              { key: "all", label: t("devices.filterAll"), count: counts.all },
              { key: "assigned", label: t("devices.assigned"), count: counts.assigned },
              { key: "unassigned", label: t("devices.unassigned"), count: counts.unassigned },
            ] as const
          ).map((tab) => (
            <button
              key={tab.key}
              type="button"
              data-testid={`remote-agent-filter-${tab.key}`}
              onClick={() => setFilterTab(tab.key)}
              className={cn(
                "inline-flex items-center gap-1.5 rounded-full px-2.5 py-0.5 text-[12px] font-medium transition-colors",
                filterTab === tab.key
                  ? "bg-accent text-white dark:bg-accent dark:text-white"
                  : "bg-surface-hover text-muted hover:text-secondary"
              )}
            >
              <span>{tab.label}</span>
              <span className="tabular-nums opacity-80">{tab.count}</span>
            </button>
          ))}
        </div>
      </div>

      {librarySkills.length === 0 ? (
        <div className="app-panel flex flex-col items-center justify-center py-14 text-center">
          <Globe className="mb-3 h-8 w-8 text-faint" />
          <p className="text-[13px] text-muted">{t("devices.libraryEmpty")}</p>
        </div>
      ) : filteredSkills.length === 0 ? (
        <div className="app-panel flex flex-col items-center justify-center py-12 text-center">
          <p className="text-[13px] text-muted">{t("mySkills.noMatch")}</p>
          <button
            type="button"
            onClick={() => {
              setSearch("");
              setFilterTab("all");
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
            const isAssigned = deployedSet.has(skill.name);
            const desc = descriptions[skill.name] ?? "";
            const isBusy = busySkill === skill.name;

            if (viewMode === "list") {
              return (
                <div
                  key={skill.id}
                  data-testid={`remote-agent-skill-row-${skill.name}`}
                  className="app-panel flex items-center justify-between gap-3 px-3.5 py-2.5 transition-colors hover:border-border hover:bg-surface-hover"
                >
                  <div className="flex min-w-0 flex-1 items-center gap-2.5">
                    <span
                      className={cn(
                        "h-2 w-2 shrink-0 rounded-full",
                        isAssigned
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
                    {!skill.enabled && (
                      <span className="shrink-0 rounded-full bg-surface-active px-2 py-0.5 text-[11px] font-medium text-muted">
                        {t("devices.libraryDisabled")}
                      </span>
                    )}
                  </div>
                  <div className="flex shrink-0 items-center gap-2.5">
                    <span
                      className={cn(
                        "rounded-full px-2 py-0.5 text-[11px] font-medium",
                        isAssigned
                          ? "bg-emerald-500/10 text-emerald-600 dark:text-emerald-400"
                          : "bg-surface-hover text-muted"
                      )}
                    >
                      {isAssigned ? t("devices.assigned") : t("devices.unassigned")}
                    </span>
                    <ToggleSwitch
                      checked={isAssigned}
                      loading={isBusy}
                      disabled={busySkill !== null && !isBusy}
                      title={skill.name}
                      onChange={() => void handleToggleSkill(skill.name, !isAssigned)}
                    />
                  </div>
                </div>
              );
            }

            return (
              <div
                key={skill.id}
                data-testid={`remote-agent-skill-card-${skill.name}`}
                className="app-panel flex h-full flex-col shadow-card transition-all hover:border-border hover:shadow-card-hover"
              >
                <div className="flex items-center gap-2.5 px-3.5 pt-3 pb-1.5">
                  <span
                    className={cn(
                      "h-2 w-2 shrink-0 rounded-full",
                      isAssigned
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
                  {!skill.enabled && (
                    <span className="shrink-0 rounded-full bg-surface-active px-2 py-0.5 text-[11px] font-medium text-muted">
                      {t("devices.libraryDisabled")}
                    </span>
                  )}
                </div>

                {desc && (
                  <p className="truncate px-3.5 pb-2 text-[12px] text-muted" title={desc}>
                    {desc}
                  </p>
                )}

                <div className="mt-auto flex items-center justify-between gap-2 border-t border-border-faint px-3.5 py-2.5">
                  <span
                    className={cn(
                      "rounded-full px-2 py-0.5 text-[11px] font-medium",
                      isAssigned
                        ? "bg-emerald-500/10 text-emerald-600 dark:text-emerald-400"
                        : "bg-surface-hover text-muted"
                    )}
                  >
                    {isAssigned ? t("devices.assigned") : t("devices.unassigned")}
                  </span>
                  <ToggleSwitch
                    checked={isAssigned}
                    loading={isBusy}
                    disabled={busySkill !== null && !isBusy}
                    title={skill.name}
                    onChange={() => void handleToggleSkill(skill.name, !isAssigned)}
                  />
                </div>
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}
