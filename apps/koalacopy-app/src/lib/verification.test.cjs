"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const ts = require("../../node_modules/typescript");
const { validSafetyReport, validPartitionLayout } = require("./safetyFixture.cjs");

function load(relative, imports = {}, globals = {}) {
  const compiled = ts.transpileModule(fs.readFileSync(path.join(__dirname, relative), "utf8"), {
    compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS, jsx: ts.JsxEmit.ReactJSX },
    reportDiagnostics: true,
  });
  assert.equal(compiled.diagnostics.filter((item) => item.category === ts.DiagnosticCategory.Error).length, 0);
  const exports = {};
  vm.runInNewContext(compiled.outputText, {
    exports, structuredClone, Error, DOMException,
    require: (id) => {
      if (Object.hasOwn(imports, id)) return imports[id];
      throw new Error(`Unexpected import: ${id}`);
    },
    ...globals,
  }, { filename: relative });
  return exports;
}

const verification = load("verification.ts");
const progress = load("progress.ts");
const { verificationPresentation, hasCurrentSafetyDecision, safeFormatDescription } = verification;

test("read-back completion remains distinct from whole-card format eligibility", () => {
  const report = { verification_status: "readback_verified", safe_to_format: false,
    safe_format_reasons: ["尚未确认整卡素材范围完整"] };
  assert.equal(verificationPresentation(report.verification_status, true, true).label, "所选范围读回通过");
  assert.equal(verificationPresentation(report.verification_status, true, true).tone, "readback");
  assert.equal(hasCurrentSafetyDecision(report), false);
  assert.match(safeFormatDescription(report, true), /尚未确认整卡/);
});

test("verification labels distinguish copy, stream, buffered fallback, failure and legacy evidence", () => {
  assert.equal(verificationPresentation("not_verified", false, true).label, "复制完成 · 未校验");
  assert.equal(verificationPresentation("stream_verified", false, true).label, "流式检查通过（未读回目标）");
  assert.match(verificationPresentation("readback_verified", false, true).label, /缓冲读取回退/);
  assert.match(verificationPresentation("readback_verified", undefined, true).label, /缓存策略未记录/);
  assert.equal(verificationPresentation("failed", true, true).tone, "stopped");
  for (const value of [undefined, null, "VERIFIED", "unknown_future_status"])
    assert.equal(verificationPresentation(value, true, true).label, "历史结果 · 待复核");
});

test("a true flag without complete versioned evidence cannot establish format eligibility", () => {
  const legacy = { safe_to_format: true, verify_mode: "full_readback", destinations: [{ status: "VERIFIED" }] };
  assert.equal(hasCurrentSafetyDecision(legacy), false);
  assert.match(safeFormatDescription(legacy, true), /历史报告/);
  const current = { ...legacy, verification_status: "readback_verified", safe_format_reasons: [] };
  assert.equal(hasCurrentSafetyDecision(current), false);
  assert.doesNotMatch(safeFormatDescription(current, true), /可安全格式化/);
  assert.equal(hasCurrentSafetyDecision({ ...current, safe_format_reasons: ["未满足策略"] }), false);
  assert.equal(hasCurrentSafetyDecision({ ...current, is_demo: true }), false);
  assert.equal(verificationPresentation("readback_verified", true, true, true).label, "演示完成 · 未执行真实校验");
});

test("only a matching live native attempt with full policy-v1 evidence receives a time-bounded safety label", () => {
  const report = validSafetyReport();
  const current = { live: true, jobId: report.job_id };
  assert.deepEqual(Array.from(verification.safetyEvidenceReasons(report, true)), []);
  assert.equal(hasCurrentSafetyDecision(report, current), true);
  assert.match(safeFormatDescription(report, true, current), /截至 .* 满足整卡安全条件/);
  for (const context of [undefined, { live: false, jobId: report.job_id }, { live: true, jobId: "other" }])
    assert.equal(hasCurrentSafetyDecision(report, context), false);
  assert.equal(hasCurrentSafetyDecision({ ...report, is_demo: true }, current), false);
  assert.doesNotMatch(safeFormatDescription(report, true), /截至 .* 满足整卡安全条件/);
  const unmet = { ...report, safe_to_format: false, safety_decision: { ...report.safety_decision, eligible: false, reasons: ["Need another independent copy"] } };
  assert.match(safeFormatDescription(unmet, true, { live: false, jobId: unmet.job_id }), /尚未确认整卡/);
  assert.doesNotMatch(safeFormatDescription(unmet, true, { live: false, jobId: unmet.job_id }), /上次安全判定/);
});

