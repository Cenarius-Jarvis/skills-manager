import { useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  FileText,
  FolderInput,
  LayoutGrid,
  List,
  Loader2,
  Monitor,
  Plus,
  RefreshCw,
  Search,
  ShieldCheck,
  SlidersHorizontal,
  X,
} from "lucide-react";
import { useNavigate } from "react-router-dom";
import { toast } from "sonner";
import * as api from "../lib/tauri";
import type {
  DeviceInstructionRow,
  DeviceWithStatus,
  RemoteSkillMetaActionResult,
} from "../lib/tauri";
import { hasAgentIcon } from "../lib/agentIcons";
import { getErrorMessage } from "../lib/error";
import { getTagColor, pruneStaleTagFilters, UNTAGGED_FILTER } from "../lib/skillTags";
import { useOptionalDeviceView } from "../context/DeviceViewContext";
import {
  collectRemoteUnmanagedSkills,
  getRemoteTransportKind,
  isDirectConnectionEnabled,
  mergeRemoteAgents,
  type RemoteUnmanagedSkillItem,
} from "../lib/remoteAgents";
import { cn } from "../utils";
import { StateBadge } from "../views/Devices";
import { AgentIcon } from "./AgentIcon";
import { CompanionSuitesPanel } from "./CompanionSuitesPanel";
import { DetailEmptyPaper, DetailPaper } from "./DetailPaper";
import { DetailSheet } from "./DetailSheet";
import { RemoteSkillWorkspace } from "./RemoteSkillWorkspace";
import { SkillMarkdown } from "./SkillMarkdown";
import { SkillNoteEditor } from "./SkillNoteEditor";
import { SkillTagEditor } from "./SkillTagEditor";
import { TagFilterPills } from "./TagFilterPills";
import { ToggleSwitch } from "./ToggleSwitch";

const AGENT_KEY_PATTERN = /^[a-z0-9_-]{1,64}$/;

function formatTimestamp(ts: number | null, locale: string): string {
  if (!ts) return "";
  return new Date(ts * 1000).toLocaleString(locale);
}

function errorMessage(err: unknown): string {
  if (err instanceof Error) return err.message;
  if (typeof err === "object" && err !== null && "message" in err) {
    const msg = (err as { message: unknown }).message;
    if (typeof msg === "string" && msg) return msg;
  }
  return String(err);
}

/** The remote-device form of the library page: what the device last
 * reported about its own central library and agents, plus signed
 * link-local / remove assignment controls and deployment receipts. */
