import { useEffect, useRef, useState } from "react";
import {
  AlertTriangle,
  ChevronRight,
  LoaderCircle,
  X,
} from "lucide-react";
import type {
  CameraSourceCandidate,
  DestinationSpec,
  HashAlgorithm,
  NamingContext,
  OffloadJobConfig,
  OffloadJobReport,
  VerifyMode,
  VolumeInfo,
  WorkflowPreset,
} from "./types";
import {
  discoverCameraSources,
  fetchPresets,
  fetchVolumes,
  inspectSourcePath,
  isTauriRuntime,
  openLocalPath,
  persistPreset,
  pickFolderDialog,
  resolveTemplatePreview,
} from "./lib/api";
import { useTransferQueue, type QueueInput } from "./lib/useTransferQueue";
import { buildCascadeInputs } from "./lib/cascade";
import { HeaderBar } from "./components/HeaderBar";
import { SettingsView } from "./components/SettingsView";
import { SetupCards, type SelectedSource } from "./components/SetupCards";
import { TransferStage } from "./components/TransferStage";
import { PreferencesDialog } from "./components/PreferencesDialog";

function today() {
  const d = new Date();
  return `${d.getFullYear()}${String(d.getMonth() + 1).padStart(2, "0")}${String(d.getDate()).padStart(2, "0")}`;
}
function normalize(path: string) {
  const value = path.replace(/\\/g, "/").replace(/\/+$/, "");
  return /^[a-z]:/i.test(value) || value.startsWith("//")
    ? value.toLowerCase()
    : value;
}
function contains(parent: string, child: string) {
  const a = normalize(parent),
    b = normalize(child);
  return a === b || b.startsWith(`${a}/`);
}
function overlaps(a: string, b: string) {
  return contains(a, b) || contains(b, a);
}
function basename(path: string) {
  return (
    path
      .replace(/[\\/]+$/, "")
      .split(/[\\/]/)
      .pop() || path
  );
}
function volumeFor(volumes: VolumeInfo[], path: string) {
  return volumes
    .filter((v) => contains(v.mount_point, path))
    .sort((a, b) => b.mount_point.length - a.mount_point.length)[0];
}
function labelForPath(volumes: VolumeInfo[], path: string) {
  const volume = volumeFor(volumes, path);
  return (
    (volume && normalize(volume.mount_point) === normalize(path)
      ? volume.name
      : "") || basename(path)
  );
}
function getReportHtmlPath(report: OffloadJobReport) {
  const d = report.destinations[0];
  if (!d || d.html_report_path === null) return null;
  if (d.html_report_path) return d.html_report_path;
  const sep = d.resolved_path.includes("\\") ? "\\" : "/";
  return `${d.resolved_path}${sep}_koalacopy_reports${sep}offload_${report.camera_and_roll.split("_").pop() || "A001"}.html`;
}
function initialLanguage() {
  try {
    return localStorage.getItem("koalacopy-language") !== "en";
  } catch {
    return true;
  }
}