test("source partition scope needs complete bound repeat-query proof; target layout is not required", () => {
  const report = validSafetyReport();
  const context = { live: true, jobId: report.job_id };
  for (const target of report.safety_decision.destinations) delete target.device.partition_layout;
  assert.equal(hasCurrentSafetyDecision(report, context), true);
  const mutations = [
    layout => delete layout.status,
    layout => layout.status = "permission_denied",
    layout => layout.method = "unverified_fallback",
    layout => layout.partition_style = "raw",
    layout => layout.complete = false,
    layout => layout.single_data_partition = false,
    layout => layout.checked_twice = false,
    layout => layout.binding_verified = false,
    layout => layout.partition_count = 2,
    layout => layout.partition_slots = 0,
    layout => layout.partition_slots = 1,
    layout => layout.partitions.push(structuredClone(layout.partitions[0])),
    layout => layout.partitions[0] = null,
    layout => layout.matched_partition_number = 0,
    layout => layout.matched_partition_number = 2,
    layout => layout.volume_offset_bytes++,
    layout => layout.volume_length_bytes--,
    layout => layout.disk_size_bytes = layout.volume_length_bytes,
    layout => layout.disk_size_bytes = Number.MAX_SAFE_INTEGER + 1,
    layout => layout.layout_fingerprint = "legacy",
    layout => layout.error_code = 5,
    layout => layout.reason = "stale query warning",
    layout => layout.partitions[0].kind = "unknown",
    layout => layout.partitions[0].hidden = true,
    layout => layout.partitions[0].service = true,
    layout => layout.partitions[0].boot = true,
    layout => layout.partitions[0].rewrite_partition = true,
    layout => layout.partitions[0].mbr_type = 0x42,
    layout => layout.partitions[0].gpt_type = "unexpected",
  ];
  for (const mutate of mutations) {
    report.source_scope_evidence.source_device.partition_layout = validPartitionLayout();
    mutate(report.source_scope_evidence.source_device.partition_layout);
    assert.equal(hasCurrentSafetyDecision(report, context), false, mutate.toString());
  }
  delete report.source_scope_evidence.source_device.partition_layout;
  assert.equal(hasCurrentSafetyDecision(report, context), false);
  assert.match(verification.safetyEvidenceReasons(report, true).join(" "), /完整分区布局证据/);
  const gpt = validPartitionLayout();
  gpt.partition_style = "gpt"; gpt.partition_slots = 1;
  Object.assign(gpt.partitions[0], { mbr_type: null, gpt_type: "ebd0a0a2-b9e5-4433-87c0-68b6b72699c7",
    gpt_partition_id: "11111111-2222-3333-4444-555555555555", gpt_attributes: 0 });
  assert.equal(verification.hasConfirmedSinglePartition(gpt), true);
  for (const patch of [{ gpt_attributes: 1 }, { gpt_attributes: null }, { gpt_partition_id: "00000000-0000-0000-0000-000000000000" },
    { gpt_type: "c12a7328-f81f-11d2-ba4b-00a0c93ec93b" }, { mbr_type: 7 }])
    assert.equal(verification.hasConfirmedSinglePartition({ ...gpt, partitions: [{ ...gpt.partitions[0], ...patch }] }), false);
});

test("partition presentation separates complete layout, multiple partitions and actionable query failures", () => {
  const success = verification.partitionLayoutPresentation(validPartitionLayout(), true);
  assert.equal(success.confirmedScope, true);
  assert.match(success.action, /这只确认分区范围/);
  const multiple = validPartitionLayout(); multiple.partition_count = 2; multiple.single_data_partition = false;
  const multi = verification.partitionLayoutPresentation(multiple, true);
  assert.equal(multi.confirmedScope, false);
  assert.match(multi.detail, /2 个分区/);
  assert.match(multi.action, /保留源介质/);
  const labels = { permission_denied: /权限不足/, unavailable: /暂时无法查询/, unsupported: /暂不支持/,
    changed: /已变化/, invalid: /证据异常/ };
  for (const [status, label] of Object.entries(labels)) {
    const state = verification.partitionLayoutPresentation({ ...validPartitionLayout(), status }, true);
    assert.equal(state.confirmedScope, false);
    assert.match(state.label, label);
    assert.doesNotMatch(state.action, /以管理员|自动提权|忽略错误/);
    if (status !== "unsupported") assert.match(state.action, /移除并重新添加/);
  }
  for (const layout of [null, undefined, { status: "future_provider" }])
    assert.equal(verification.partitionLayoutPresentation(layout, true).confirmedScope, false);
});

