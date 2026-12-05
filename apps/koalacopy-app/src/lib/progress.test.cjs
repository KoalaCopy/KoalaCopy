"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const ts = require("../../node_modules/typescript");
const compiled = ts.transpileModule(fs.readFileSync(path.join(__dirname, "progress.ts"), "utf8"), {
  compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS },
});
const progress = {};
vm.runInNewContext(compiled.outputText, { exports: progress });

test("source, target write and target readback labels never reuse the mixed legacy throughput", () => {
  const snapshot = { phase: "copying", throughput_mbps: 999, source_read_mbps: 210 };
  assert.equal(progress.sourceRateLabel(snapshot, true), "源读取 210 MB/s");
  assert.equal(progress.destinationRateLabel({ write_mbps: 50, readback_mbps: 12 }, "copying", true), "写入 50 MB/s · 读回 12 MB/s");
  assert.equal(progress.destinationRateLabel({ write_mbps: 155, readback_mbps: 33 }, "copying", true), "写入 155 MB/s · 读回 33 MB/s");
  delete snapshot.source_read_mbps;
  assert.equal(progress.sourceRateLabel(snapshot, true), "源读取 —");
  assert.equal(progress.destinationRateLabel({}, "copying", true), "写入 — · 读回 —");
  assert.doesNotMatch(progress.sourceRateLabel({ source_read_mbps: NaN }, true), /NaN/);
});

test("final source recheck has independent progress and its own rate", () => {
  const snapshot = { phase: "final_source_recheck", total_bytes: 100, source_bytes_read: 100,
    source_read_mbps: 0, final_source_recheck_bytes: 25, final_source_recheck_mbps: 80 };
  assert.equal(progress.getPhaseLabel(snapshot.phase, true), "正在最终复核源素材");
  assert.equal(progress.sourceRateLabel(snapshot, true), "源复核 80 MB/s");
  assert.equal(progress.finalSourceProgress(snapshot).percent, 25);
  assert.equal(progress.finalSourceProgress({ ...snapshot, final_source_recheck_bytes: 125 }).percent, 100);
  assert.equal(progress.finalSourceProgress({ ...snapshot, final_source_recheck_bytes: undefined }), null);
  assert.equal(progress.finalSourceProgress({ ...snapshot, phase: "verifying" }), null);
  assert.equal(progress.destinationRateLabel({}, snapshot.phase, true), "目标读写阶段已结束");
});

test("only final source recheck has an ETA; interleaved copy/readback and legacy estimates are suppressed", () => {
  const copy = { phase: "copying", eta_seconds: 0.5, source_read_mbps: 100, destinations: [] };
  assert.equal(progress.phaseEta(copy, true), null);
  const final = { phase: "final_source_recheck", eta_seconds: 0.5, total_bytes: 100,
    final_source_recheck_bytes: 50, final_source_recheck_mbps: 100, destinations: [] };
  assert.equal(progress.phaseEta(final, true).seconds, 1);
  assert.match(progress.phaseEta(final, true).label, /源复核/);
  for (const value of [0, -1, null, undefined, NaN, Infinity])
    assert.equal(progress.phaseEta({ ...final, eta_seconds: value }, true), null);
  for (const phase of ["prechecking", "copying", "verifying", "generating_mhl_and_reports", "completed", "failed"])
    assert.equal(progress.phaseEta({ ...final, phase }, true), null);
  assert.equal(progress.phaseEta({ ...final, final_source_recheck_mbps: undefined }, true), null);
  assert.equal(progress.phaseEta({ ...final, final_source_recheck_bytes: 100 }, true), null);
  assert.equal(progress.phaseEta({ ...final, final_source_recheck_bytes: undefined }, true), null);
  const verify = { phase: "verifying", eta_seconds: 5, total_bytes: 100,
    destinations: [{ bytes_verified: 30, readback_mbps: 20 }, { bytes_verified: 15, readback_mbps: 10 }] };
  assert.equal(progress.phaseEta(verify, true), null);
  verify.destinations[1].readback_mbps = 0;
  assert.equal(progress.phaseEta(verify, true), null);
});

test("a failed destination remains explicit and prevents a misleading completion estimate", () => {
  const failed = { outcome: "failed", error: "device disconnected", write_mbps: 100, readback_mbps: 100 };
  assert.equal(progress.destinationRateLabel(failed, "copying", true), "目标读写已停止");
  assert.equal(progress.phaseEta({ phase: "copying", eta_seconds: 2, source_read_mbps: 150, destinations: [failed] }, true), null);
  assert.equal(progress.getPhaseLabel("future_phase", true), "等待开始");
});