export default function App() {
  const [zh, setZh] = useState(initialLanguage);
  const [view, setView] = useState<"disks" | "transfers">("disks");
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [volumes, setVolumes] = useState<VolumeInfo[]>([]);
  const [sources, setSources] = useState<SelectedSource[]>([]);
  const [discoveringCameras, setDiscoveringCameras] = useState(true);
  const [destinations, setDestinations] = useState<DestinationSpec[]>([]);
  const [cascadeLinks, setCascadeLinks] = useState<Record<string, string>>({});
  const [template, setTemplate] = useState("{date}_{project}/{card_label}");
  const [useNaming, setUseNaming] = useState(false);
  const [namingCtx, setNamingCtx] = useState<NamingContext>({
    project: "Commercial_Film",
    day: "Day01",
    cam: "CamA",
    roll: "A001",
    card_label: "CARD",
    sequence: 1,
    date_yyyymmdd: today(),
  });
  const [resolvedPreview, setResolvedPreview] = useState("");
  const [settingsPreview, setSettingsPreview] = useState("");
  const [algorithms, setAlgorithms] = useState<HashAlgorithm[]>(["xxh3"]);
  const [verifyMode, setVerifyMode] = useState<VerifyMode>("full_readback");
  const [enableAscMhl, setEnableAscMhl] = useState(true);
  const [enableHtmlReport, setEnableHtmlReport] = useState(true);
  const [webhookUrl, setWebhookUrl] = useState("");
  const [presets, setPresets] = useState<WorkflowPreset[]>([]);
  const [errorBanner, setErrorBanner] = useState<string | null>(null);
  const [enqueueing, setEnqueueing] = useState(false);
  const enqueueGuard = useRef(false);
  const sourceRequests = useRef(new Map<string, string>());
  const startupDiscovery = useRef<Promise<CameraSourceCandidate[]> | null>(null);
  const sourcesRef = useRef(sources);
  sourcesRef.current = sources;
  const destinationsRef = useRef(destinations);
  destinationsRef.current = destinations;
  const cascadeLinksRef = useRef(cascadeLinks);
  cascadeLinksRef.current = cascadeLinks;
  const cascadeRequests = useRef(new Map<string, { token: string; upstream: string }>());
  const effectiveTemplate = useNaming ? template : "{card_label}";

  async function refreshSystemState() {
    try {
      const [disks, saved] = await Promise.all([
        fetchVolumes(),
        fetchPresets(),
      ]);
      setVolumes(disks);
      if (isTauriRuntime()) {
        setPresets(saved);
      }
    } catch (e) {
      setErrorBanner(String(e));
    }
  }
  const queue = useTransferQueue({
    zh,
    onComplete: () => {
      void refreshSystemState();
    },
    onError: (message: string) => setErrorBanner(message),
  });
  const volumeTopology = JSON.stringify(volumes.map(({ available_bytes: _free, ...volume }) => volume)
    .sort((a, b) => a.mount_point.localeCompare(b.mount_point)));
  const previousTopology = useRef(volumeTopology);
  useEffect(() => {
    if (previousTopology.current !== volumeTopology) {
      queue.invalidateSafety(zh ? "设备列表发生变化，当前安全资格已撤销，请重新核验。" : "The device list changed. Current safety eligibility was revoked; reverify.");
      previousTopology.current = volumeTopology;
    }
  }, [volumeTopology, queue.invalidateSafety, zh]);
  useEffect(() => {
    void refreshSystemState();
  }, []);
  useEffect(() => {
    let current = true;
    // Share the discovery request across StrictMode's effect replay. Each real
    // app launch scans once; refreshing disks must not restore removed sources.
    startupDiscovery.current ??= discoverCameraSources();
    void startupDiscovery.current
      .then((candidates) => {
        if (!current) return;
        for (const candidate of candidates) {
          void addSource(candidate.path, candidate.label, true);
        }
      })
      .catch((e) => {
        if (current)
          setErrorBanner(
            `${zh ? "自动识别相机卡失败，可手动添加源素材" : "Camera discovery failed; sources can still be added manually"}: ${String(e)}`,
          );
      })
      .finally(() => {
        if (current) setDiscoveringCameras(false);
      });
    return () => {
      current = false;
    };
  }, []);
  useEffect(() => {
    document.documentElement.lang = zh ? "zh-CN" : "en";
    try {
      localStorage.setItem("koalacopy-language", zh ? "zh" : "en");
    } catch {
      /* Restricted storage. */
    }
  }, [zh]);
  useEffect(() => {
    let current = true;
    const context = {
      ...namingCtx,
      card_label: sources[0]?.label || namingCtx.card_label,
    };
    setResolvedPreview("");
    void resolveTemplatePreview(effectiveTemplate, context)
      .then((value) => {
        if (current) setResolvedPreview(value);
      })
      .catch((e) => {
        if (current) setErrorBanner(String(e));
      });
    return () => {
      current = false;
    };
  }, [effectiveTemplate, namingCtx, sources]);
  useEffect(() => {
    let current = true;
    const context = {
      ...namingCtx,
      card_label: sources[0]?.label || namingCtx.card_label,
    };
    setSettingsPreview("");
    void resolveTemplatePreview(template, context)
      .then((value) => {
        if (current) setSettingsPreview(value);
      })
      .catch((e) => {
        if (current) setErrorBanner(String(e));
      });
    return () => {
      current = false;
    };
  }, [template, namingCtx, sources]);
  const inspectingPaths = sources
    .filter((s) => !s.info && !s.error)
    .map((s) => s.path);
  const totalBytes = sources.reduce(
    (sum, s) => sum + (s.info?.total_bytes || 0),
    0,
  );
  const destinationVolumes = new Map<
    string,
    { volume: VolumeInfo; copies: number }
  >();
  for (const destination of destinations) {
    const volume = volumeFor(volumes, destination.base_path);
    if (!volume) continue;
    const key = normalize(volume.mount_point);
    const existing = destinationVolumes.get(key);
    destinationVolumes.set(key, {
      volume,
      copies: (existing?.copies || 0) + 1,
    });
  }
  const insufficientSpace = Array.from(destinationVolumes.values()).some(
    ({ volume, copies }) =>
      volume.is_read_only ||
      ((!volume.cloud_provider || volume.total_bytes > 0) &&
        volume.available_bytes < totalBytes * copies),
  );
  const ready =
    !queue.loading && !queue.storageError &&
    !discoveringCameras &&
    sources.length > 0 &&
    sources.every((s) => !!s.info && s.info.file_count > 0 && !s.error) &&
    destinations.length > 0 &&
    !insufficientSpace &&
    !!resolvedPreview;

  // Keep refs in sync before React renders: auto-discovery can add multiple
  // sources in one batch while manual selections or inspections are in flight.
  function updateSources(update: (prev: SelectedSource[]) => SelectedSource[]) {
    sourcesRef.current = update(sourcesRef.current);
    setSources(sourcesRef.current);
  }
  function updateDestinations(update: (prev: DestinationSpec[]) => DestinationSpec[]) {
    destinationsRef.current = update(destinationsRef.current);
    setDestinations(destinationsRef.current);
  }
  function removeSource(path: string) {
    sourceRequests.current.delete(normalize(path));
    updateSources((prev) =>
      prev.filter((s) => normalize(s.path) !== normalize(path)),
    );
  }
  function removeDestination(path: string) {
    const key = normalize(path);
    // A late addDestination continuation must not restore a removed edge, even
    // if the same disk is selected again before that continuation runs.
    for (const [target, request] of cascadeRequests.current) {
      if (target === key || request.upstream === key) cascadeRequests.current.delete(target);
    }
    updateDestinations((prev) =>
      prev.filter((d) => normalize(d.base_path) !== key),
    );
    updateCascadeLinks((prev) => Object.fromEntries(Object.entries(prev).filter(
      ([target, upstream]) => target !== key && normalize(upstream) !== key,
    )));
  }
  function updateCascadeLinks(update: (prev: Record<string, string>) => Record<string, string>) {
    cascadeLinksRef.current = update(cascadeLinksRef.current);
    setCascadeLinks(cascadeLinksRef.current);
  }
  async function setCascade(path: string, upstream: string, label: string) {
    const targetKey = normalize(path);
    // Every new selection or cancellation supersedes the pending request for
    // this destination, without relying on React having rendered its state.
    cascadeRequests.current.delete(targetKey);
    if (!upstream) {
      updateCascadeLinks((prev) => Object.fromEntries(Object.entries(prev).filter(([target]) => target !== targetKey)));
      return;
    }
    const upstreamKey = normalize(upstream);
    const isSelected = (key: string) => destinationsRef.current.some(
      (destination) => normalize(destination.base_path) === key,
    );
    const createsCycle = () => {
      let cursor: string | undefined = upstreamKey;
      const seen = new Set<string>([targetKey]);
      while (cursor) {
        if (seen.has(cursor)) return true;
        seen.add(cursor);
        const parent: string | undefined = cascadeLinksRef.current[cursor];
        cursor = parent ? normalize(parent) : undefined;
      }
      return false;
    };
    const rejectCycle = () => setErrorBanner(zh ? "级联不能形成循环。" : "A cascade cannot contain a cycle.");
    if (!isSelected(upstreamKey)) return;
    if (createsCycle()) { rejectCycle(); return; }
    const token = crypto.randomUUID();
    cascadeRequests.current.set(targetKey, { token, upstream: upstreamKey });
    await addDestination(path, label);
    if (cascadeRequests.current.get(targetKey)?.token !== token) return;
    cascadeRequests.current.delete(targetKey);
    if (!isSelected(targetKey) || !isSelected(upstreamKey)) return;
    if (createsCycle()) { rejectCycle(); return; }
    updateCascadeLinks((prev) => ({ ...prev, [targetKey]: upstream }));
  }
  async function addSource(explicitPath?: string, label?: string, automatic = false) {
    try {
      const path =
        explicitPath ??
        (await pickFolderDialog(
          zh ? "选择源素材文件夹" : "Select source folder",
          "source",
        ));
      if (!path) return;
      const key = normalize(path);
      if (!automatic) queue.invalidateSafety(zh ? "源素材已重新选择，需重新核验安全资格。" : "The source was selected again. Reverify safety eligibility.");
      if (sourcesRef.current.some((s) => normalize(s.path) === key)) return;
      // Startup discovery supplements the user's choices, including a folder
      // they have already assigned as a destination while discovery was pending.
      if (automatic && (
        sourcesRef.current.some((s) => overlaps(s.path, path)) ||
        destinationsRef.current.some((d) => overlaps(d.base_path, path))
      )) return;
      const selectedVolumeRoot = !automatic && volumes.some((volume) => normalize(volume.mount_point) === key);
      if (
        sourcesRef.current.some((s) => overlaps(s.path, path) && !(selectedVolumeRoot && contains(path, s.path))) ||
        destinationsRef.current.some(
          (d) => normalize(d.base_path) !== key && overlaps(d.base_path, path),
        )
      ) {
        setErrorBanner(
          zh
            ? "源素材不能与已选源素材或目标目录重叠。"
            : "Source folders must not overlap another source or destination.",
        );
        return;
      }
      if (!automatic) {
        setErrorBanner(null);
        removeDestination(path);
        if (selectedVolumeRoot) {
          // The user explicitly selected the root; replace its subfolder sources
          // while keeping sources on other volumes and cancelling stale scans.
          sourcesRef.current.filter((source) => contains(path, source.path)).forEach((source) => removeSource(source.path));
        }
      }
      const request = crypto.randomUUID();
      sourceRequests.current.set(key, request);
      updateSources((prev) => [
        ...prev,
        { path, label: label || labelForPath(volumes, path), info: null },
      ]);
      try {
        const info = await inspectSourcePath(path);
        if (sourceRequests.current.get(key) !== request) return;
        // Cameras can keep empty photo folders on video-only cards. They must
        // not block transferring the other automatically discovered folders.
        if (automatic && info.file_count === 0) {
          removeSource(path);
          return;
        }
        updateSources((prev) =>
          prev.map((s) =>
            normalize(s.path) === key
              ? {
                  ...s,
                  info,
                  error: info.file_count === 0
                    ? zh
                      ? "没有可传输的文件"
                      : "No files to transfer"
                    : undefined,
                }
              : s,
          ),
        );
      } catch (e) {
        if (sourceRequests.current.get(key) === request)
          updateSources((prev) =>
            prev.map((s) =>
              normalize(s.path) === key ? { ...s, error: String(e) } : s,
            ),
          );
      }
    } catch (e) {
      setErrorBanner(String(e));
    }
  }
  async function addDestination(explicitPath?: string, label?: string) {
    try {
      const path =
        explicitPath ??
        (await pickFolderDialog(
          zh ? "选择目标文件夹" : "Select destination folder",
          "destination",
        ));
      if (!path) return;
      const key = normalize(path);
      if (destinationsRef.current.some((d) => normalize(d.base_path) === key))
        return;
      if (volumeFor(volumes, path)?.is_read_only) {
        setErrorBanner(
          zh
            ? "该磁盘为只读，不能设为传输目标。"
            : "This disk is read-only and cannot be a destination.",
        );
        return;
      }
      if (
        destinationsRef.current.some((d) => overlaps(d.base_path, path)) ||
        sourcesRef.current.some(
          (s) => normalize(s.path) !== key && overlaps(s.path, path),
        )
      ) {
        setErrorBanner(
          zh
            ? "目标不能与源素材或其他目标目录重叠。"
            : "Destination folders must not overlap sources or other destinations.",
        );
        return;
      }
      setErrorBanner(null);
      removeSource(path);
      updateDestinations((prev) => [
        ...prev,
        { label: label || labelForPath(volumes, path), base_path: path },
      ]);
    } catch (e) {
      setErrorBanner(String(e));
    }
  }
  async function addTransfers() {
    if (!ready || enqueueGuard.current) return;
    enqueueGuard.current = true;
    setEnqueueing(true);
    setErrorBanner(null);
    const selectedSources = structuredClone(sources);
    const selectedDestinations = structuredClone(destinations);
    const selectedCascadeLinks = structuredClone(cascadeLinks);
    const context = structuredClone(namingCtx);
    const capture = {
      template: effectiveTemplate,
      algorithms: [...algorithms],
      verifyMode,
      enableAscMhl,
      enableHtmlReport,
      webhookUrl,
    };
    try {
      const entries: QueueInput[] = await Promise.all(
        selectedSources.map(async (s, index) => {
          const sourceContext = {
            ...context,
            card_label: s.label,
            sequence: context.sequence + index,
          };
          const outputSubfolder = await resolveTemplatePreview(
            capture.template,
            sourceContext,
          );
          if (!outputSubfolder)
            throw new Error(
              zh
                ? "归档目录不能为空，请检查命名规则。"
                : "The destination subfolder is empty. Check the naming rule.",
            );
          const config: OffloadJobConfig = {
            job_id: crypto.randomUUID(),
            source_path: s.path,
            destinations: selectedDestinations,
            naming_template: capture.template,
            naming_context: sourceContext,
            algorithms: capture.algorithms,
            verify_mode: capture.verifyMode,
            conflict_policy: "verify_or_abort",
            ignore_system_junk: true,
            generate_asc_mhl:
              capture.enableAscMhl && capture.verifyMode === "full_readback",
            export_html_report: capture.enableHtmlReport,
            export_csv_report: capture.enableHtmlReport,
            min_verified_copies_for_safe_format: 2,
            max_retries: 3,
            mobile_memory_profile: false,
            operator_name: null,
          };
          return {
            config,
            source: s.info!,
            sourceLabel: s.label,
            outputSubfolder,
            webhookUrl: capture.webhookUrl.trim() || null,
          };
        }),
      );
      const targets = new Set<string>();
      for (const entry of entries)
        for (const d of selectedDestinations) {
          const path = normalize(`${d.base_path}/${entry.outputSubfolder}`);
          if (targets.has(path))
            throw new Error(
              zh
                ? "多个源素材指向相同的归档目录。请修改素材标签，或在命名规则中加入 {card_label} / {seq}。"
                : "Multiple sources resolve to the same folder. Change the labels or add {card_label} / {seq} to the naming rule.",
            );
          targets.add(path);
        }
      if (await queue.enqueue(entries.flatMap((entry) => buildCascadeInputs(entry, selectedCascadeLinks)))) {
        setView("transfers");
        setNamingCtx((prev) => ({
          ...prev,
          sequence: prev.sequence + selectedSources.length,
        }));
      }
    } catch (e) {
      setErrorBanner(String(e));
    } finally {
      enqueueGuard.current = false;
      setEnqueueing(false);
    }
  }
  async function savePreset() {
    const preset: WorkflowPreset = {
      id: crypto.randomUUID(),
      name: namingCtx.project || "Preset",
      naming_template: effectiveTemplate,
      algorithms: [...algorithms],
      verify_mode: verifyMode,
      generate_asc_mhl: enableAscMhl,
      generate_html_report: enableHtmlReport,
      webhook_url: webhookUrl.trim() || null,
    };
    await persistPreset(preset);
    if (isTauriRuntime()) setPresets(await fetchPresets());
    else setPresets((prev) => [preset, ...prev]);
  }
  function applyPreset(p: WorkflowPreset) {
    setUseNaming(true);
    setTemplate(p.naming_template);
    setAlgorithms(p.algorithms.length ? p.algorithms : ["xxh3"]);
    if (["full_readback", "in_flight_stream", "none"].includes(p.verify_mode))
      setVerifyMode(p.verify_mode as VerifyMode);
    setEnableAscMhl(p.generate_asc_mhl);
    setEnableHtmlReport(p.generate_html_report);
    setWebhookUrl(p.webhook_url || "");
  }
  const openPath = (path: string) => {
    void openLocalPath(path).catch((e) => setErrorBanner(String(e)));
  };
  useEffect(() => {
    const keydown = (e: KeyboardEvent) => {
      if (settingsOpen || e.altKey || !(e.ctrlKey || e.metaKey))
        return;
      if (e.key === "1") {
        e.preventDefault();
        setView("disks");
      }
      if (e.key === "2") {
        e.preventDefault();
        setView("transfers");
      }
      if (e.key === ",") {
        e.preventDefault();
        setSettingsOpen(true);
      }
      if (e.key === "Enter") {
        e.preventDefault();
        void addTransfers();
      }
    };
    window.addEventListener("keydown", keydown);
    return () => window.removeEventListener("keydown", keydown);
  });
  const queuedCount = queue.items.filter((i) => i.status === "queued").length;
  const transferCount = queue.items.reduce(
    (sum, i) => sum + i.config.destinations.length,
    0,
  );
  const startDisabledReason = inspectingPaths.length
    ? zh ? "正在读取素材…" : "Scanning media…"
    : insufficientSpace
      ? zh ? "目标只读或剩余空间不足" : "Destination is read-only or full"
      : !ready
        ? zh ? "请检查源素材与归档规则" : "Check the source and naming rule"
        : undefined;
  return (
    <div className="desktop-shell">
      <div className="desktop-surface" inert={settingsOpen || undefined}>
        <HeaderBar
          zh={zh}
          onOpenSettings={() => setSettingsOpen(true)}
        />
        {errorBanner && (
          <div className="error-banner" role="alert">
            <AlertTriangle size={16} />
            <span>{errorBanner}</span>
            <button
              type="button"
              className="icon-button"
              aria-label={zh ? "关闭提示" : "Dismiss error"}
              onClick={() => setErrorBanner(null)}
            >
              <X size={16} />
            </button>
          </div>
        )}
        <main className="desktop-workspace">
          <SetupCards
            zh={zh}
            volumes={volumes}
            sources={sources}
            destinations={destinations}
            inspectingPaths={inspectingPaths}
            discoveringCameras={discoveringCameras}
            onAddSource={(p, l) => void addSource(p, l)}
            onRemoveSource={removeSource}
            onAddDestination={(p, l) => void addDestination(p, l)}
            onRemoveDestination={removeDestination}
            onRefreshVolumes={refreshSystemState}
            diskOperationsBusy={enqueueing || queue.items.some((item) => item.status === "queued" || item.status === "running")}
            cascadeLinks={cascadeLinks}
            onSetCascade={(path, upstream, label) => void setCascade(path, upstream, label)}
            onRenameVolume={(path, label) => {
              updateSources((prev) => prev.map((source) => normalize(source.path) === normalize(path) ? { ...source, label } : source));
              updateDestinations((prev) => prev.map((destination) => normalize(destination.base_path) === normalize(path) ? { ...destination, label } : destination));
            }}
            onRenameSource={(path, label) =>
              updateSources((prev) =>
                prev.map((s) =>
                  s.path === path
                    ? { ...s, label: label.trim() || basename(path) }
                    : s,
                ),
              )
            }
            centerView={view}
            onChangeView={setView}
            transferCount={transferCount}
            pendingCount={queuedCount}
            interactionDisabled={settingsOpen}
            centerContent={
              view === "transfers" ? (
                <TransferStage
                  zh={zh}
                  items={queue.items}
                  paused={queue.paused}
                  loading={queue.loading}
                  storageError={queue.storageError}
                  onReload={() => void queue.reload()}
                  onAbandon={queue.abandon}
                  onRelocate={queue.relocate}
                  onCancel={(id) => void queue.cancel(id)}
                  onRetry={queue.retry}
                  onPause={queue.pauseQueue}
                  onResume={queue.resumeQueue}
                  onClearFinished={queue.clearFinished}
                  onOpenPath={openPath}
                  getReportHtmlPath={getReportHtmlPath}
                />
              ) : undefined
            }
            footer={
              view === "disks" && sources.length > 0 && destinations.length > 0 ? (
                <div className="transfer-composer">
                  <button
                    type="button"
                    className="btn btn-primary add-transfers"
                    disabled={!ready || enqueueing}
                    title={startDisabledReason}
                    onClick={() => void addTransfers()}
                  >
                    {enqueueing && <LoaderCircle size={15} className="spin" />}
                    {enqueueing
                      ? zh ? "正在准备…" : "Preparing…"
                      : zh ? "开始传输" : "Start transfer"}
                    <ChevronRight size={15} />
                  </button>
                </div>
              ) : undefined
            }
          />
        </main>
      </div>
      {settingsOpen && (
        <PreferencesDialog
          title={zh ? "偏好设置" : "Preferences"}
          onClose={() => setSettingsOpen(false)}
          closeLabel={zh ? "关闭偏好设置" : "Close preferences"}
        >
          <SettingsView
            zh={zh}
            running={false}
            useNaming={useNaming}
            onChangeUseNaming={setUseNaming}
            template={template}
            namingCtx={namingCtx}
            resolvedPreview={settingsPreview}
            algorithms={algorithms}
            verifyMode={verifyMode}
            enableAscMhl={enableAscMhl}
            enableHtmlReport={enableHtmlReport}
            webhookUrl={webhookUrl}
            presets={presets}
            onToggleLang={() => setZh((v) => !v)}
            onChangeTemplate={(v) => {
              setUseNaming(true);
              setTemplate(v);
            }}
            onChangeNamingCtx={setNamingCtx}
            onToggleAlgorithm={(alg) =>
              setAlgorithms((prev) =>
                prev.includes(alg)
                  ? prev.length > 1
                    ? prev.filter((a) => a !== alg)
                    : prev
                  : [...prev, alg],
              )
            }
            onChangeVerifyMode={setVerifyMode}
            onChangeAscMhl={setEnableAscMhl}
            onChangeHtmlReport={setEnableHtmlReport}
            onChangeWebhookUrl={setWebhookUrl}
            onSavePreset={savePreset}
            onApplyPreset={applyPreset}
          />
        </PreferencesDialog>
      )}
    </div>
  );
}