test("partition proof enforces the bounded table and sector-aligned matching volume extent", () => {
  const atLimit = validPartitionLayout(); atLimit.partition_slots = 4096;
  assert.equal(verification.hasConfirmedSinglePartition(atLimit), true);
  const beyondLimit = validPartitionLayout(); beyondLimit.partition_slots = 4100;
  assert.equal(verification.hasConfirmedSinglePartition(beyondLimit), false);
  for (const field of ["offset_bytes", "size_bytes"]) {
    const layout = validPartitionLayout();
    layout.partitions[0][field]++;
    layout[field === "offset_bytes" ? "volume_offset_bytes" : "volume_length_bytes"]++;
    assert.equal(verification.hasConfirmedSinglePartition(layout), false, field);
    const report = validSafetyReport(); report.source_scope_evidence.source_device.partition_layout = layout;
    assert.equal(hasCurrentSafetyDecision(report, { live: true, jobId: report.job_id }), false, field);
  }
});

function mountSourceCards(source, overrides = {}, apiOverrides = {}) {
  const jsx = (type, props) => ({ type, props });
  const slots = [];
  let cursor = 0, tree;
  const { SetupCards } = load("../components/SetupCards.tsx", {
    react: {
      useState(initial) {
        const index = cursor++;
        if (!slots[index]) slots[index] = { value: typeof initial === "function" ? initial() : initial };
        return [slots[index].value, update => {
          slots[index].value = typeof update === "function" ? update(slots[index].value) : update;
        }];
      },
      useEffect: () => {}, useRef: initial => ({ current: initial }),
    },
    "react/jsx-runtime": { jsx, jsxs: jsx }, "react-dom": { createPortal: node => node }, "lucide-react": {},
    "../lib/api": { formatBytes: String, ...apiOverrides },
    "../lib/storagePath": load("storagePath.ts"),
    "../lib/verification": verification, "./DiskIcon": { DiskIcon: "DiskIcon", diskIdentityLabel: () => "Card" },
    "./DiskContextMenu": { DiskContextMenu: "DiskContextMenu" },
    "./DiskActionDialog": { DiskActionDialog: "DiskActionDialog" }, "./disks.css": {},
  });
  const props = { zh: true, volumes: [], sources: [source], destinations: [], inspectingPaths: [],
    centerView: "disks", transferCount: 0, pendingCount: 0, ...overrides };
  function render() { cursor = 0; tree = SetupCards(props); }
  render();
  return {
    get tree() { return tree; },
    get dialog() { return findNode(tree, node => node.type === "DiskActionDialog"); },
    render,
    async flush() { await new Promise(resolve => setImmediate(resolve)); render(); },
    openMenu() {
      const more = findNode(tree, node => node.props?.className === "disk-more");
      more.props.onClick({ stopPropagation() {}, currentTarget: {
        getBoundingClientRect: () => ({ right: 200, bottom: 100 }), focus() {},
      } });
      render();
      return findNode(tree, node => node.type === "DiskContextMenu");
    },
  };
}

test("source cards omit MHL and scope status while the source-info menu retains partition evidence", () => {
  const report = validSafetyReport();
  const source = { path: "E:/", label: "A001", info: { path: "E:/", file_count: 1, total_bytes: 10,
    source_scope_evidence: report.source_scope_evidence,
    mhl_inspection: { status: "invalid" }, mhl_error: "Legacy MHL failure must not appear on cards" } };
  const app = mountSourceCards(source);
  assert.doesNotMatch(textContent(app.tree), /MHL|分区|范围|扫描失败/);
  assert.equal(findNode(app.tree, node => node.props?.role === "alert"), undefined);
  assert.equal(findNode(app.tree, node => /MHL/.test(node.props?.["aria-label"] || "")), undefined);

  app.openMenu().props.onAction("source-info");
  app.render();
  assert.equal(app.dialog.props.state.kind, "source-info");
  assert.match(textContent(app.dialog), /分区范围已确认/);
  assert.match(textContent(app.dialog), /这只确认分区范围/);
  assert.doesNotMatch(textContent(app.dialog), /MHL|可安全格式化|满足整卡安全条件/);
  source.info.source_scope_evidence.source_device.partition_layout = { ...validPartitionLayout(),
    status: "permission_denied", reason: "Device layout access denied", error_code: 5 };
  app.render();
  const failedText = textContent(app.dialog);
  assert.match(failedText, /分区布局查询权限不足/);
  assert.match(failedText, /Device layout access denied/);
  assert.match(failedText, /系统错误码：\s*5/);
  assert.match(failedText, /移除并重新添加该源/);
  assert.doesNotMatch(failedText, /扫描失败|可安全格式化/);
  app.dialog.props.onClose(); app.render();
  assert.doesNotMatch(textContent(app.tree), /分区|范围|Device layout access denied/);
});

