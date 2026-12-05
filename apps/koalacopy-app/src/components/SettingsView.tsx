import { useEffect, useRef, useState } from "react";
import {
  Check,
  FileCheck2,
  FolderTree,
  Loader2,
  LockKeyhole,
  Monitor,
  Save,
  ShieldCheck,
} from "lucide-react";
import type {
  HashAlgorithm,
  NamingContext,
  VerifyMode,
  WorkflowPreset,
} from "../types";
import { isTauriRuntime } from "../lib/api";
import "./settings.css";

const ALGORITHMS: { id: HashAlgorithm; label: string }[] = [
  { id: "xxh3", label: "XXH3" },
  { id: "xxh64", label: "XXH64" },
  { id: "xxh128", label: "XXH128" },
  { id: "md5", label: "MD5" },
  { id: "sha256", label: "SHA-256" },
];
const TEMPLATE_TOKENS = [
  "{date}",
  "{project}",
  "{day}",
  "{cam}",
  "{roll}",
  "{card_label}",
  "{seq}",
];
type SettingsTab = "verification" | "naming" | "delivery" | "interface";

interface SettingsViewProps {
  zh: boolean;
  running: boolean;
  useNaming: boolean;
  template: string;
  namingCtx: NamingContext;
  resolvedPreview: string;
  algorithms: HashAlgorithm[];
  verifyMode: VerifyMode;
  enableAscMhl: boolean;
  enableHtmlReport: boolean;
  webhookUrl: string;
  presets: WorkflowPreset[];
  onToggleLang: () => void;
  onChangeUseNaming: (enabled: boolean) => void;
  onChangeTemplate: (val: string) => void;
  onChangeNamingCtx: (ctx: NamingContext) => void;
  onToggleAlgorithm: (alg: HashAlgorithm) => void;
  onChangeVerifyMode: (mode: VerifyMode) => void;
  onChangeAscMhl: (enabled: boolean) => void;
  onChangeHtmlReport: (enabled: boolean) => void;
  onChangeWebhookUrl: (url: string) => void;
  onSavePreset: () => Promise<void> | void;
  onApplyPreset: (preset: WorkflowPreset) => void;
}