export function RemoteDeviceLibrary({
  device,
  instructions,
  loading,
  error,
  onRefresh,
}: {
  device: DeviceWithStatus;
  instructions: DeviceInstructionRow[];
  loading: boolean;
  error?: string | null;
  snapshotWarnings?: string[] | null;
  onRefresh: () => void;
}) {
  const { t, i18n } = useTranslation();
  const locale = i18n.language;
  const navigate = useNavigate();
  const { setDevicesPage } = useOptionalDeviceView();

  const [viewMode, setViewMode] = useState<"grid" | "list">("grid");
  const [search, setSearch] = useState("");
  const [tagFilters, setTagFilters] = useState<Set<string>>(new Set());
  const [tagEditSkillName, setTagEditSkillName] = useState<string | null>(null);
  const [tagInput, setTagInput] = useState("");
  const [noteEditSkillName, setNoteEditSkillName] = useState<string | null>(null);
  const [noteInput, setNoteInput] = useState("");
  const [detailSkillName, setDetailSkillName] = useState<string | null>(null);
  const [detailDoc, setDetailDoc] = useState<RemoteSkillMetaActionResult | null>(null);
  const [detailLoading, setDetailLoading] = useState(false);
  const [detailError, setDetailError] = useState<string | null>(null);
  const detailRequestRef = useRef(0);
  const [assigningSkillName, setAssigningSkillName] = useState<string | null>(null);
  const [customAgent, setCustomAgent] = useState("");
  const [busyAgent, setBusyAgent] = useState<string | null>(null);
  const [adoptingKey, setAdoptingKey] = useState<string | null>(null);
  const [queuedActions, setQueuedActions] = useState<Record<string, "link-local" | "remove">>({});
  const [assignFeedback, setAssignFeedback] = useState<{
    kind: "success" | "error";
    text: string;
  } | null>(null);

  const deviceInstructions = instructions.filter((inst) => inst.device_id === device.id);
  const waiting = deviceInstructions.some(
    (inst) => inst.state === "pending" || inst.state === "executing"
  );

  useEffect(() => {
    if (!waiting || loading) return;
    const timer = window.setTimeout(onRefresh, 30_000);
    return () => window.clearTimeout(timer);
  }, [waiting, loading, onRefresh]);

  useEffect(() => {
    setAssigningSkillName(null);
    setCustomAgent("");
    setAssignFeedback(null);
    setBusyAgent(null);
    setQueuedActions({});
    setTagFilters(new Set());
    setTagEditSkillName(null);
    setTagInput("");
    setNoteEditSkillName(null);
    setNoteInput("");
    setDetailSkillName(null);
    setDetailDoc(null);
    setDetailError(null);
  }, [device.id]);

  useEffect(() => {
    if (!assigningSkillName) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !busyAgent) {
        setAssigningSkillName(null);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [assigningSkillName, busyAgent]);

  const isDirect = isDirectConnectionEnabled(device);
  const transport = getRemoteTransportKind(device);

  const mergedAgents = useMemo(() => mergeRemoteAgents(device), [device]);
  const knownAgents = useMemo(
    () => mergedAgents.map((agent) => agent.key),
    [mergedAgents]
  );
  const agentDisplayName = useMemo(() => {
    const map = new Map<string, string>();
    for (const agent of mergedAgents) {
      map.set(agent.key, agent.displayName);
    }
    return map;
  }, [mergedAgents]);

  const deployedAgentsBySkill = useMemo(() => {
    const map = new Map<string, string[]>();
    for (const record of device.skill_records) {
      const list = map.get(record.skill_name) ?? [];
      if (!list.includes(record.agent_key)) {
        list.push(record.agent_key);
      }
      map.set(record.skill_name, list);
    }
    for (const list of map.values()) {
      list.sort((a, b) => a.localeCompare(b));
    }
    return map;
  }, [device.skill_records]);

  const librarySkills = useMemo(() => device.library?.skills ?? [], [device.library]);
  const descriptions = useMemo(
    () => device.skill_descriptions ?? {},
    [device.skill_descriptions]
  );
  const skillTagsMap = useMemo(
    () => device.skill_tags ?? {},
    [device.skill_tags]
  );
  const skillNotesMap = useMemo(
    () => device.skill_notes ?? {},
    [device.skill_notes]
  );
  const allTags = useMemo(() => {
    const set = new Set<string>();
    for (const skill of librarySkills) {
      for (const tag of skillTagsMap[skill.name] ?? []) {
        if (tag.trim()) set.add(tag.trim());
      }
    }
    return Array.from(set).sort((a, b) => a.localeCompare(b));
  }, [librarySkills, skillTagsMap]);
  const hasUntagged = useMemo(
    () => librarySkills.some((skill) => (skillTagsMap[skill.name] ?? []).length === 0),
    [librarySkills, skillTagsMap]
  );
  const effectiveTagFilters = useMemo(
    () => pruneStaleTagFilters(tagFilters, allTags, hasUntagged),
    [tagFilters, allTags, hasUntagged]
  );

  const handleSaveRemoteTags = async (skillName: string, nextTags: string[], added = false) => {
    if (!isDirect) return;
    try {
      const result = await api.devicesRemoteSkillMetaAction(device.id, {
        op: "set_tags",
        skill_name: skillName,
        tags: nextTags,
      });
      if (result.page) {
        setDevicesPage(result.page);
      }
      toast.success(added ? t("mySkills.tags.tagAdded") : t("mySkills.tags.tagsUpdated"));
    } catch (err) {
      toast.error(getErrorMessage(err, t("common.error")));
    }
  };

  const handleAddRemoteTag = async (skillName: string, rawTag?: string) => {
    const next = (rawTag ?? tagInput).trim();
    setTagEditSkillName(null);
    setTagInput("");
    if (!next) return;
    const current = skillTagsMap[skillName] ?? [];
    if (current.includes(next)) return;
    await handleSaveRemoteTags(skillName, [...current, next], true);
  };

  const handleRemoveRemoteTag = async (skillName: string, tagToRemove: string) => {
    const current = skillTagsMap[skillName] ?? [];
    const updated = current.filter((tag) => tag !== tagToRemove);
    await handleSaveRemoteTags(skillName, updated, false);
  };

  const handleSaveRemoteNote = async (skillName: string, rawNote: string) => {
    setNoteEditSkillName(null);
    setNoteInput("");
    if (!isDirect) return;
    const normalized = rawNote.replace(/[\r\n]+/g, " ").trim();
    const existing = (skillNotesMap[skillName] ?? "").trim();
    if (normalized === existing) return;
    try {
      const result = await api.devicesRemoteSkillMetaAction(device.id, {
        op: "set_note",
        skill_name: skillName,
        note: normalized,
      });
      if (result.page) {
        setDevicesPage(result.page);
      }
      toast.success(t("mySkills.noteSaved"));
    } catch (err) {
      toast.error(getErrorMessage(err, t("common.error")));
    }
  };

  const handleOpenDetail = async (skillName: string) => {
    setDetailSkillName(skillName);
    setDetailDoc(null);
    setDetailError(null);
    if (!isDirect) return;
    const reqId = ++detailRequestRef.current;
    setDetailLoading(true);
    try {
      const res = await api.devicesRemoteSkillMetaAction(device.id, {
        op: "get_document",
        skill_name: skillName,
      });
      if (detailRequestRef.current === reqId) {
        setDetailDoc(res);
      }
    } catch (err) {
      if (detailRequestRef.current === reqId) {
        setDetailError(getErrorMessage(err, t("devices.detail.loadFailed")));
      }
    } finally {
      if (detailRequestRef.current === reqId) {
        setDetailLoading(false);
      }
    }
  };

  const unmanagedSkills = useMemo(
    () => collectRemoteUnmanagedSkills(device),
    [device]
  );

  const handleAdoptItem = async (item: RemoteUnmanagedSkillItem) => {
    if (!isDirect) return;
    setAdoptingKey(item.key);
    try {
      const result = await api.devicesRemoteAdoptAction(
        device.id,
        item.kind === "central"
          ? { op: "adopt_central_skill", skill_name: item.skillName }
          : {
              op: "adopt_agent_skill",
              agent_key: item.agentKey!,
              skill_name: item.skillName,
            }
      );
      setDevicesPage(result.page);
      toast.success(t("devices.adopt.adoptedSingle", { skill: item.skillName }));
    } catch (err) {
      toast.error(getErrorMessage(err, t("common.error")));
    } finally {
      setAdoptingKey(null);
    }
  };

  const handleAdoptAll = async () => {
    if (!isDirect || unmanagedSkills.length === 0) return;
    setAdoptingKey("__all__");
    try {
      const result = await api.devicesRemoteAdoptAction(device.id, {
        op: "adopt_all_unmanaged",
      });
      setDevicesPage(result.page);
      if (result.errors.length > 0) {
        toast.warning(
          t("devices.adopt.adoptedPartial", {
            adopted: result.adopted.length,
            failed: result.errors.length,
          })
        );
      } else {
        toast.success(
          t("devices.adopt.adoptedBatch", { count: result.adopted.length })
        );
      }
    } catch (err) {
      toast.error(getErrorMessage(err, t("common.error")));
    } finally {
      setAdoptingKey(null);
    }
  };
  const normalizedQuery = search.trim().toLowerCase();
  const filteredSkills = useMemo(() => {
    return librarySkills.filter((skill) => {
      const tags = skillTagsMap[skill.name] ?? [];
      if (effectiveTagFilters.size > 0) {
        const wantUntagged = effectiveTagFilters.has(UNTAGGED_FILTER);
        const matchUntagged = wantUntagged && tags.length === 0;
        const matchTag = tags.some((tag) => effectiveTagFilters.has(tag));
        if (!matchUntagged && !matchTag) return false;
      }
      if (!normalizedQuery) return true;
      if (skill.name.toLowerCase().includes(normalizedQuery)) return true;
      if ((descriptions[skill.name] ?? "").toLowerCase().includes(normalizedQuery)) return true;
      if ((skillNotesMap[skill.name] ?? "").toLowerCase().includes(normalizedQuery)) return true;
      if (tags.some((tag) => tag.toLowerCase().includes(normalizedQuery))) return true;
      const agents = deployedAgentsBySkill.get(skill.name) ?? [];
      return agents.some((agentKey) => agentKey.toLowerCase().includes(normalizedQuery));
    });
  }, [
    librarySkills,
    deployedAgentsBySkill,
    normalizedQuery,
    descriptions,
    skillNotesMap,
    skillTagsMap,
    effectiveTagFilters,
  ]);

  const openAssignmentModal = (skillName: string) => {
    setAssigningSkillName(skillName);
    setCustomAgent("");
    setAssignFeedback(null);
  };

  const publishAssignment = async (
    skillName: string,
    agentKey: string,
    assign: boolean
  ) => {
    const trimmedAgent = agentKey.trim();
    if (!AGENT_KEY_PATTERN.test(trimmedAgent)) {
      setAssignFeedback({ kind: "error", text: t("devices.invalidAgentKey") });
      return;
    }
    const action = assign ? "link-local" : "remove";
    setBusyAgent(trimmedAgent);
    setAssignFeedback(null);
    try {
      await api.devicesCreateSignedInstruction({
        deviceId: device.id,
        action,
        skillName,
        agentKey: trimmedAgent,
      });
      if (isDirect) {
        const updatedPage = await api.devicesGetPage();
        setDevicesPage(updatedPage);
        setAssignFeedback({
          kind: "success",
          text: t("devices.directApplied", { agent: trimmedAgent }),
        });
      } else {
        setQueuedActions((prev) => ({
          ...prev,
          [`${skillName}:${trimmedAgent}`]: action,
        }));
        setAssignFeedback({
          kind: "success",
          text: t("devices.instructionQueued", { agent: trimmedAgent }),
        });
      }
      if (assign && customAgent.trim() === trimmedAgent) {
        setCustomAgent("");
      }
    } catch (err) {
      setAssignFeedback({ kind: "error", text: errorMessage(err) });
    } finally {
      setBusyAgent(null);
    }
  };

  const modalAssignedAgents = useMemo(() => {
    if (!assigningSkillName) return new Set<string>();
    return new Set(deployedAgentsBySkill.get(assigningSkillName) ?? []);
  }, [assigningSkillName, deployedAgentsBySkill]);

  const renderAgentBadges = (skillName: string) => {
    const agents = deployedAgentsBySkill.get(skillName) ?? [];
    if (agents.length === 0) return null;
    return (
      <div className="flex flex-wrap items-center justify-end gap-1" data-testid={`skill-agents-${skillName}`}>
        {agents.map((agentKey) => (
          <span
            key={agentKey}
            title={agentKey}
            className="inline-flex items-center gap-1 rounded-full border border-border-subtle bg-surface-hover px-2 py-0.5 text-[11px] font-medium text-secondary"
          >
            {hasAgentIcon(agentKey) && (
              <AgentIcon
                agentKey={agentKey}
                className="h-3.5 w-3.5 rounded-md border-0 bg-transparent"
              />
            )}
            <span>{agentKey}</span>
          </span>
        ))}
      </div>
    );
  };

  return (
    <div className="app-page" data-testid="remote-library">
      <div className="app-page-header flex items-center justify-between gap-3">
        <div>
          <h1 className="app-page-title">
            {t("mySkills.remoteTitle", { name: device.name })}
          </h1>
          <p className="app-page-subtitle">{t("mySkills.remoteSubtitle")}</p>
        </div>
        <button
          type="button"
          className="app-button-secondary inline-flex items-center gap-2"
          onClick={onRefresh}
          disabled={loading}
          data-testid="remote-refresh"
        >
          {loading ? <Loader2 className="h-4 w-4 animate-spin" /> : <RefreshCw className="h-4 w-4" />}
          {t("devices.refresh")}
        </button>
      </div>

      <RemoteSkillWorkspace
        key={device.id}
        device={device}
        onConfigure={() => navigate("/devices")}
        onQueued={onRefresh}
        hideWhenUnbound
      />

      <CompanionSuitesPanel
        mode="remote"
        deviceId={device.id}
        deviceName={device.name}
        directEnabled={isDirect}
        suites={device.companion_suites ?? []}
        onRemotePageUpdated={setDevicesPage}
      />

      {unmanagedSkills.length > 0 && (
        <section
          className="app-panel border-amber-500/30 bg-amber-500/5 p-4"
          data-testid="remote-unmanaged-panel"
        >
          <div className="flex flex-wrap items-center justify-between gap-3">
            <div className="min-w-0">
              <div className="flex items-center gap-2">
                <FolderInput className="h-4 w-4 text-amber-700 dark:text-amber-300" />
                <h2 className="text-[14px] font-semibold text-primary">
                  {t("devices.adopt.bannerTitle", { count: unmanagedSkills.length })}
                </h2>
              </div>
              <p className="mt-1 text-[12px] text-muted">
                {t("devices.adopt.bannerDesc")}
              </p>
            </div>
            {isDirect && (
              <button
                type="button"
                data-testid="remote-adopt-all-btn"
                disabled={adoptingKey !== null}
                onClick={() => void handleAdoptAll()}
                className="app-button-primary inline-flex shrink-0 items-center gap-1.5 text-[12px]"
              >
                {adoptingKey === "__all__" ? (
                  <Loader2 className="h-3.5 w-3.5 animate-spin" />
                ) : (
                  <FolderInput className="h-3.5 w-3.5" />
                )}
                {t("devices.adopt.adoptAllButton")}
              </button>
            )}
          </div>

          <div className="mt-3 grid grid-cols-1 gap-2 sm:grid-cols-2 lg:grid-cols-3">
            {unmanagedSkills.map((item) => {
              const isBusy = adoptingKey === item.key;
              return (
                <div
                  key={item.key}
                  data-testid={`remote-unmanaged-item-${item.skillName}`}
                  className="flex items-center justify-between gap-2.5 rounded-lg border border-border-subtle bg-surface px-3 py-2"
                >
                  <div className="min-w-0 flex-1">
                    <p className="truncate text-[13px] font-semibold text-primary">
                      {item.skillName}
                    </p>
                    <p className="mt-0.5 truncate text-[11px] text-muted">
                      {item.kind === "central"
                        ? t("devices.adopt.sourceCentral")
                        : t("devices.adopt.sourceAgent", {
                            agent: item.agentLabel ?? item.agentKey ?? "",
                          })}
                    </p>
                  </div>
                  {isDirect && (
                    <button
                      type="button"
                      data-testid={`remote-adopt-item-${item.skillName}`}
                      disabled={adoptingKey !== null}
                      onClick={() => void handleAdoptItem(item)}
                      className="app-button-secondary inline-flex shrink-0 items-center gap-1 text-[12px]"
                    >
                      {isBusy ? (
                        <Loader2 className="h-3 w-3 animate-spin" />
                      ) : (
                        <FolderInput className="h-3 w-3" />
                      )}
                      {t("devices.adopt.adoptButton")}
                    </button>
                  )}
                </div>
              );
            })}
          </div>
        </section>
      )}

      {error && (
        <div
          role="alert"
          className="rounded-xl border border-red-500/25 bg-red-500/10 px-4 py-3 text-[13px] text-red-600 dark:text-red-400"
        >
          {t("devices.refresh")}: {error}
        </div>
      )}

      {!isDirect && (
        <div
          className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-border-subtle bg-surface px-4 py-3 text-[13px] text-secondary"
          role="status"
          data-testid="remote-direct-required"
        >
          <span>{t("devices.directNotConfiguredNotice")}</span>
          <button
            type="button"
            className="app-button-secondary shrink-0"
            onClick={() => navigate("/devices")}
          >
            {t("devices.directConfig.configure")}
          </button>
        </div>
      )}

      <div className="app-panel p-4" data-testid={`remote-device-${device.id}`}>
        <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
          <span className="inline-flex items-center gap-1.5 text-[14px] font-medium">
            <Monitor className="h-4 w-4 text-muted" />
            {device.name}
          </span>
          {device.platform && <span className="app-badge text-[11px]">{device.platform}</span>}
          <span
            data-testid={`remote-transport-${transport}`}
            className={cn(
              "inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[11px]",
              isDirect
                ? "border-emerald-500/30 bg-emerald-500/10 text-emerald-600 dark:text-emerald-400"
                : "border-border-subtle bg-surface text-muted"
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
            data-testid={`remote-online-${device.online}`}
          >
            {device.online ? t("devices.online") : t("devices.offline")}
          </span>
          <span className="text-[12px] text-muted">
            {device.last_seen_at
              ? t("devices.lastSeen", { time: formatTimestamp(device.last_seen_at, locale) })
              : t("devices.neverReported")}
          </span>
        </div>

        <section className="mt-4" data-testid="remote-central-library">
          <div className="flex flex-wrap items-baseline justify-between gap-2">
            <div>
              <h2 className="app-section-title">{t("devices.libraryTitle")}</h2>
              <p className="mt-1 text-[12px] text-muted">{t("devices.libraryMetadataNotice")}</p>
            </div>
            <p className="text-[12px] text-muted" role="status" data-testid="remote-library-state">
              {t(`devices.libraryState.${device.library?.state ?? "missing"}`)}
              {device.library?.reported_at
                ? ` · ${t("devices.libraryLastReport", { time: formatTimestamp(device.library.reported_at, locale) })}`
                : ""}
            </p>
          </div>

          {librarySkills.length > 0 && (
            <>
              <div className="app-toolbar mt-3">
                <div className="relative w-full min-w-[200px] max-w-[300px]">
                  <Search className="absolute left-3 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-muted" />
                  <input
                    type="text"
                    value={search}
                    onChange={(e) => setSearch(e.target.value)}
                    placeholder={t("devices.remoteSearchPlaceholder")}
                    aria-label={t("devices.remoteSearchPlaceholder")}
                    data-testid="remote-library-search"
                    className="app-input w-full pl-9 font-medium"
                    autoCapitalize="none"
                    autoCorrect="off"
                    spellCheck={false}
                  />
                </div>

                <div className="app-segmented app-toolbar-segmented shrink-0">
                  <button
                    type="button"
                    onClick={() => setViewMode("grid")}
                    aria-pressed={viewMode === "grid"}
                    aria-label={t("devices.viewGrid")}
                    title={t("devices.viewGrid")}
                    data-testid="remote-view-grid"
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
                    aria-label={t("devices.viewList")}
                    title={t("devices.viewList")}
                    data-testid="remote-view-list"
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

              {allTags.length > 0 && (
                <TagFilterPills
                  className="mt-2.5"
                  tags={allTags}
                  selected={effectiveTagFilters}
                  hasUntagged={hasUntagged}
                  onClear={() => setTagFilters(new Set())}
                  onToggle={(tag) =>
                    setTagFilters((prev) => {
                      const next = new Set(prev);
                      if (next.has(tag)) next.delete(tag);
                      else next.add(tag);
                      return next;
                    })
                  }
                />
              )}
            </>
          )}

          {device.library?.reported_at && librarySkills.length === 0 && (
            <p className="mt-3 text-[13px] text-muted">{t("devices.libraryEmpty")}</p>
          )}

          {librarySkills.length > 0 && filteredSkills.length === 0 && (
            <div className="mt-3 rounded-xl border border-border-subtle bg-bg-secondary p-4 text-center">
              <p className="text-[13px] text-muted">{t("mySkills.noMatch")}</p>
              <button
                type="button"
                onClick={() => {
                  setSearch("");
                  setTagFilters(new Set());
                }}
                className="app-button-secondary mt-2"
              >
                {t("mySkills.clearFilters")}
              </button>
            </div>
          )}

          {filteredSkills.length > 0 && (
            <div
              data-testid="remote-library-skills"
              className={cn(
                "mt-3",
                viewMode === "grid"
                  ? "grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3"
                  : "flex flex-col gap-1.5"
              )}
            >
              {filteredSkills.map((skill) => {
                const assignedAgents = deployedAgentsBySkill.get(skill.name) ?? [];
                const dotTitle = skill.enabled ? t("mySkills.ready") : t("devices.libraryDisabled");
                const desc = descriptions[skill.name] ?? "";
                const note = skillNotesMap[skill.name] ?? "";
                const tags = skillTagsMap[skill.name] ?? [];
                const isEditingMeta =
                  tagEditSkillName === skill.name || noteEditSkillName === skill.name;

                if (viewMode === "grid") {
                  return (
                    <div
                      key={skill.id}
                      data-testid={`remote-skill-card-${skill.name}`}
                      onClick={() => void handleOpenDetail(skill.name)}
                      className={cn(
                        "app-panel group relative flex h-full cursor-pointer flex-col shadow-card transition-all hover:border-border hover:shadow-card-hover",
                        isEditingMeta && "z-20"
                      )}
                    >
                      <div className="flex items-center gap-2.5 px-3.5 pt-3 pb-1.5">
                        <span
                          className={cn(
                            "h-2 w-2 shrink-0 rounded-full",
                            skill.enabled
                              ? "bg-accent-light shadow-[0_0_0_3px_var(--color-accent-bg)]"
                              : "bg-surface-active"
                          )}
                          title={dotTitle}
                        />
                        <h3
                          className="flex-1 truncate text-[14px] font-semibold text-primary group-hover:text-accent-light"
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

                      <div className="px-3.5 pb-3">
                        <p className="truncate text-[13px] leading-[18px] text-muted" title={desc}>
                          {desc || "—"}
                        </p>
                        {isDirect ? (
                          <SkillNoteEditor
                            note={note}
                            placeholder={t("mySkills.notePlaceholder")}
                            editing={noteEditSkillName === skill.name}
                            value={noteInput}
                            onValueChange={setNoteInput}
                            onStartEditing={() => {
                              setNoteEditSkillName(skill.name);
                              setNoteInput(note);
                            }}
                            onStopEditing={() => {
                              setNoteEditSkillName(null);
                              setNoteInput("");
                            }}
                            onCommit={(val) => {
                              void handleSaveRemoteNote(skill.name, val);
                            }}
                          />
                        ) : note ? (
                          <p className="mt-1 truncate text-[12px] text-muted" title={note}>
                            {note}
                          </p>
                        ) : null}

                        {isDirect ? (
                          <SkillTagEditor
                            className="mt-2"
                            tags={tags}
                            allTags={allTags}
                            editing={tagEditSkillName === skill.name}
                            value={tagInput}
                            onValueChange={setTagInput}
                            onStartEditing={() => {
                              setTagEditSkillName(skill.name);
                              setTagInput("");
                            }}
                            onStopEditing={() => {
                              setTagEditSkillName(null);
                              setTagInput("");
                            }}
                            onAdd={(tag) => {
                              void handleAddRemoteTag(skill.name, tag);
                            }}
                            onRemove={(tag) => {
                              void handleRemoveRemoteTag(skill.name, tag);
                            }}
                            addButtonClassName="opacity-0 group-hover:opacity-100"
                          />
                        ) : tags.length > 0 ? (
                          <div className="mt-2 flex flex-wrap items-center gap-1">
                            {tags.map((tag) => (
                              <span
                                key={tag}
                                className={cn(
                                  "inline-flex items-center rounded-full px-2 py-0.5 text-[11px] font-medium",
                                  getTagColor(tag, allTags)
                                )}
                              >
                                {tag}
                              </span>
                            ))}
                          </div>
                        ) : null}
                      </div>

                      <div className="mt-auto flex items-center justify-between gap-2 border-t border-border-faint px-3.5 py-2.5">
                        <span className="shrink-0 text-[12px] text-muted">
                          {assignedAgents.length > 0
                            ? t("mySkills.agentCount", { count: assignedAgents.length })
                            : t("mySkills.notDeployed")}
                        </span>
                        <div className="flex min-w-0 items-center justify-end gap-1.5">
                          {renderAgentBadges(skill.name)}
                          <button
                            type="button"
                            onClick={(e) => {
                              e.stopPropagation();
                              openAssignmentModal(skill.name);
                            }}
                            data-testid={`assign-agents-btn-${skill.name}`}
                            aria-label={`${t("devices.assignAgents")} · ${skill.name}`}
                            className="inline-flex shrink-0 items-center gap-1 rounded-md border border-border-subtle bg-surface px-2 py-1 text-[11px] font-medium text-secondary transition-colors hover:bg-surface-hover"
                          >
                            <SlidersHorizontal className="h-3 w-3 text-muted" />
                            <span>{t("devices.assignAgents")}</span>
                          </button>
                        </div>
                      </div>
                    </div>
                  );
                }

                return (
                  <div
                    key={skill.id}
                    data-testid={`remote-skill-row-${skill.name}`}
                    onClick={() => void handleOpenDetail(skill.name)}
                    className={cn(
                      "app-panel group relative flex cursor-pointer flex-wrap items-center justify-between gap-3 px-3.5 py-2.5 transition-colors hover:border-border hover:bg-surface-hover",
                      isEditingMeta && "z-20"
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
                        title={dotTitle}
                      />
                      <span
                        className="w-[180px] shrink-0 truncate text-[14px] font-semibold text-primary group-hover:text-accent-light"
                        title={skill.name}
                      >
                        {skill.name}
                      </span>
                      <span className="min-w-0 flex-1 truncate text-[13px] text-muted" title={note || desc}>
                        {note || desc || "—"}
                      </span>
                      {tags.length > 0 && (
                        <div className="flex shrink-0 items-center gap-1">
                          {tags.map((tag) => (
                            <span
                              key={tag}
                              className={cn(
                                "inline-flex items-center rounded-full px-1.5 py-0.5 text-[11px] font-medium",
                                getTagColor(tag, allTags)
                              )}
                            >
                              {tag}
                            </span>
                          ))}
                        </div>
                      )}
                      {!skill.enabled && (
                        <span className="shrink-0 rounded-full bg-surface-active px-2 py-0.5 text-[11px] font-medium text-muted">
                          {t("devices.libraryDisabled")}
                        </span>
                      )}
                    </div>
                    <div className="flex flex-wrap items-center justify-end gap-2">
                      {renderAgentBadges(skill.name)}
                      <button
                        type="button"
                        onClick={(e) => {
                          e.stopPropagation();
                          openAssignmentModal(skill.name);
                        }}
                        data-testid={`assign-agents-btn-${skill.name}`}
                        aria-label={`${t("devices.assignAgents")} · ${skill.name}`}
                        className="inline-flex shrink-0 items-center gap-1 rounded-md border border-border-subtle bg-surface px-2 py-1 text-[11px] font-medium text-secondary transition-colors hover:bg-surface-hover"
                      >
                        <SlidersHorizontal className="h-3 w-3 text-muted" />
                        <span>{t("devices.assignAgents")}</span>
                      </button>
                    </div>
                  </div>
                );
              })}
            </div>
          )}
        </section>

        <h2 className="app-section-title mt-6">{t("devices.agentDeployments")}</h2>
        {device.skill_records.length === 0 ? (
          <p className="mt-3 text-[13px] text-muted" data-testid="remote-no-skills">
            {t("devices.currentNoSkillRecords")}
          </p>
        ) : (
          <div className="mt-3 flex flex-col gap-2">
            {Object.entries(
              device.skill_records.reduce<Record<string, typeof device.skill_records>>(
                (acc, record) => {
                  (acc[record.agent_key] ??= []).push(record);
                  return acc;
                },
                {}
              )
            ).map(([agentKey, records]) => (
              <div key={agentKey} className="rounded-lg border border-border-subtle px-3 py-2">
                <div className="text-[12px] font-medium">{agentKey}</div>
                <ul className="mt-1 flex flex-col gap-0.5" aria-label={agentKey}>
                  {records.map((record) => (
                    <li
                      key={`${agentKey}:${record.skill_name}`}
                      className="flex flex-wrap items-center gap-x-2 text-[13px]"
                    >
                      <span>{record.skill_name}</span>
                      {record.deployed_at && (
                        <span className="text-[12px] text-muted">
                          {formatTimestamp(record.deployed_at, locale)}
                        </span>
                      )}
                    </li>
                  ))}
                </ul>
              </div>
            ))}
          </div>
        )}
      </div>

      <div className="app-panel p-4">
        <h2 className="app-section-title">{t("devices.instructionsTitle")}</h2>
        <p className="mb-3 text-[12px] text-muted">{t("devices.dataNotice")}</p>
        {deviceInstructions.length === 0 ? (
          <p className="text-[13px] text-muted">{t("devices.noInstructions")}</p>
        ) : (
          <ul className="flex flex-col gap-2">
            {deviceInstructions.map((inst) => (
              <li
                key={inst.id}
                className="flex flex-wrap items-center gap-x-3 gap-y-1 rounded-lg border border-border-subtle px-3 py-2"
              >
                <StateBadge state={inst.state} action={inst.action} />
                <span className="text-[13px] font-medium">{inst.skill_name ?? inst.id}</span>
                <span className="app-badge text-[11px]">
                  {t(
                    inst.action === "apply-repository-edit"
                      ? "remoteWorkspace.update"
                      : `devices.action.${inst.action}`
                  )}
                </span>
                {inst.receipt_detail && (
                  <span className="text-[12px] text-muted">{inst.receipt_detail}</span>
                )}
              </li>
            ))}
          </ul>
        )}
        <div className="mt-3">
          <button
            type="button"
            className="text-[12px] text-accent hover:underline"
            onClick={() => navigate("/devices")}
          >
            {t("mySkills.remoteManageLink")}
          </button>
        </div>
      </div>

      {assigningSkillName && (
        <div
          className="fixed inset-0 z-50 flex items-center justify-center bg-black/50 p-4 backdrop-blur-[2px]"
          onClick={() => {
            if (!busyAgent) setAssigningSkillName(null);
          }}
        >
          <div
            role="dialog"
            aria-modal="true"
            aria-labelledby="agent-assignment-title"
            data-testid="agent-assignment-dialog"
            className="app-panel w-full max-w-md p-5 shadow-2xl"
            onClick={(e) => e.stopPropagation()}
          >
            <div className="flex items-start justify-between gap-3">
              <div>
                <h3 id="agent-assignment-title" className="text-[14px] font-semibold text-primary">
                  {t("devices.assignModalTitle", { skill: assigningSkillName })}
                </h3>
                <p className="mt-1 text-[12px] text-muted">{t("devices.assignModalHint")}</p>
              </div>
              <button
                type="button"
                aria-label={t("devices.closeModal")}
                data-testid="agent-assignment-close"
                disabled={busyAgent !== null}
                onClick={() => setAssigningSkillName(null)}
                className="rounded-md p-1 text-muted transition-colors hover:bg-surface-hover hover:text-primary disabled:opacity-50"
              >
                <X className="h-4 w-4" />
              </button>
            </div>

            <div className="mt-4">
              <div className="text-[12px] font-medium text-secondary">
                {t("devices.knownAgents")}
              </div>
              {knownAgents.length === 0 ? (
                <p className="mt-2 text-[12px] text-muted">{t("devices.noKnownAgents")}</p>
              ) : (
                <ul className="mt-2 flex flex-col gap-2" data-testid="agent-assignment-list">
                  {knownAgents.map((agentKey) => {
                    const isAssigned = modalAssignedAgents.has(agentKey);
                    const queuedAction = queuedActions[`${assigningSkillName}:${agentKey}`];
                    return (
                      <li
                        key={agentKey}
                        className="flex items-center justify-between gap-3 rounded-lg border border-border-subtle px-3 py-2"
                      >
                        <div className="flex min-w-0 items-center gap-2">
                          <AgentIcon
                            agentKey={agentKey}
                            displayName={agentDisplayName.get(agentKey) ?? agentKey}
                            className="h-5 w-5 rounded-md"
                          />
                          <div className="min-w-0">
                            <div className="truncate font-mono text-[13px] font-medium text-primary">
                              {agentDisplayName.get(agentKey) && agentDisplayName.get(agentKey) !== agentKey
                                ? `${agentDisplayName.get(agentKey)} (${agentKey})`
                                : agentKey}
                            </div>
                            <div className="text-[11px] text-muted">
                              {isAssigned ? t("devices.assigned") : t("devices.unassigned")}
                              {!isDirect && queuedAction ? ` · ${t("devices.state.pending")}` : ""}
                            </div>
                          </div>
                        </div>
                        <ToggleSwitch
                          checked={isAssigned}
                          loading={busyAgent === agentKey}
                          disabled={busyAgent !== null && busyAgent !== agentKey}
                          title={agentKey}
                          onChange={() =>
                            void publishAssignment(assigningSkillName, agentKey, !isAssigned)
                          }
                        />
                      </li>
                    );
                  })}
                </ul>
              )}
            </div>

            <form
              className="mt-4 border-t border-border-subtle pt-3"
              onSubmit={(e) => {
                e.preventDefault();
                if (busyAgent || !customAgent.trim()) return;
                void publishAssignment(assigningSkillName, customAgent, true);
              }}
            >
              <label className="flex flex-col gap-1">
                <span className="text-[12px] font-medium text-secondary">
                  {t("devices.otherAgentLabel")}
                </span>
                <div className="flex items-center gap-2">
                  <input
                    type="text"
                    value={customAgent}
                    onChange={(e) => setCustomAgent(e.target.value)}
                    placeholder={t("devices.otherAgentPlaceholder")}
                    disabled={busyAgent !== null}
                    data-testid="custom-agent-input"
                    className="app-input flex-1 font-mono"
                    autoCapitalize="none"
                    autoCorrect="off"
                    spellCheck={false}
                  />
                  <button
                    type="submit"
                    disabled={busyAgent !== null || !customAgent.trim()}
                    data-testid="custom-agent-assign"
                    className="app-button-primary inline-flex h-10 shrink-0 items-center gap-1.5"
                  >
                    {busyAgent && busyAgent === customAgent.trim() ? (
                      <Loader2 className="h-3.5 w-3.5 animate-spin" />
                    ) : (
                      <Plus className="h-3.5 w-3.5" />
                    )}
                    {t("devices.assignAction")}
                  </button>
                </div>
              </label>
            </form>

            {assignFeedback && (
              <div
                role={assignFeedback.kind === "error" ? "alert" : "status"}
                data-testid={
                  assignFeedback.kind === "error"
                    ? "agent-assignment-error"
                    : "agent-assignment-feedback"
                }
                className={cn(
                  "mt-3 rounded-lg border px-3 py-2 text-[12px]",
                  assignFeedback.kind === "error"
                    ? "border-red-500/25 bg-red-500/10 text-red-600 dark:text-red-400"
                    : "border-emerald-500/30 bg-emerald-500/10 text-emerald-600 dark:text-emerald-400"
                )}
              >
                {assignFeedback.text}
              </div>
            )}
          </div>
        </div>
      )}

      <DetailSheet
        open={detailSkillName !== null}
        title={detailSkillName ?? ""}
        icon={<FileText className="h-4 w-4" />}
        subtitle={
          detailSkillName
            ? `${device.name}${detailDoc?.source_type ? ` · ${detailDoc.source_type}` : ""}${detailDoc?.source_ref ? ` · ${detailDoc.source_ref}` : ""}`
            : undefined
        }
        description={detailSkillName ? descriptions[detailSkillName] ?? null : null}
        meta={
          detailSkillName ? (
            <div className="space-y-1.5" data-testid="remote-skill-detail-meta">
              {isDirect && (
                <SkillNoteEditor
                  note={skillNotesMap[detailSkillName] ?? ""}
                  placeholder={t("mySkills.notePlaceholder")}
                  editing={noteEditSkillName === `detail:${detailSkillName}`}
                  value={noteInput}
                  onValueChange={setNoteInput}
                  onStartEditing={() => {
                    setNoteEditSkillName(`detail:${detailSkillName}`);
                    setNoteInput(skillNotesMap[detailSkillName] ?? "");
                  }}
                  onStopEditing={() => {
                    setNoteEditSkillName(null);
                    setNoteInput("");
                  }}
                  onCommit={(val) => {
                    void handleSaveRemoteNote(detailSkillName, val);
                  }}
                />
              )}
              {isDirect && (
                <SkillTagEditor
                  tags={skillTagsMap[detailSkillName] ?? []}
                  allTags={allTags}
                  editing={tagEditSkillName === `detail:${detailSkillName}`}
                  value={tagInput}
                  onValueChange={setTagInput}
                  onStartEditing={() => {
                    setTagEditSkillName(`detail:${detailSkillName}`);
                    setTagInput("");
                  }}
                  onStopEditing={() => {
                    setTagEditSkillName(null);
                    setTagInput("");
                  }}
                  onAdd={(tag) => {
                    void handleAddRemoteTag(detailSkillName, tag);
                  }}
                  onRemove={(tag) => {
                    void handleRemoveRemoteTag(detailSkillName, tag);
                  }}
                  emptyAddLabel={t("mySkills.tags.addTag")}
                />
              )}
            </div>
          ) : undefined
        }
        aside={
          detailSkillName ? (
            <div className="space-y-5" data-testid="remote-skill-detail-aside">
              <div>
                <h3 className="text-[11px] font-semibold uppercase tracking-wider text-muted">
                  AGENTS
                </h3>
                <p className="mt-0.5 text-[12px] text-muted">
                  {t("mySkills.agentCount", {
                    count: (deployedAgentsBySkill.get(detailSkillName) ?? []).length,
                  })}
                </p>
                <ul className="mt-2.5 flex flex-col gap-2">
                  {knownAgents.map((agentKey) => {
                    const isAssigned = (deployedAgentsBySkill.get(detailSkillName) ?? []).includes(
                      agentKey
                    );
                    return (
                      <li
                        key={agentKey}
                        className="flex items-center justify-between gap-2 text-[13px]"
                      >
                        <div className="flex min-w-0 items-center gap-2">
                          <AgentIcon
                            agentKey={agentKey}
                            displayName={agentDisplayName.get(agentKey) ?? agentKey}
                            className="h-4 w-4 rounded-md"
                          />
                          <span className="truncate text-secondary">
                            {agentDisplayName.get(agentKey) ?? agentKey}
                          </span>
                        </div>
                        <ToggleSwitch
                          checked={isAssigned}
                          loading={busyAgent === agentKey}
                          disabled={busyAgent !== null && busyAgent !== agentKey}
                          title={agentKey}
                          onChange={() =>
                            void publishAssignment(detailSkillName, agentKey, !isAssigned)
                          }
                        />
                      </li>
                    );
                  })}
                </ul>
              </div>

              {(detailDoc?.central_path || detailDoc?.source_type) && (
                <div className="border-t border-border-subtle pt-4">
                  <h3 className="text-[11px] font-semibold uppercase tracking-wider text-muted">
                    {t("devices.detail.source")}
                  </h3>
                  <div className="mt-2 space-y-1.5 text-[12px]">
                    {detailDoc.source_type && (
                      <div className="flex items-center justify-between gap-2">
                        <span className="text-muted">{t("devices.detail.sourceType")}</span>
                        <span className="truncate font-mono text-secondary">
                          {detailDoc.source_type}
                        </span>
                      </div>
                    )}
                    {detailDoc.central_path && (
                      <div>
                        <div className="text-muted">{t("devices.detail.path")}</div>
                        <code className="mt-0.5 block break-all rounded-md bg-surface-hover px-2 py-1 text-[11px] text-secondary">
                          {detailDoc.central_path}
                        </code>
                      </div>
                    )}
                  </div>
                </div>
              )}

              {detailDoc && detailDoc.files.length > 0 && (
                <div className="border-t border-border-subtle pt-4">
                  <h3 className="text-[11px] font-semibold uppercase tracking-wider text-muted">
                    {t("devices.detail.files", { count: detailDoc.files.length })}
                  </h3>
                  <ul className="mt-2 max-h-48 space-y-1 overflow-y-auto text-[12px] font-mono text-muted">
                    {detailDoc.files.map((file) => (
                      <li key={file} className="truncate" title={file}>
                        {file}
                      </li>
                    ))}
                  </ul>
                </div>
              )}
            </div>
          ) : undefined
        }
        onClose={() => {
          detailRequestRef.current += 1;
          setDetailSkillName(null);
          setDetailDoc(null);
          setDetailError(null);
          setDetailLoading(false);
        }}
      >
        {detailLoading ? (
          <DetailEmptyPaper loading text={t("common.loading")} />
        ) : detailError ? (
          <DetailEmptyPaper icon={FileText} text={detailError} />
        ) : detailDoc?.document ? (
          <DetailPaper>
            <SkillMarkdown content={detailDoc.document} />
          </DetailPaper>
        ) : (
          <DetailEmptyPaper icon={FileText} text={t("devices.detail.noDocument")} />
        )}
      </DetailSheet>
    </div>
  );
}