test("directory sources offer whole-volume selection only inside source info", () => {
  const report = validSafetyReport();
  const source = { path: "E:/DCIM", label: "A001", info: { path: "E:/DCIM", file_count: 1, total_bytes: 10,
    source_scope_evidence: { ...report.source_scope_evidence, kind: "directory", root_path: "E:/DCIM" } } };
  const added = [];
  const app = mountSourceCards(source, {
    volumes: [{ mount_point: "E:/", name: "Camera Card", total_bytes: 100, available_bytes: 90 }],
    onAddSource: (...args) => added.push(args),
  });
  assert.doesNotMatch(textContent(app.tree), /目录范围|非整卡|改用整卷/);
  app.openMenu().props.onAction("source-info"); app.render();
  assert.match(textContent(app.dialog), /目录范围 · 非整卡/);
  const wholeVolume = findNode(app.dialog, node => node.type === "button" && textContent(node) === "改用整卷根目录");
  assert.equal(wholeVolume.props.disabled, false);
  wholeVolume.props.onClick(); app.render();
  assert.deepEqual(added, [["E:/", "Camera Card"]]);
  assert.equal(app.dialog, undefined);
  assert.doesNotMatch(textContent(app.tree), /目录范围|改用整卷/);
});

test("the independent MHL menu action still verifies media and opens its result dialog", async () => {
  const calls = [];
  const result = { reports: [], errors: [] };
  const app = mountSourceCards({ path: "E:/", label: "A001", info: { path: "E:/", file_count: 1, total_bytes: 10 } }, {}, {
    verifyDiskMhl: async selected => { calls.push(selected); return result; },
  });
  assert.deepEqual(calls, []);
  app.openMenu().props.onAction("verify-disk"); app.render();
  assert.equal(app.dialog.props.state.kind, "verify");
  assert.equal(app.dialog.props.state.busy, true);
  await app.flush();
  assert.deepEqual(calls, ["E:/"]);
  assert.equal(app.dialog.props.state.kind, "verify");
  assert.equal(app.dialog.props.state.result, result);
});

test("directory scope, duplicate physical devices, cloud, unknown identity and buffered evidence cannot qualify", () => {
  const mutations = [
    report => report.source_scope_evidence.kind = "directory",
    report => report.source_scope_evidence.kind = "single_file",
    report => report.source_scope_evidence.complete_inventory = false,
    report => report.source_scope_evidence.final_source_rechecked = false,
    report => report.source_scope_evidence.source_device.whole_device_volume = false,
    report => report.source_scope_evidence.source_device.is_system = true,
    report => report.source_scope_evidence.scan_errors.push("unreadable"),
    report => report.safety_decision.destinations[1].device.physical_device_ids = ["copy-0"],
    report => report.safety_decision.destinations[1].device.physical_device_ids = ["source"],
    report => report.safety_decision.destinations[1].device.classification = "cloud",
    report => report.safety_decision.destinations[1].device.classification = "unknown",
    report => report.files[0].destinations[1].cache_method = "buffered_readback",
    report => report.files[0].destinations[1].cache_method = "posix_fadvise_dontneed_advisory",
    report => report.files[0].destinations[1].cache_method = "apple_f_nocache",
    report => report.files[0].destinations[1].verification_method = "source_stream_hash",
    report => report.files[0].destinations[1].cache_bypassed = false,
    report => report.files[0].destinations[1].job_id = "historical-attempt",
    report => report.files[0].destinations[1].hashes.xxh3 = "different",
    report => report.files[0].destinations[1].verified_at = "2026-12-04T04:00:00Z",
    report => report.destinations[1].outcome = "partial_success",
    report => report.safety_decision.required_copies = 1,
    report => report.safety_decision.policy_version = 2,
    report => report.safety_decision.historical = true,
    report => report.safety_decision.local_evidence_persisted = false,
    report => report.safety_decision.source_mhl_status = "unsupported",
    report => delete report.safety_decision.required_mhl,
    report => report.safety_decision.destinations[1].mhl_status = "invalid",
    report => report.files = [],
  ];
  for (const mutate of mutations) {
    const report = validSafetyReport(); mutate(report);
    assert.equal(hasCurrentSafetyDecision(report, { live: true, jobId: report.job_id }), false, mutate.toString());
    assert.ok(verification.safetyEvidenceReasons(report, true).length, mutate.toString());
  }
  const duplicate = validSafetyReport();
  duplicate.safety_decision.destinations[1].device.physical_device_ids = ["copy-0"];
  assert.equal(verification.assessSafetyEvidence(duplicate, true).independentCopies, 1);
  assert.match(verification.sourceScopeLabel({ kind: "directory" }, true), /目录范围 · 非整卡/);
});

