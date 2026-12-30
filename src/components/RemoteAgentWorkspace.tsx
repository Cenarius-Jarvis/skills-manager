import { useEffect, useMemo, useState } from "react";
import { useNavigate } from "react-router-dom";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import {
  Check,
  ChevronRight,
  FolderInput,
  Globe,
  Info,
  LayoutGrid,
  List,
  Loader2,
  Lock,
  Monitor,
  Plus,
  RefreshCw,
  Search,
  ShieldCheck,
  SlidersHorizontal,
  X,
} from "lucide-react";
import * as api from "../lib/tauri";
import type {
  DevicesPage,
  DeviceWithStatus,
  HermesBundledSkillInfo,
  RemotePresetInfo,
} from "../lib/tauri";
import {
  getRemoteAgentLabel,
  getRemoteTransportKind,
  isDirectConnectionEnabled,
  isHermesInstanceAgent,
  isHermesSharedAgent,
  mergeRemoteAgents,
  partitionRemoteAgents,
} from "../lib/remoteAgents";
import { getPresetIconOption } from "../lib/presetIcons";
import { getErrorMessage } from "../lib/error";
import {
  delayedExitClassName,
  useDelayedFilterExit,
} from "../hooks/useDelayedFilterExit";
import { cn } from "../utils";
import { AgentIcon } from "./AgentIcon";
import { RemoteHarnessManager } from "./RemoteHarnessManager";
import { ToggleSwitch } from "./ToggleSwitch";

type FilterTab = "all" | "assigned" | "unassigned";
type SkillTrack = "my" | "bundled";
type BundledStatusFilter = "all" | "enabled" | "disabled";