export function SettingsView({
  zh,
  running,
  useNaming,
  template,
  namingCtx,
  resolvedPreview,
  algorithms,
  verifyMode,
  enableAscMhl,
  enableHtmlReport,
  webhookUrl,
  presets,
  onToggleLang,
  onChangeUseNaming,
  onChangeTemplate,
  onChangeNamingCtx,
  onToggleAlgorithm,
  onChangeVerifyMode,
  onChangeAscMhl,
  onChangeHtmlReport,
  onChangeWebhookUrl,
  onSavePreset,
  onApplyPreset,
}: SettingsViewProps) {
  const [activeTab, setActiveTab] = useState<SettingsTab>("verification");
  const [savedFlash, setSavedFlash] = useState(false);
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);
  const scrollRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    scrollRef.current?.scrollTo({ top: 0, behavior: "instant" });
  }, [activeTab]);

  useEffect(() => {
    if (!savedFlash) return;
    const timer = window.setTimeout(() => setSavedFlash(false), 2600);
    return () => window.clearTimeout(timer);
  }, [savedFlash]);

  const handleSave = async () => {
    if (running || saving) return;
    setSaving(true);
    setSavedFlash(false);
    setSaveError(null);
    try {
      await onSavePreset();
      setSavedFlash(true);
    } catch (error) {
      setSaveError(String(error));
    } finally {
      setSaving(false);
    }
  };

  const tabs = [
    {
      id: "verification" as const,
      label: zh ? "校验" : "Verification",
      icon: ShieldCheck,
    },
    { id: "naming" as const, label: zh ? "命名" : "Naming", icon: FolderTree },
    {
      id: "delivery" as const,
      label: zh ? "交付" : "Delivery",
      icon: FileCheck2,
    },
    {
      id: "interface" as const,
      label: zh ? "界面" : "Interface",
      icon: Monitor,
    },
  ];
  const modes: { id: VerifyMode; name: string; description: string }[] = [
    {
      id: "full_readback",
      name: zh ? "完整读回校验" : "Full read-back",
      description: zh
        ? "拷贝时核对已有源 MHL，独立读回源与目标文件，核对每一份备份。"
        : "Check existing source MHL hashes while copying, then independently read back source and destination files.",
    },
    {
      id: "in_flight_stream",
      name: zh ? "流式校验" : "In-flight checksum",
      description: zh
        ? "拷贝时比较源与写入流校验值，并核对已有源 MHL；不额外读回源或目标，不生成 ASC MHL。"
        : "Compare source and write-stream checksums and existing source MHL hashes while copying. No extra source or destination read-back; no ASC MHL generation.",
    },
    {
      id: "none",
      name: zh ? "仅拷贝" : "Copy only",
      description: zh
        ? "跳过完整性校验，不能确认源卡格式化资格。"
        : "Skip integrity checks. Safe-to-format cannot be confirmed.",
    },
  ];

  return (
    <section
      className="settings-view"
      aria-label={zh ? "偏好设置" : "Preferences"}
    >
      <div
        className="settings-tabs"
        role="tablist"
        aria-label={zh ? "设置分类" : "Settings categories"}
      >
        {tabs.map((tab, index) => (
          <button
            key={tab.id}
            id={`settings-tab-${tab.id}`}
            type="button"
            role="tab"
            aria-selected={activeTab === tab.id}
            aria-controls="settings-content-panel"
            tabIndex={activeTab === tab.id ? 0 : -1}
            onClick={() => setActiveTab(tab.id)}
            onKeyDown={(event) => {
              let next = index;
              if (event.key === "ArrowRight") next = (index + 1) % tabs.length;
              else if (event.key === "ArrowLeft")
                next = (index + tabs.length - 1) % tabs.length;
              else if (event.key === "Home") next = 0;
              else if (event.key === "End") next = tabs.length - 1;
              else return;
              event.preventDefault();
              setActiveTab(tabs[next].id);
              document.getElementById(`settings-tab-${tabs[next].id}`)?.focus();
            }}
          >
            <tab.icon size={23} strokeWidth={1.6} />
            <span>{tab.label}</span>
          </button>
        ))}
      </div>

      <div ref={scrollRef} className="settings-scroll">
        {running && (
          <p className="settings-running-note" role="status">
            <LockKeyhole size={13} />
            <span>
              {zh
                ? "任务进行中，工作流设置已锁定。"
                : "Workflow settings are locked during an active job."}
            </span>
          </p>
        )}
        <div
          className="settings-form"
          role="tabpanel"
          id="settings-content-panel"
          aria-labelledby={`settings-tab-${activeTab}`}
          tabIndex={0}
        >
          {activeTab === "verification" && (
            <>
              <div className="settings-preference-group">
                <div
                  className="settings-group-label"
                  id="settings-verify-label"
                >
                  {zh ? "校验方式：" : "Verification:"}
                </div>
                <fieldset
                  className="settings-control-group settings-mode-list"
                  disabled={running}
                  aria-labelledby="settings-verify-label"
                >
                  {modes.map((mode) => (
                    <label key={mode.id} className="settings-radio-option">
                      <input
                        type="radio"
                        name="verification-mode"
                        value={mode.id}
                        checked={verifyMode === mode.id}
                        onChange={() => onChangeVerifyMode(mode.id)}
                      />
                      <span>
                        <span className="settings-option-title">
                          {mode.name}
                          {mode.id === "full_readback" && (
                            <small>{zh ? "（推荐）" : " (recommended)"}</small>
                          )}
                        </span>
                        <span className="settings-description">
                          {mode.description}
                        </span>
                      </span>
                    </label>
                  ))}
                </fieldset>
              </div>
              <div className="settings-preference-group">
                <div
                  className="settings-group-label"
                  id="settings-algorithm-label"
                >
                  {zh ? "校验算法：" : "Algorithms:"}
                </div>
                <div className="settings-control-group">
                  <div
                    className="settings-algorithms"
                    role="group"
                    aria-labelledby="settings-algorithm-label"
                  >
                    {ALGORITHMS.map((algorithm) => (
                      <label key={algorithm.id} className="settings-checkbox">
                        <input
                          type="checkbox"
                          checked={algorithms.includes(algorithm.id)}
                          disabled={
                            running ||
                            (algorithms.includes(algorithm.id) &&
                              algorithms.length === 1)
                          }
                          onChange={() => onToggleAlgorithm(algorithm.id)}
                        />
                        <span>{algorithm.label}</span>
                      </label>
                    ))}
                  </div>
                  <p className="settings-description">
                    {zh
                      ? "至少保留一项。XXH3 为默认算法，可按交付要求启用多种。"
                      : "Select at least one. XXH3 is the default; add algorithms as required for delivery."}
                  </p>
                </div>
              </div>
            </>
          )}

          {activeTab === "naming" && (
            <>
              <div className="settings-preference-group">
                <span className="settings-group-label">
                  {zh ? "归档命名：" : "Folder naming:"}
                </span>
                <label className="settings-check-option">
                  <input
                    type="checkbox"
                    checked={useNaming}
                    disabled={running}
                    onChange={(event) => onChangeUseNaming(event.target.checked)}
                  />
                  <span>
                    <span className="settings-option-title">
                      {zh ? "使用归档规则" : "Use naming rules"}
                    </span>
                    <span className="settings-description">
                      {useNaming
                        ? zh
                          ? "按下方规则创建目标子目录。"
                          : "Create destination subfolders using the template below."
                        : zh
                          ? "默认以素材标签创建目标文件夹。"
                          : "Destination folders use the source label by default."}
                    </span>
                  </span>
                </label>
              </div>
              <div className="settings-preference-group settings-naming-group">
                <label
                  className="settings-group-label"
                  htmlFor="settings-naming-template"
                >
                  {zh ? "子目录规则：" : "Folder template:"}
                </label>
                <div className="settings-control-group">
                  <input
                    id="settings-naming-template"
                    className="settings-input settings-mono"
                    value={template}
                    disabled={running}
                    onChange={(event) => onChangeTemplate(event.target.value)}
                    spellCheck={false}
                    placeholder="{date}_{project}/{cam}_{roll}"
                  />
                  <div
                    className="settings-tokens"
                    aria-label={zh ? "命名变量" : "Template variables"}
                  >
                    {TEMPLATE_TOKENS.map((token) => (
                      <button
                        key={token}
                        type="button"
                        disabled={running}
                        onClick={() => onChangeTemplate(template + token)}
                        title={
                          zh
                            ? `添加 ${token} 至规则末尾`
                            : `Append ${token} to the template`
                        }
                      >
                        {token}
                      </button>
                    ))}
                  </div>
                  <p className="settings-description">
                    {zh
                      ? "点击变量添加到规则末尾。各备份位置使用相同结构。"
                      : "Click a variable to append it. All destinations use the same structure."}
                  </p>
                </div>
                <label
                  className="settings-group-label"
                  htmlFor="settings-naming-day"
                >
                  {zh ? "拍摄日：" : "Shoot day:"}
                </label>
                <input
                  id="settings-naming-day"
                  className="settings-input settings-short-input"
                  value={namingCtx.day}
                  disabled={running}
                  onChange={(event) =>
                    onChangeNamingCtx({ ...namingCtx, day: event.target.value })
                  }
                  placeholder="Day01"
                />
                <label
                  className="settings-group-label"
                  htmlFor="settings-naming-camera"
                >
                  {zh ? "机位：" : "Camera:"}
                </label>
                <input
                  id="settings-naming-camera"
                  className="settings-input settings-short-input"
                  value={namingCtx.cam}
                  disabled={running}
                  onChange={(event) =>
                    onChangeNamingCtx({ ...namingCtx, cam: event.target.value })
                  }
                  placeholder="CamA"
                />
              </div>
              <div className="settings-preference-group settings-preview-group">
                <span className="settings-group-label">
                  {useNaming
                    ? zh ? "路径预览：" : "Path preview:"
                    : zh ? "规则预览：" : "Template preview:"}
                </span>
                <div className="settings-path-preview">
                  <span>{zh ? "目标位置 /" : "Destination /"}</span>
                  <code>
                    {resolvedPreview ||
                      (zh ? "等待输入命名规则" : "Enter a naming template")}
                  </code>
                </div>
              </div>
            </>
          )}

          {activeTab === "delivery" && (
            <>
              <div className="settings-preference-group">
                <span className="settings-group-label">
                  {zh ? "交接文件：" : "Handoff files:"}
                </span>
                <div className="settings-control-group settings-delivery-options">
                  <label className="settings-check-option">
                    <input
                      type="checkbox"
                      checked={enableAscMhl && verifyMode === "full_readback"}
                      disabled={running || verifyMode !== "full_readback"}
                      onChange={(event) => onChangeAscMhl(event.target.checked)}
                    />
                    <span>
                      <span className="settings-option-title">
                        {zh
                          ? "生成 ASC MHL 2.0 清单"
                          : "Generate ASC MHL 2.0 manifests"}
                      </span>
                      <span className="settings-description">
                        {verifyMode !== "full_readback"
                          ? zh
                            ? "生成 ASC MHL 需要完整读回校验；切回完整读回后沿用原开关设置。"
                            : "ASC MHL requires full read-back verification. Switching back restores your saved preference."
                          : zh
                            ? "记录文件校验值与素材保管链。"
                            : "Record file checksums and the chain of custody."}
                      </span>
                    </span>
                  </label>
                  <label className="settings-check-option">
                    <input
                      type="checkbox"
                      checked={enableHtmlReport}
                      disabled={running}
                      onChange={(event) =>
                        onChangeHtmlReport(event.target.checked)
                      }
                    />
                    <span>
                      <span className="settings-option-title">
                        {zh ? "导出备份报告" : "Export backup reports"}
                      </span>
                      <span className="settings-description">
                        {zh
                          ? "在每个备份目录保存 HTML 与 CSV 报告。"
                          : "Save HTML and CSV reports in each destination."}
                      </span>
                    </span>
                  </label>
                </div>
              </div>
              <div className="settings-preference-group">
                <label
                  className="settings-group-label"
                  htmlFor="settings-webhook"
                >
                  {zh ? "完成通知：" : "Notifications:"}
                </label>
                <div className="settings-control-group">
                  <input
                    id="settings-webhook"
                    className="settings-input settings-mono"
                    type="url"
                    value={webhookUrl}
                    disabled={running}
                    onChange={(event) => onChangeWebhookUrl(event.target.value)}
                    placeholder="https://…"
                    spellCheck={false}
                    autoComplete="off"
                    aria-label={
                      zh ? "完成通知 Webhook URL" : "Completion webhook URL"
                    }
                  />
                  <p className="settings-description">
                    {zh
                      ? "填入飞书、钉钉、企业微信或 Bark 的 Webhook。留空关闭通知。"
                      : "Enter a Lark, DingTalk, WeCom or Bark webhook. Leave empty to disable alerts."}
                  </p>
                </div>
              </div>
            </>
          )}

          {activeTab === "interface" && (
            <>
              <div className="settings-preference-group settings-interface-group">
                <label
                  className="settings-group-label"
                  htmlFor="settings-language"
                >
                  {zh ? "界面语言：" : "Language:"}
                </label>
                <select
                  id="settings-language"
                  className="settings-input settings-short-input"
                  value={zh ? "zh" : "en"}
                  onChange={(event) => {
                    if ((event.target.value === "zh") !== zh) onToggleLang();
                  }}
                >
                  <option value="zh">简体中文</option>
                  <option value="en">English</option>
                </select>
              </div>
            </>
          )}
        </div>
        <p className="settings-help">
          {isTauriRuntime()
            ? zh
              ? "工作流设置会应用于下一次任务。"
              : "Workflow settings apply to the next job."
            : zh
              ? "浏览器演示：预设仅保留当前会话，刷新页面后清除。"
              : "Browser demo: presets are kept for this session and reset on refresh."}
        </p>
      </div>

      <footer className="settings-preset-footer">
        {saveError && (
          <p className="settings-error" role="alert">
            {zh ? "预设保存失败：" : "Could not save preset: "}
            {saveError}
          </p>
        )}
        <div className="settings-preset-row">
          <label htmlFor="settings-preset">
            {zh ? "工作流预设：" : "Workflow preset:"}
          </label>
          <select
            id="settings-preset"
            className="settings-input"
            disabled={running || presets.length === 0}
            value=""
            onChange={(event) => {
              const preset = presets.find(
                (item) => item.id === event.target.value,
              );
              if (preset) onApplyPreset(preset);
            }}
          >
            <option value="">
              {presets.length
                ? zh
                  ? "载入预设…"
                  : "Load preset…"
                : zh
                  ? "暂无预设"
                  : "No saved presets"}
            </option>
            {presets.map((preset) => (
              <option key={preset.id} value={preset.id}>
                {preset.name}
              </option>
            ))}
          </select>
          <button
            type="button"
            className="btn btn-primary settings-save-button"
            disabled={running || saving}
            onClick={() => void handleSave()}
          >
            {saving ? (
              <Loader2 size={13} className="settings-spinner" />
            ) : savedFlash ? (
              <Check size={13} />
            ) : (
              <Save size={13} />
            )}
            <span aria-live="polite">
              {saving
                ? zh
                  ? "保存中"
                  : "Saving"
                : savedFlash
                  ? zh
                    ? "已保存"
                    : "Saved"
                  : zh
                    ? "保存当前设置"
                    : "Save current"}
            </span>
          </button>
        </div>
      </footer>
    </section>
  );
}