test("MHL success requires explicit supported strict evidence and a nonempty file check", () => {
  const valid = { checked_files: 1, mismatches: [], validation_policy_version: 1,
    strict_validation_passed: true, chain_generations: 2, scope: "tracked_files", cache_bypassed: false };
  assert.equal(verification.mhlVerificationPassed(valid), true);
  for (const invalid of [{ checked_files: 1, mismatches: [] }, { ...valid, checked_files: 0 },
    { ...valid, validation_policy_version: 2 }, { ...valid, strict_validation_passed: false },
    { ...valid, scope: "unknown" }, { ...valid, chain_generations: 0 },
    { ...valid, mismatches: [{ rel_path: "clip", reason: "Unsupported algorithm or chain/path failure" }] }])
    assert.equal(verification.mhlVerificationPassed(invalid), false);
});

function aliasReport(aliasSets) {
  const report = validSafetyReport();
  const target = report.destinations[0], evidence = report.files[0].destinations[0], proof = report.safety_decision.destinations[0];
  report.destinations = aliasSets.map((_, index) => ({ ...structuredClone(target), label: `Target ${index}`,
    resolved_path: `${String.fromCharCode(70 + index)}:/Backup` }));
  report.files[0].destinations = aliasSets.map((_, index) => ({ ...structuredClone(evidence),
    destination_path: `${String.fromCharCode(70 + index)}:/Backup/clip.mov`, destination_identity: `file-${index}` }));
  report.safety_decision.destinations = aliasSets.map((ids, index) => ({ ...structuredClone(proof), destination_index: index,
    device: { ...structuredClone(proof.device), physical_device_ids: ids, volume_id: `volume-${index}`, identity_method: "test_alias_graph" } }));
  report.safety_decision.independent_verified_copies = aliasSets.length;
  return report;
}

test("USB bridge and direct NVMe aliases are merged transitively before counting even through an uncounted target", () => {
  const report = aliasReport([["usb:reader-1"], ["usb:reader-1", "nvme:controller-1"], ["nvme:controller-1"]]);
  report.safety_decision.destinations[1].counts_as_independent = false;
  report.safety_decision.independent_verified_copies = 2; // Deliberately incorrect pairwise-only result.
  const permutations = [[0,1,2], [0,2,1], [1,0,2], [1,2,0], [2,0,1], [2,1,0]];
  for (const order of permutations) {
    const reordered = structuredClone(report);
    reordered.destinations = order.map(index => report.destinations[index]);
    reordered.files[0].destinations = order.map(index => report.files[0].destinations[index]);
    reordered.safety_decision.destinations = order.map((old, index) => ({ ...report.safety_decision.destinations[old], destination_index: index }));
    assert.equal(verification.assessSafetyEvidence(reordered, true).independentCopies, 1, `order ${order}`);
    assert.equal(hasCurrentSafetyDecision(reordered, { live: true, jobId: reordered.job_id }), false);
    const devices = reordered.safety_decision.destinations.map(item => item.device);
    const groups = verification.physicalDeviceGroups(devices);
    assert.equal(groups.get("usb:reader-1"), groups.get("nvme:controller-1"));
  }
});

test("source aliases propagate through failed or unknown targets and prevent indirect source-device copies", () => {
  for (const bridgeKind of ["failed", "unknown"]) {
    const report = aliasReport([["nvme:media-1"], ["source", "nvme:media-1"], ["usb:reader-2"]]);
    report.safety_decision.destinations[1].counts_as_independent = false;
    report.safety_decision.destinations[1].independent_of_source = false;
    report.safety_decision.independent_verified_copies = 2;
    if (bridgeKind === "unknown") report.safety_decision.destinations[1].device.classification = "unknown";
    else {
      report.destinations[1].outcome = "failed";
      report.files[0].destinations[1].outcome = "failed";
      report.safety_decision.destinations[1].complete_verified_copy = false;
    }
    assert.equal(verification.assessSafetyEvidence(report, true).independentCopies, 1);
    assert.equal(hasCurrentSafetyDecision(report, { live: true, jobId: report.job_id }), false);
    assert.ok(verification.safetyEvidenceReasons(report, true).some(reason => reason.includes("源外独立性")));
  }
});