interface RemoteMySkillItem {
  id: string;
  name: string;
  enabled: boolean;
  inLibrary: boolean;
  assigned: boolean;
}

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
  const [filterTab, setFilterTab] = useState<FilterTab>("assigned");
  const [activeTrack, setActiveTrack] = useState<SkillTrack>("my");
  const [bundledSearch, setBundledSearch] = useState("");
  const [bundledStatusFilter, setBundledStatusFilter] =
    useState<BundledStatusFilter>("all");
  const [bundledCategory, setBundledCategory] = useState<string>("all");
  const [busySkill, setBusySkill] = useState<string | null>(null);
  const [adoptingSkill, setAdoptingSkill] = useState<string | null>(null);
  const [busyBundledSkill, setBusyBundledSkill] = useState<string | null>(null);
  const [busyPresetId, setBusyPresetId] = useState<string | null>(null);
  const [harnessModalOpen, setHarnessModalOpen] = useState(false);

  const mySkillExit = useDelayedFilterExit(
    filterTab !== "all",
    `${device.id}:${agentKey ?? ""}:${activeTrack}:${filterTab}`
  );
  const bundledSkillExit = useDelayedFilterExit(
    bundledStatusFilter !== "all",
    `${device.id}:${agentKey ?? ""}:${activeTrack}:${bundledStatusFilter}:${bundledCategory}`
  );

  useEffect(() => {
    setActiveTrack("my");
    setSearch("");
    setFilterTab("assigned");
    setBundledSearch("");
    setBundledStatusFilter("all");
    setBundledCategory("all");
  }, [agentKey, device.id]);

  useEffect(() => {
    if (!harnessModalOpen) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        setHarnessModalOpen(false);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [harnessModalOpen]);

  const mergedAgents = useMemo(() => mergeRemoteAgents(device), [device]);
  const { harnessAgents, projectAgents } = useMemo(
    () => partitionRemoteAgents(mergedAgents),
    [mergedAgents]
  );
  const remotePresets = useMemo(
    () =>
      [...(device.presets ?? [])].sort(
        (a, b) => a.sort_order - b.sort_order || a.name.localeCompare(b.name)
      ),
    [device.presets]
  );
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

  const isSelectedHermesInstance = selectedAgent
    ? isHermesInstanceAgent(selectedAgent)
    : false;
  const hermesSharedSkillSet = useMemo(() => {
    if (!isSelectedHermesInstance) return new Set<string>();
    const sharedAgent = mergedAgents.find((a) => isHermesSharedAgent(a));
    return new Set(sharedAgent?.deployedSkills ?? []);
  }, [isSelectedHermesInstance, mergedAgents]);

  const librarySkills = useMemo(() => device.library?.skills ?? [], [device.library]);
  const descriptions = useMemo(
    () => device.skill_descriptions ?? {},
    [device.skill_descriptions]
  );

  const mySkillItems = useMemo<RemoteMySkillItem[]>(() => {
    const libraryNameSet = new Set(librarySkills.map((s) => s.name));
    const items: RemoteMySkillItem[] = [];
    for (const skill of librarySkills) {
      const assigned = deployedSet.has(skill.name);
      // Hermes sub-agents (default + profiles) hide skills that are already
      // enabled in global Hermes shared-skills unless this sub-agent itself
      // also has a duplicate deployment on disk.
      if (isSelectedHermesInstance && hermesSharedSkillSet.has(skill.name) && !assigned) {
        continue;
      }
      items.push({
        id: skill.id,
        name: skill.name,
        enabled: skill.enabled,
        inLibrary: true,
        assigned,
      });
    }
    for (const skillName of selectedAgent?.deployedSkills ?? []) {
      if (!libraryNameSet.has(skillName)) {
        items.push({
          id: `local:${skillName}`,
          name: skillName,
          enabled: true,
          inLibrary: false,
          assigned: true,
        });
      }
    }
    items.sort((a, b) => a.name.localeCompare(b.name));
    return items;
  }, [
    librarySkills,
    deployedSet,
    selectedAgent,
    isSelectedHermesInstance,
    hermesSharedSkillSet,
  ]);

  const counts = useMemo(() => {
    let assigned = 0;
    for (const item of mySkillItems) {
      if (item.assigned) assigned += 1;
    }
    return {
      all: mySkillItems.length,
      assigned,
      unassigned: mySkillItems.length - assigned,
    };
  }, [mySkillItems]);

  const filteredSkills = useMemo(() => {
    const q = search.trim().toLowerCase();
    return mySkillItems.filter((skill) => {
      const matchesFilter =
        filterTab === "all" ||
        (filterTab === "assigned" && skill.assigned) ||
        (filterTab === "unassigned" && !skill.assigned);
      if (!matchesFilter && !mySkillExit.isHeldVisible(skill.name)) return false;
      if (!q) return true;
      const desc = descriptions[skill.name] ?? "";
      return (
        skill.name.toLowerCase().includes(q) || desc.toLowerCase().includes(q)
      );
    });
  }, [mySkillItems, filterTab, search, descriptions, mySkillExit]);

  const bundledSkills = useMemo(() => {
    if (!selectedAgent || !isHermesInstanceAgent(selectedAgent)) return [];
    return device.hermes_bundled?.[selectedAgent.key] ?? [];
  }, [device.hermes_bundled, selectedAgent]);

  const hasBundledTrack = bundledSkills.length > 0;
  const effectiveTrack: SkillTrack = hasBundledTrack ? activeTrack : "my";

  const bundledCategories = useMemo(() => {
    const cats = new Set<string>();
    for (const skill of bundledSkills) {
      if (skill.category.trim()) cats.add(skill.category.trim());
    }
    return Array.from(cats).sort((a, b) => a.localeCompare(b));
  }, [bundledSkills]);

  const bundledCounts = useMemo(() => {
    let enabled = 0;
    for (const skill of bundledSkills) {
      if (skill.enabled) enabled += 1;
    }
    return {
      all: bundledSkills.length,
      enabled,
      disabled: bundledSkills.length - enabled,
    };
  }, [bundledSkills]);

  const filteredBundledSkills = useMemo(() => {
    const q = bundledSearch.trim().toLowerCase();
    return bundledSkills.filter((skill) => {
      const matchesStatus =
        bundledStatusFilter === "all" ||
        (bundledStatusFilter === "enabled" && skill.enabled) ||
        (bundledStatusFilter === "disabled" && !skill.enabled);
      if (!matchesStatus && !bundledSkillExit.isHeldVisible(skill.name)) {
        return false;
      }
      if (bundledCategory !== "all" && skill.category.trim() !== bundledCategory) {
        return false;
      }
      if (!q) return true;
      return (
        skill.name.toLowerCase().includes(q) ||
        skill.category.toLowerCase().includes(q) ||
        (skill.description ?? "").toLowerCase().includes(q)
      );
    });
  }, [
    bundledSkills,
    bundledStatusFilter,
    bundledCategory,
    bundledSearch,
    bundledSkillExit,
  ]);

  const handleToggleSkill = async (skillName: string, assign: boolean) => {
    if (!selectedAgent) return;
    const label = getRemoteAgentLabel(selectedAgent);
    setBusySkill(skillName);
    try {
      await api.devicesCreateSignedInstruction({
        deviceId: device.id,
        action: assign ? "link-local" : "remove",
        skillName,
        agentKey: selectedAgent.key,
      });
      if (isDirect) {
        const willLeaveFilter =
          (filterTab === "assigned" && !assign) ||
          (filterTab === "unassigned" && assign);
        mySkillExit.markToggled(skillName, willLeaveFilter);
        const updatedPage = await api.devicesGetPage();
        onPageUpdated(updatedPage);
        toast.success(
          assign
            ? t("devices.directAssigned", {
                skill: skillName,
                agent: label,
              })
            : t("devices.directUnassigned", {
                skill: skillName,
                agent: label,
              })
        );
      } else {
        toast.success(
          t("devices.instructionQueued", { agent: label })
        );
      }
    } catch (err) {
      toast.error(errorMessage(err));
    } finally {
      setBusySkill(null);
    }
  };

  const handleAdoptLocalSkill = async (skillName: string) => {
    if (!selectedAgent || !isDirect) return;
    setAdoptingSkill(skillName);
    try {
      const result = await api.devicesRemoteAdoptAction(device.id, {
        op: "adopt_agent_skill",
        agent_key: selectedAgent.key,
        skill_name: skillName,
      });
      onPageUpdated(result.page);
      toast.success(
        t("devices.adopt.adoptedSingle", {
          skill: skillName,
        })
      );
    } catch (err) {
      toast.error(getErrorMessage(err, t("common.error")));
    } finally {
      setAdoptingSkill(null);
    }
  };

  const handleToggleBundledSkill = async (skill: HermesBundledSkillInfo) => {
    if (!selectedAgent || !isDirect || skill.essential) return;
    const label = getRemoteAgentLabel(selectedAgent);
    const nextEnabled = !skill.enabled;
    setBusyBundledSkill(skill.name);
    try {
      await api.devicesToggleHermesBundledSkill(
        device.id,
        selectedAgent.key,
        skill.name,
        nextEnabled
      );
      const willLeaveFilter =
        (bundledStatusFilter === "enabled" && !nextEnabled) ||
        (bundledStatusFilter === "disabled" && nextEnabled);
      bundledSkillExit.markToggled(skill.name, willLeaveFilter);
      const updatedPage = await api.devicesGetPage();
      onPageUpdated(updatedPage);
      toast.success(
        nextEnabled
          ? t("devices.bundledSkills.enabledToast", {
              skill: skill.name,
              agent: label,
            })
          : t("devices.bundledSkills.disabledToast", {
              skill: skill.name,
              agent: label,
            })
      );
    } catch (err) {
      toast.error(getErrorMessage(err, t("common.error")));
    } finally {
      setBusyBundledSkill(null);
    }
  };

  const handleQuickPresetAction = async (
    preset: RemotePresetInfo,
    kind: "deploy" | "undeploy"
  ) => {
    if (!selectedAgent || !isDirect) return;
    setBusyPresetId(preset.id);
    try {
      const res = await api.devicesRemotePresetAction(device.id, {
        op: kind === "deploy" ? "deploy_to_agents" : "undeploy_from_agents",
        preset_id: preset.id,
        agent_keys: [selectedAgent.key],
      });
      onPageUpdated(res.page);
      toast.success(
        t(
          kind === "deploy"
            ? "remotePreset.deploySummary"
            : "remotePreset.undeploySummary",
          {
            agents: 1,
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
    } catch (err) {
      toast.error(getErrorMessage(err, t("common.error")));
    } finally {
      setBusyPresetId(null);
    }
  };

  if (!selectedAgent) {
    return (
      <div className="app-page" data-testid="remote-agent-overview">
        <div className="app-page-header flex flex-col gap-2.5 pb-3">
          <div className="flex flex-wrap items-center justify-between gap-3">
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

            <div className="flex flex-wrap items-center gap-2">
              {isDirect && (
                <button
                  type="button"
                  className="app-button-secondary inline-flex items-center gap-1.5"
                  onClick={() => setHarnessModalOpen(true)}
                  data-testid="remote-manage-harnesses-btn"
                >
                  <SlidersHorizontal className="h-4 w-4" />
                  {t("devices.harnessManager.button")}
                </button>
              )}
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
          </div>

          {remotePresets.length > 0 && isDirect && (
            <div
              className="flex min-w-0 flex-wrap items-center gap-1.5"
              data-testid="remote-overview-preset-bar"
            >
              <span className="shrink-0 text-[12px] text-muted">
                {t("sidebar.presets")}
              </span>
              {remotePresets.map((preset) => {
                const presetIcon = getPresetIconOption(preset);
                const Icon = presetIcon.icon;
                return (
                  <button
                    key={preset.id}
                    type="button"
                    data-testid={`remote-overview-preset-${preset.id}`}
                    onClick={() => navigate(`/preset/${preset.id}`)}
                    title={preset.description || preset.name}
                    className="inline-flex shrink-0 items-center gap-1.5 rounded-full border border-border-subtle bg-surface px-2.5 py-0.5 text-[12px] font-medium text-secondary transition-colors hover:border-border hover:bg-surface-hover"
                  >
                    <Icon className={cn("h-3 w-3", presetIcon.colorClass)} />
                    <span className="max-w-[140px] truncate">{preset.name}</span>
                    <span className="text-[11px] text-muted tabular-nums">
                      {preset.skill_names.length}
                    </span>
                  </button>
                );
              })}
            </div>
          )}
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
          <div className="space-y-5 pb-6">
            {harnessAgents.length > 0 && (
              <section data-testid="remote-overview-harness-section">
                <h2 className="mb-2 text-[12px] font-semibold uppercase tracking-wide text-muted">
                  {t("sidebar.globalWorkspace")}
                </h2>
                <div className="grid grid-cols-1 gap-2 sm:grid-cols-2 lg:grid-cols-3">
                  {harnessAgents.map((agent) => {
                    const label = getRemoteAgentLabel(agent);
                    const shared = isHermesSharedAgent(agent);
                    return (
                      <button
                        key={agent.key}
                        type="button"
                        data-testid={`remote-agent-card-${agent.key}`}
                        onClick={() => navigate(`/global-workspace/${agent.key}`)}
                        title={agent.displayName}
                        className="app-panel group flex items-center gap-3 p-3.5 text-left transition-all hover:border-border hover:bg-surface-hover"
                      >
                        <AgentIcon
                          agentKey={agent.key}
                          displayName={label}
                          className="h-9 w-9 rounded-lg transition-colors group-hover:border-border"
                        />
                        <div className="min-w-0 flex-1">
                          <div className="flex items-center gap-1.5">
                            <p className="truncate text-[13px] font-semibold text-secondary">
                              {label}
                            </p>
                            {shared && (
                              <span className="shrink-0 rounded-full bg-sky-500/10 px-2 py-0.5 text-[11px] font-medium text-sky-700 dark:text-sky-300">
                                {t("devices.hermesSharedTag")}
                              </span>
                            )}
                          </div>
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
                    );
                  })}
                </div>
              </section>
            )}

            {projectAgents.length > 0 && (
              <section data-testid="remote-overview-hermes-section">
                <h2 className="mb-2 text-[12px] font-semibold uppercase tracking-wide text-muted">
                  {t("sidebar.projects")}
                </h2>
                <div className="grid grid-cols-1 gap-2 sm:grid-cols-2 lg:grid-cols-3">
                  {projectAgents.map((agent) => {
                    const label = getRemoteAgentLabel(agent);
                    const isDefault = agent.key === "hermes";
                    return (
                      <button
                        key={agent.key}
                        type="button"
                        data-testid={`remote-agent-card-${agent.key}`}
                        onClick={() => navigate(`/global-workspace/${agent.key}`)}
                        title={agent.displayName}
                        className="app-panel group flex items-center gap-3 p-3.5 text-left transition-all hover:border-border hover:bg-surface-hover"
                      >
                        <AgentIcon
                          agentKey={agent.key}
                          displayName={label}
                          className="h-9 w-9 rounded-lg transition-colors group-hover:border-border"
                        />
                        <div className="min-w-0 flex-1">
                          <div className="flex items-center gap-1.5">
                            <p className="truncate text-[13px] font-semibold text-secondary">
                              {label}
                            </p>
                            {isDefault && (
                              <span className="shrink-0 rounded-full bg-emerald-500/10 px-2 py-0.5 text-[11px] font-medium text-emerald-600 dark:text-emerald-400">
                                {t("devices.hermesDefaultTag")}
                              </span>
                            )}
                          </div>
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
                    );
                  })}
                </div>
              </section>
            )}
          </div>
        )}

        {harnessModalOpen && (
          <div
            className="fixed inset-0 z-50 flex items-center justify-center"
            data-testid="remote-harness-modal"
          >
            <div
              className="absolute inset-0 bg-black/70 backdrop-blur-sm"
              onClick={() => setHarnessModalOpen(false)}
            />
            <div className="relative flex max-h-[calc(85vh/var(--app-scale))] w-full max-w-[680px] flex-col rounded-xl border border-border bg-surface p-5 shadow-2xl">
              <div className="mb-1 flex items-center justify-between gap-2">
                <div className="min-w-0 flex-1">
                  <h2 className="truncate text-[14px] font-semibold text-primary">
                    {t("devices.harnessManager.title", { device: device.name })}
                  </h2>
                  <p className="mt-0.5 text-[12px] text-muted">
                    {t("devices.harnessManager.subtitle")}
                  </p>
                </div>
                <div className="flex shrink-0 items-center gap-1.5">
                  <button
                    type="button"
                    onClick={() => void onRefresh()}
                    disabled={loading}
                    data-testid="remote-harness-modal-refresh"
                    className="app-button-secondary inline-flex items-center gap-1.5"
                  >
                    {loading ? (
                      <Loader2 className="h-3.5 w-3.5 animate-spin" />
                    ) : (
                      <RefreshCw className="h-3.5 w-3.5" />
                    )}
                    {t("devices.refresh")}
                  </button>
                  <button
                    type="button"
                    onClick={() => setHarnessModalOpen(false)}
                    data-testid="remote-harness-modal-close"
                    className="rounded-md p-1.5 text-muted transition-colors hover:text-secondary"
                    title={t("devices.closeModal")}
                  >
                    <X className="h-4 w-4" />
                  </button>
                </div>
              </div>

              <div className="mt-3 min-h-0 flex-1 overflow-y-auto pr-1">
                <RemoteHarnessManager
                  device={device}
                  onPageUpdated={onPageUpdated}
                  gridClassName="grid grid-cols-1 gap-2 sm:grid-cols-2"
                />
              </div>
            </div>
          </div>
        )}
      </div>
    );
  }

  const selectedAgentLabel = getRemoteAgentLabel(selectedAgent);
  const activeSearchValue = effectiveTrack === "bundled" ? bundledSearch : search;
  const setActiveSearchValue =
    effectiveTrack === "bundled" ? setBundledSearch : setSearch;

  return (
    <div className="app-page" data-testid={`remote-agent-workspace-${selectedAgent.key}`}>
      <div className="app-page-header flex flex-col gap-2.5 pb-3 pr-2">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="min-w-0 flex-[1_1_360px]">
            <h1 className="app-page-title flex items-center gap-2.5">
              <AgentIcon
                agentKey={selectedAgent.key}
                displayName={selectedAgentLabel}
                className="h-7 w-7 rounded-lg"
              />
              {selectedAgentLabel}
              <span className="app-badge" data-testid="remote-agent-deployed-count">
                {counts.assigned}
              </span>
              {isHermesSharedAgent(selectedAgent) && (
                <span className="shrink-0 rounded-full bg-sky-500/10 px-2 py-0.5 text-[11px] font-medium text-sky-700 dark:text-sky-300">
                  {t("devices.hermesSharedTag")}
                </span>
              )}
              {selectedAgent.key === "hermes" && (
                <span className="shrink-0 rounded-full bg-emerald-500/10 px-2 py-0.5 text-[11px] font-medium text-emerald-600 dark:text-emerald-400">
                  {t("devices.hermesDefaultTag")}
                </span>
              )}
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
                value={activeSearchValue}
                onChange={(e) => setActiveSearchValue(e.target.value)}
                placeholder={
                  effectiveTrack === "bundled"
                    ? t("devices.bundledSkills.searchPlaceholder")
                    : t("devices.remoteSearchPlaceholder")
                }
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

        {/* Dual-track switcher for Hermes instances with bundled skills */}
        {hasBundledTrack && (
          <div className="flex items-center" data-testid="remote-hermes-track-switcher">
            <div className="app-segmented app-toolbar-segmented">
              <button
                type="button"
                data-testid="remote-track-my"
                onClick={() => setActiveTrack("my")}
                className={cn(
                  "app-segmented-button inline-flex items-center gap-1.5",
                  effectiveTrack === "my" && "app-segmented-button-active"
                )}
              >
                <span>{t("devices.bundledSkills.tabMySkills")}</span>
                <span className="rounded-full bg-surface-hover px-1.5 py-px text-[11px] font-semibold tabular-nums text-muted">
                  {counts.assigned}
                </span>
              </button>
              <button
                type="button"
                data-testid="remote-track-bundled"
                onClick={() => setActiveTrack("bundled")}
                className={cn(
                  "app-segmented-button inline-flex items-center gap-1.5",
                  effectiveTrack === "bundled" && "app-segmented-button-active"
                )}
              >
                <span>{t("devices.bundledSkills.tabBundled")}</span>
                <span className="rounded-full bg-surface-hover px-1.5 py-px text-[11px] font-semibold tabular-nums text-muted">
                  {bundledCounts.enabled}/{bundledCounts.all}
                </span>
              </button>
            </div>
          </div>
        )}

        {effectiveTrack === "my" ? (
          <>
            {/* Preset quick-apply / undeploy pills */}
            {remotePresets.length > 0 && isDirect && (
              <div
                className="flex min-w-0 flex-wrap items-center gap-1.5"
                data-testid="remote-agent-preset-bar"
              >
                <span className="shrink-0 text-[12px] text-muted">
                  {t("sidebar.presets")}
                </span>
                <div className="flex min-w-0 flex-1 flex-wrap items-center gap-1.5">
                  {remotePresets.map((preset) => {
                    const presetIcon = getPresetIconOption(preset);
                    const Icon = presetIcon.icon;
                    const totalInPreset = preset.skill_names.length;
                    const deployedOfPreset = preset.skill_names.filter((name) =>
                      deployedSet.has(name)
                    ).length;
                    const isActive =
                      totalInPreset > 0 && deployedOfPreset === totalInPreset;
                    const isPartial =
                      deployedOfPreset > 0 && deployedOfPreset < totalInPreset;
                    const isBusy = busyPresetId === preset.id;

                    return (
                      <div
                        key={preset.id}
                        className="inline-flex shrink-0 items-center gap-0.5"
                      >
                        <button
                          type="button"
                          data-testid={`remote-agent-preset-apply-${preset.id}`}
                          disabled={busyPresetId !== null || totalInPreset === 0}
                          onClick={() => void handleQuickPresetAction(preset, "deploy")}
                          title={t("remotePreset.quickApplyHint", {
                            agent: selectedAgentLabel,
                          })}
                          className={cn(
                            "inline-flex shrink-0 items-center gap-1 rounded-full border px-2.5 py-0.5 text-[12px] font-medium transition-colors disabled:opacity-50",
                            isActive
                              ? `${presetIcon.activeClass} ${presetIcon.colorClass}`
                              : isPartial
                                ? "border-amber-400/50 bg-amber-500/8 text-amber-600 hover:bg-amber-500/12 dark:text-amber-400"
                                : "border-border-subtle text-faint hover:border-border hover:text-muted"
                          )}
                        >
                          {isBusy ? (
                            <Loader2 className="h-3 w-3 animate-spin" />
                          ) : (
                            <Icon className="h-3 w-3" />
                          )}
                          <span className="max-w-[140px] truncate">{preset.name}</span>
                          {isActive ? (
                            <Check className="h-3 w-3 shrink-0" />
                          ) : (
                            <span className="rounded-full bg-surface-hover px-1.5 py-px text-[11px] font-semibold tabular-nums">
                              {deployedOfPreset}/{totalInPreset}
                            </span>
                          )}
                        </button>
                        {deployedOfPreset > 0 && (
                          <button
                            type="button"
                            data-testid={`remote-agent-preset-undeploy-${preset.id}`}
                            disabled={busyPresetId !== null}
                            onClick={() =>
                              void handleQuickPresetAction(preset, "undeploy")
                            }
                            title={t("remotePreset.quickUndeployHint", {
                              agent: selectedAgentLabel,
                            })}
                            className="rounded-full p-0.5 text-faint transition-colors hover:bg-red-500/10 hover:text-red-500 disabled:opacity-50"
                          >
                            <X className="h-3 w-3" />
                          </button>
                        )}
                      </div>
                    );
                  })}
                </div>
              </div>
            )}

            {/* Filter pills */}
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex flex-wrap items-center gap-1.5">
                {(
                  [
                    { key: "assigned", label: t("devices.assigned"), count: counts.assigned },
                    { key: "unassigned", label: t("devices.unassigned"), count: counts.unassigned },
                    { key: "all", label: t("devices.filterAll"), count: counts.all },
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
              {counts.unassigned > 0 && filterTab === "assigned" && (
                <button
                  type="button"
                  data-testid="remote-agent-add-from-library"
                  onClick={() => setFilterTab("unassigned")}
                  className="app-button-secondary inline-flex items-center gap-1 text-[12px]"
                >
                  <Plus className="h-3.5 w-3.5" />
                  {t("globalWorkspace.addSkill")}
                </button>
              )}
            </div>
          </>
        ) : (
          <div className="space-y-2">
            {/* Bundled skills info banner */}
            <div
              className="app-panel flex items-start gap-2 border-sky-500/25 bg-sky-500/5 px-3.5 py-2.5 text-[12px] text-sky-700 dark:text-sky-300"
              data-testid="remote-bundled-banner"
            >
              <Info className="mt-0.5 h-3.5 w-3.5 shrink-0" />
              <span>{t("devices.bundledSkills.banner")}</span>
            </div>

            {!isDirect && (
              <div className="app-panel border-amber-500/30 bg-amber-500/5 px-3.5 py-2 text-[12px] text-amber-700 dark:text-amber-300">
                {t("devices.bundledSkills.directRequired")}
              </div>
            )}

            {/* Status & category filters */}
            <div className="flex flex-wrap items-center gap-2">
              <div className="flex flex-wrap items-center gap-1.5">
                {(
                  [
                    {
                      key: "all",
                      label: t("devices.bundledSkills.statusAll"),
                      count: bundledCounts.all,
                    },
                    {
                      key: "enabled",
                      label: t("devices.bundledSkills.statusEnabled"),
                      count: bundledCounts.enabled,
                    },
                    {
                      key: "disabled",
                      label: t("devices.bundledSkills.statusDisabled"),
                      count: bundledCounts.disabled,
                    },
                  ] as const
                ).map((tab) => (
                  <button
                    key={tab.key}
                    type="button"
                    data-testid={`remote-bundled-status-${tab.key}`}
                    onClick={() => setBundledStatusFilter(tab.key)}
                    className={cn(
                      "inline-flex items-center gap-1.5 rounded-full px-2.5 py-0.5 text-[12px] font-medium transition-colors",
                      bundledStatusFilter === tab.key
                        ? "bg-accent text-white dark:bg-accent dark:text-white"
                        : "bg-surface-hover text-muted hover:text-secondary"
                    )}
                  >
                    <span>{tab.label}</span>
                    <span className="tabular-nums opacity-80">{tab.count}</span>
                  </button>
                ))}
              </div>

              {bundledCategories.length > 0 && (
                <div className="flex flex-wrap items-center gap-1.5 border-l border-border-subtle pl-2">
                  <button
                    type="button"
                    data-testid="remote-bundled-category-all"
                    onClick={() => setBundledCategory("all")}
                    className={cn(
                      "rounded-full px-2.5 py-0.5 text-[11px] font-medium transition-colors",
                      bundledCategory === "all"
                        ? "bg-surface-active text-primary"
                        : "bg-surface-hover text-muted hover:text-secondary"
                    )}
                  >
                    {t("devices.bundledSkills.allCategories")}
                  </button>
                  {bundledCategories.map((cat) => (
                    <button
                      key={cat}
                      type="button"
                      data-testid={`remote-bundled-category-${cat}`}
                      onClick={() => setBundledCategory(cat)}
                      className={cn(
                        "rounded-full px-2.5 py-0.5 text-[11px] font-medium transition-colors",
                        bundledCategory === cat
                          ? "bg-surface-active text-primary"
                          : "bg-surface-hover text-muted hover:text-secondary"
                      )}
                    >
                      {cat}
                    </button>
                  ))}
                </div>
              )}
            </div>
          </div>
        )}
      </div>

      {effectiveTrack === "bundled" ? (
        filteredBundledSkills.length === 0 ? (
          <div className="app-panel flex flex-col items-center justify-center py-12 text-center">
            <p className="text-[13px] text-muted">
              {t("devices.bundledSkills.emptyMatch")}
            </p>
            <button
              type="button"
              onClick={() => {
                setBundledSearch("");
                setBundledStatusFilter("all");
                setBundledCategory("all");
              }}
              className="app-button-secondary mt-3"
            >
              {t("mySkills.clearFilters")}
            </button>
          </div>
        ) : (
          <div
            data-testid="remote-bundled-list"
            className={cn(
              "pb-8",
              viewMode === "grid"
                ? "grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3"
                : "flex flex-col gap-1.5"
            )}
          >
            {filteredBundledSkills.map((skill) => {
              const isBusy = busyBundledSkill === skill.name;
              const exitPhase = bundledSkillExit.getPhase(skill.name);
              const toggleDisabled =
                !isDirect ||
                skill.essential ||
                (busyBundledSkill !== null && !isBusy);
              const switchTitle = skill.essential
                ? t("devices.bundledSkills.essentialHint")
                : skill.name;

              if (viewMode === "list") {
                return (
                  <div
                    key={skill.name}
                    data-testid={`remote-bundled-row-${skill.name}`}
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
                          skill.enabled
                            ? "bg-accent-light shadow-[0_0_0_3px_var(--color-accent-bg)]"
                            : "bg-surface-active"
                        )}
                      />
                      <span className="truncate text-[14px] font-semibold text-primary">
                        {skill.name}
                      </span>
                      {skill.category && (
                        <span className="shrink-0 rounded-full bg-surface-hover px-2 py-0.5 text-[11px] font-medium text-muted">
                          {skill.category}
                        </span>
                      )}
                      {skill.essential && (
                        <span
                          className="inline-flex shrink-0 items-center gap-1 rounded-full bg-amber-500/10 px-2 py-0.5 text-[11px] font-medium text-amber-700 dark:text-amber-300"
                          title={t("devices.bundledSkills.essentialHint")}
                        >
                          <Lock className="h-2.5 w-2.5" />
                          {t("devices.bundledSkills.essential")}
                        </span>
                      )}
                      {skill.description && (
                        <span
                          className="min-w-0 flex-1 truncate text-[12px] text-muted"
                          title={skill.description}
                        >
                          {skill.description}
                        </span>
                      )}
                    </div>
                    <div className="flex shrink-0 items-center gap-2.5">
                      <span
                        className={cn(
                          "rounded-full px-2 py-0.5 text-[11px] font-medium",
                          skill.enabled
                            ? "bg-emerald-500/10 text-emerald-600 dark:text-emerald-400"
                            : "bg-surface-hover text-muted"
                        )}
                      >
                        {skill.enabled
                          ? t("devices.bundledSkills.enabled")
                          : t("devices.bundledSkills.disabled")}
                      </span>
                      <ToggleSwitch
                        checked={skill.enabled}
                        loading={isBusy}
                        disabled={toggleDisabled}
                        title={switchTitle}
                        onChange={() => void handleToggleBundledSkill(skill)}
                      />
                    </div>
                  </div>
                );
              }

              return (
                <div
                  key={skill.name}
                  data-testid={`remote-bundled-card-${skill.name}`}
                  data-exit-phase={exitPhase ?? undefined}
                  className={cn(
                    "app-panel flex h-full flex-col shadow-card transition-all hover:border-border hover:shadow-card-hover",
                    delayedExitClassName(exitPhase)
                  )}
                >
                  <div className="flex items-center gap-2 px-3.5 pt-3 pb-1.5">
                    <span
                      className={cn(
                        "h-2 w-2 shrink-0 rounded-full",
                        skill.enabled
                          ? "bg-accent-light shadow-[0_0_0_3px_var(--color-accent-bg)]"
                          : "bg-surface-active"
                      )}
                    />
                    <h3
                      className="min-w-0 flex-1 truncate text-[14px] font-semibold text-primary"
                      title={skill.name}
                    >
                      {skill.name}
                    </h3>
                    {skill.category && (
                      <span className="shrink-0 rounded-full bg-surface-hover px-2 py-0.5 text-[11px] font-medium text-muted">
                        {skill.category}
                      </span>
                    )}
                  </div>

                  <p
                    className="truncate px-3.5 pb-2 text-[12px] text-muted"
                    title={skill.description ?? ""}
                  >
                    {skill.description || "—"}
                  </p>

                  <div className="mt-auto flex items-center justify-between gap-2 border-t border-border-faint px-3.5 py-2.5">
                    <div className="flex items-center gap-1.5">
                      <span
                        className={cn(
                          "rounded-full px-2 py-0.5 text-[11px] font-medium",
                          skill.enabled
                            ? "bg-emerald-500/10 text-emerald-600 dark:text-emerald-400"
                            : "bg-surface-hover text-muted"
                        )}
                      >
                        {skill.enabled
                          ? t("devices.bundledSkills.enabled")
                          : t("devices.bundledSkills.disabled")}
                      </span>
                      {skill.essential && (
                        <span
                          className="inline-flex items-center gap-1 rounded-full bg-amber-500/10 px-2 py-0.5 text-[11px] font-medium text-amber-700 dark:text-amber-300"
                          title={t("devices.bundledSkills.essentialHint")}
                        >
                          <Lock className="h-2.5 w-2.5" />
                          {t("devices.bundledSkills.essential")}
                        </span>
                      )}
                    </div>
                    <ToggleSwitch
                      checked={skill.enabled}
                      loading={isBusy}
                      disabled={toggleDisabled}
                      title={switchTitle}
                      onChange={() => void handleToggleBundledSkill(skill)}
                    />
                  </div>
                </div>
              );
            })}
          </div>
        )
      ) : mySkillItems.length === 0 ? (
        <div className="app-panel flex flex-col items-center justify-center py-14 text-center">
          <Globe className="mb-3 h-8 w-8 text-faint" />
          <p className="text-[13px] text-muted">{t("devices.libraryEmpty")}</p>
        </div>
      ) : filteredSkills.length === 0 ? (
        <div className="app-panel flex flex-col items-center justify-center py-12 text-center">
          <p className="text-[13px] text-muted">
            {filterTab === "assigned" && !search.trim()
              ? t("globalWorkspace.localSkills.empty")
              : t("mySkills.noMatch")}
          </p>
          <div className="mt-3 flex flex-wrap items-center justify-center gap-2">
            {filterTab === "assigned" && !search.trim() && counts.unassigned > 0 ? (
              <button
                type="button"
                data-testid="remote-agent-empty-add"
                onClick={() => setFilterTab("unassigned")}
                className="app-button-primary inline-flex items-center gap-1.5"
              >
                <Plus className="h-3.5 w-3.5" />
                {t("globalWorkspace.addSkill")}
              </button>
            ) : (
              <button
                type="button"
                onClick={() => {
                  setSearch("");
                  setFilterTab("all");
                }}
                className="app-button-secondary"
              >
                {t("mySkills.clearFilters")}
              </button>
            )}
          </div>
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
            const isAssigned = skill.assigned;
            const desc = descriptions[skill.name] ?? "";
            const isBusy = busySkill === skill.name;
            const isAdopting = adoptingSkill === skill.name;
            const isLocalOnly = !skill.inLibrary;
            const exitPhase = mySkillExit.getPhase(skill.name);

            if (viewMode === "list") {
              return (
                <div
                  key={skill.id}
                  data-testid={`remote-agent-skill-row-${skill.name}`}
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
                    {isLocalOnly && (
                      <span className="shrink-0 rounded-full bg-amber-500/10 px-2 py-0.5 text-[11px] font-medium text-amber-700 dark:text-amber-300">
                        {t("devices.localOnlySkill")}
                      </span>
                    )}
                    {!skill.enabled && (
                      <span className="shrink-0 rounded-full bg-surface-active px-2 py-0.5 text-[11px] font-medium text-muted">
                        {t("devices.libraryDisabled")}
                      </span>
                    )}
                  </div>
                  <div className="flex shrink-0 items-center gap-2.5">
                    {isLocalOnly && isDirect ? (
                      <button
                        type="button"
                        data-testid={`remote-agent-adopt-btn-${skill.name}`}
                        disabled={adoptingSkill !== null}
                        onClick={() => void handleAdoptLocalSkill(skill.name)}
                        title={t("devices.adopt.adoptHint")}
                        className="app-button-primary inline-flex items-center gap-1.5 text-[12px]"
                      >
                        {isAdopting ? (
                          <Loader2 className="h-3.5 w-3.5 animate-spin" />
                        ) : (
                          <FolderInput className="h-3.5 w-3.5" />
                        )}
                        {t("devices.adopt.adoptButton")}
                      </button>
                    ) : (
                      <>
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
                          disabled={isLocalOnly || (busySkill !== null && !isBusy)}
                          title={
                            isLocalOnly
                              ? t("devices.localOnlyCannotToggleHint")
                              : skill.name
                          }
                          onChange={() => {
                            if (!isLocalOnly) {
                              void handleToggleSkill(skill.name, !isAssigned);
                            }
                          }}
                        />
                      </>
                    )}
                  </div>
                </div>
              );
            }

            return (
              <div
                key={skill.id}
                data-testid={`remote-agent-skill-card-${skill.name}`}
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
                  {isLocalOnly && (
                    <span className="shrink-0 rounded-full bg-amber-500/10 px-2 py-0.5 text-[11px] font-medium text-amber-700 dark:text-amber-300">
                      {t("devices.localOnlySkill")}
                    </span>
                  )}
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
                  <div className="flex flex-wrap items-center gap-1.5">
                    <span
                      className={cn(
                        "rounded-full px-2 py-0.5 text-[11px] font-medium",
                        isLocalOnly
                          ? "bg-amber-500/10 text-amber-700 dark:text-amber-300"
                          : isAssigned
                            ? "bg-emerald-500/10 text-emerald-600 dark:text-emerald-400"
                            : "bg-surface-hover text-muted"
                      )}
                    >
                      {isLocalOnly
                        ? t("devices.adopt.unmanagedTag")
                        : isAssigned
                          ? t("devices.assigned")
                          : t("devices.unassigned")}
                    </span>
                  </div>
                  {isLocalOnly && isDirect ? (
                    <button
                      type="button"
                      data-testid={`remote-agent-adopt-btn-${skill.name}`}
                      disabled={adoptingSkill !== null}
                      onClick={() => void handleAdoptLocalSkill(skill.name)}
                      title={t("devices.adopt.adoptHint")}
                      className="app-button-primary inline-flex items-center gap-1.5 text-[12px]"
                    >
                      {isAdopting ? (
                        <Loader2 className="h-3.5 w-3.5 animate-spin" />
                      ) : (
                        <FolderInput className="h-3.5 w-3.5" />
                      )}
                      {t("devices.adopt.adoptButton")}
                    </button>
                  ) : (
                    <ToggleSwitch
                      checked={isAssigned}
                      loading={isBusy}
                      disabled={isLocalOnly || (busySkill !== null && !isBusy)}
                      title={
                        isLocalOnly
                          ? t("devices.localOnlyCannotToggleHint")
                          : skill.name
                      }
                      onChange={() => {
                        if (!isLocalOnly) {
                          void handleToggleSkill(skill.name, !isAssigned);
                        }
                      }}
                    />
                  )}
                </div>
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}