test("distinct multi-alias devices still qualify and canonical groups do not depend on alias order", () => {
  const report = aliasReport([["usb:reader-a", "naa:media-a"], ["nvme:controller-b", "eui:media-b"]]);
  assert.equal(hasCurrentSafetyDecision(report, { live: true, jobId: report.job_id }), true);
  const devices = report.safety_decision.destinations.map(item => item.device);
  const first = verification.physicalDeviceGroups(devices);
  const reverse = verification.physicalDeviceGroups(devices.toReversed().map(device => ({ ...device, physical_device_ids: device.physical_device_ids.toReversed() })));
  assert.deepEqual([...first].sort(), [...reverse].sort());
  assert.notEqual(first.get("naa:media-a"), first.get("eui:media-b"));
});

function textContent(node) {
  if (node == null || typeof node === "boolean") return "";
  if (Array.isArray(node)) return node.map(textContent).join(" ");
  if (typeof node === "string" || typeof node === "number") return String(node);
  return textContent(node.props?.children);
}

function findNode(node, predicate) {
  if (Array.isArray(node)) {
    for (const child of node) { const found = findNode(child, predicate); if (found) return found; }
  } else if (node && typeof node === "object") {
    if (predicate(node)) return node;
    return findNode(node.props?.children, predicate);
  }
}

test("MHL setting explains its read-back requirement and is disabled for stream and copy-only modes", () => {
  const jsx = (type, props) => ({ type, props });
  const { SettingsView } = load("../components/SettingsView.tsx", {
    "react": { useState: (initial) => [initial === "verification" ? "delivery" : initial, () => {}],
      useEffect: () => {}, useRef: () => ({ current: null }) },
    "react/jsx-runtime": { jsx, jsxs: jsx },
    "lucide-react": {}, "../lib/api": { isTauriRuntime: () => true }, "./settings.css": {},
  });
  for (const mode of ["in_flight_stream", "none", "full_readback"]) {
    const tree = SettingsView({ zh: true, running: false, verifyMode: mode,
      enableAscMhl: true, enableHtmlReport: false, presets: [], webhookUrl: "" });
    const toggle = findNode(tree, (node) => node.type === "input" && node.props.type === "checkbox");
    assert.equal(toggle.props.disabled, mode !== "full_readback");
    assert.equal(toggle.props.checked, mode === "full_readback");
    if (mode !== "full_readback") assert.match(textContent(tree), /生成 ASC MHL 需要完整读回校验/);
  }
});

test("MHL dialog never gives empty, legacy or demo evidence a passing label", () => {
  const jsx = (type, props) => ({ type, props });
  let native = true;
  const { DiskActionDialog } = load("../components/DiskActionDialog.tsx", {
    react: { useState: initial => [initial, () => {}], useEffect: () => {}, useRef: () => ({ current: null }) },
    "react/jsx-runtime": { jsx, jsxs: jsx }, "react-dom": { createPortal: node => node },
    "lucide-react": {}, "../lib/api": { isTauriRuntime: () => native, formatBytes: String },
    "../lib/verification": verification, "./disk-actions.css": {},
  }, { document: { body: {} } });
  const report = { root_path: "F:/Backup", checked_files: 1, verified_bytes: 10, mismatches: [],
    validation_policy_version: 1, strict_validation_passed: true, chain_generations: 1, scope: "tracked_files", cache_bypassed: false };
  const render = data => DiskActionDialog({ zh: true, state: { kind: "verify", path: "F:/Backup", label: "Backup", result: { reports: [data], errors: [] } } });
  assert.match(textContent(render(report)), /严格校验通过/);
  assert.match(textContent(render(report)), /不能计为严格安全副本/);
  for (const invalid of [{ root_path: "old", checked_files: 1, verified_bytes: 10, mismatches: [] }, { ...report, checked_files: 0 }]) {
    assert.doesNotMatch(textContent(render(invalid)), /严格校验通过/);
    assert.match(textContent(render(invalid)), /校验未通过或不完整/);
  }
  native = false;
  assert.doesNotMatch(textContent(render(report)), /严格校验通过/);
});

test("completed transfer rows use each destination's evidence, not mode or 100% progress", () => {
  const jsx = (type, props) => ({ type, props });
  const { TransferStage } = load("../components/TransferStage.tsx", {
    "react": { useState: () => [null, () => {}] },
    "react/jsx-runtime": { jsx, jsxs: jsx },
    "lucide-react": {},
    "../lib/api": { isTauriRuntime: () => true, formatBytes: String, formatDuration: String },
    "../lib/progress": progress,
    "../lib/verification": verification,
    "./TransferRecovery": {},
    "./transfers.css": {},
  });
  const item = { id: "job", status: "completed", sourceLabel: "Card", source: { total_bytes: 10, file_count: 1 },
    outputSubfolder: "Card", snapshot: { total_bytes: 10, destinations: [{ bytes_written: 10, bytes_verified: 10 }] },
    config: { source_path: "E:/DCIM", verify_mode: "full_readback", algorithms: ["xxh3"], destinations: [{ label: "A", base_path: "F:/" }] },
    report: { safe_to_format: true, destinations: [{ status: "VERIFIED", cache_bypassed: true }] } };
  const render = () => textContent(TransferStage({ zh: true, items: [item], paused: false, getReportHtmlPath: () => null }));
  assert.match(render(), /历史结果 · 待复核/);
  assert.doesNotMatch(render(), /可安全格式化/);
  item.report = { safe_to_format: false, verification_status: "readback_verified", safe_format_reasons: ["整卡未评估"],
    destinations: [{ verification_status: "readback_verified", cache_bypassed: false }] };
  assert.match(render(), /所选范围读回通过 · 缓冲读取回退/);
  assert.match(render(), /尚未确认整卡/);
  assert.doesNotMatch(render(), /传输失败/);
  item.status = "running";
  item.report = null;
  item.snapshot.destinations[0].outcome = "failed";
  item.snapshot.destinations[0].error = "disk disconnected";
  assert.match(render(), /目标失败 · 其余目标继续/);
  assert.match(render(), /disk disconnected/);
  item.snapshot.phase = "copying";
  item.snapshot.source_read_mbps = 200;
  item.snapshot.throughput_mbps = 999;
  item.snapshot.destinations[0].outcome = "pending";
  item.snapshot.destinations[0].error = null;
  item.snapshot.destinations[0].write_mbps = 50;
  item.snapshot.destinations[0].readback_mbps = 17;
  assert.match(render(), /源读取 200 MB\/s/);
  assert.match(render(), /写入 50 MB\/s · 读回 17 MB\/s/);
  assert.doesNotMatch(render(), /999 MB\/s/);
  item.snapshot.phase = "final_source_recheck";
  item.snapshot.final_source_recheck_bytes = 5;
  item.snapshot.final_source_recheck_mbps = 120;
  item.snapshot.eta_seconds = 0;
  assert.match(render(), /正在最终复核源素材/);
  assert.match(render(), /源复核 120 MB\/s\s+· 50%/);
  assert.match(render(), /目标读写阶段已结束/);
  assert.doesNotMatch(render(), /估计剩余|满足整卡安全条件/);
  item.status = "completed";
  item.config.job_id = "current-attempt";
  item.liveSafetyValid = true;
  item.report = validSafetyReport();
  assert.match(render(), /截至 .* 满足整卡安全条件/);
  assert.match(render(), /独立合格副本 2 \/ 2/);
  item.restored = true;
  assert.doesNotMatch(render(), /截至 .* 满足整卡安全条件/);
  assert.match(render(), /当前资格待重新核验/);
});

test("browser transfer and MHL demos never emit real verification or safe-format evidence", async () => {
  let tick;
  const api = load("api.ts", { "@tauri-apps/api/core": {}, "@tauri-apps/plugin-dialog": {} }, {
    window: {}, setInterval: (callback) => { tick = callback; return 1; }, clearInterval: () => {},
  });
  const snapshots = [];
  const resultPromise = api.executeOffloadJob({ job_id: "demo", source_path: "/demo", naming_template: "{card_label}",
    naming_context: { card_label: "Card", date_yyyymmdd: "20261205", project: "Demo", cam: "A", roll: "1", sequence: 1 },
    destinations: [{ label: "A", base_path: "/copy-a" }, { label: "B", base_path: "/copy-b" }],
    algorithms: ["xxh3"], verify_mode: "full_readback", min_verified_copies_for_safe_format: 2,
    generate_asc_mhl: true, export_html_report: true }, null, (snapshot) => snapshots.push(snapshot));
  await Promise.resolve();
  for (let i = 0; i < 24; i++) tick();
  const report = await resultPromise;
  assert.equal(report.is_demo, true);
  assert.equal(report.safe_to_format, false);
  assert.equal(report.verification_status, "not_verified");
  assert.ok(snapshots.every((snapshot) => snapshot.safe_to_format === false));
  assert.ok(report.files.every((file) => !file.verified && file.verification_status === "not_verified" && file.destinations.length === 0));
  assert.ok(report.destinations.every((destination) => destination.verification_status === "not_verified"
    && !destination.cache_bypassed && destination.mhl_manifest_path === null && destination.html_report_path === null));
  const disk = await api.verifyDiskMhl("/demo");
  assert.equal(disk.reports.length, 0);
  assert.equal(disk.errors.length, 1);
  await assert.rejects(api.verifyMhlDirectory("/demo"), /requires the desktop app/);
});

test("recovery defaults to failed targets and preserves per-file destination and error stage", () => {
  const jsx = (type, props) => ({ type, props });
  const recovery = load("../components/TransferRecovery.tsx", {
    "react": { useState: (initial) => [typeof initial === "function" ? initial() : initial, () => {}], useEffect: () => {} },
    "react/jsx-runtime": { jsx, jsxs: jsx },
    "../lib/api": { isTauriRuntime: () => true },
    "../lib/verification": verification,
  });
  const item = { id: "stable", status: "partial_success", restored: true, attemptCount: 2,
    sourceLabel: "Card", config: { job_id: "second-attempt", source_path: "E:/Card", destinations: [
      { label: "A", base_path: "F:/Backup" }, { label: "B", base_path: "G:/Backup" }] },
    report: { job_id: "second-attempt", files: [{ rel_path: "clip.mov", error: "target failure", destinations: [
      { destination_path: "F:/Backup/clip.mov", outcome: "completed", error: null },
      { destination_path: "G:/Backup/clip.mov", outcome: "failed", error_stage: "write", error: "device disappeared" }] }],
      destinations: [{ outcome: "completed" }, { outcome: "failed" }], errors: [], safe_format_reasons: [] } };
  assert.deepEqual(Array.from(recovery.repairTargets(item)), [1]);
  const problems = recovery.reportProblems(item.report);
  assert.equal(problems.length, 1);
  assert.equal(problems[0].target, "G:/Backup/clip.mov");
  assert.equal(problems[0].stage, "write");
  let repair;
  const card = recovery.TransferRecovery({ item, zh: true, onRetry: (id, indices) => { repair = { id, indices }; } });
  assert.match(textContent(card), /部分目标已完成/);
  const button = findNode(card, (node) => node.type === "button" && textContent(node).includes("加入队列复核"));
  button.props.onClick();
  assert.equal(repair.id, "stable");
  assert.deepEqual(Array.from(repair.indices), [1]);
});

test("persistent API routes canonical queue IDs, selected targets, relocation and local exports to native commands", async () => {
  const invoked = [];
  const api = load("api.ts", { "@tauri-apps/api/core": { invoke: async (command, args) => {
    invoked.push({ command, args }); return command === "export_job_report" ? args.outputPath : [];
  } }, "@tauri-apps/plugin-dialog": { save: async () => "C:/Results/job.json" } }, { window: { __TAURI_INTERNALS__: {} } });
  const item = { id: "entry", dependsOnId: "parent", cascadeSourceIndex: 1, config: { job_id: "entry" } };
  await api.persistQueuedItems([item]);
  assert.equal(invoked[0].command, "enqueue_persistent_jobs");
  assert.equal(invoked[0].args.jobs[0].id, "entry");
  assert.equal(invoked[0].args.jobs[0].depends_on_id, "parent");
  assert.equal(invoked[0].args.jobs[0].cascade_source_index, 1);
  await api.claimPersistentJob("entry", [1]);
  assert.equal(invoked[1].command, "claim_persistent_job");
  assert.deepEqual(Array.from(invoked[1].args.targetIndices), [1]);
  await api.relocatePersistentJob("entry", { destinationPaths: [null, "Y:/Backup"] });
  assert.equal(invoked[2].command, "relocate_persistent_job");
  assert.deepEqual(Array.from(invoked[2].args.destinationPaths), [null, "Y:/Backup"]);
  assert.equal(await api.exportPersistentJobReport("attempt", "json"), "C:/Results/job.json");
  assert.equal(invoked[3].args.jobId, "attempt");
  assert.equal(invoked[3].args.outputPath, "C:/Results/job.json");
  await api.requeuePersistentJob("entry", [1]);
  assert.equal(invoked[4].command, "requeue_persistent_job");
  assert.equal(invoked[4].args.id, "entry");
  assert.deepEqual(Array.from(invoked[4].args.targetIndices), [1]);
});
