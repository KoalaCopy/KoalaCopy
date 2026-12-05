/* Run: node --test apps/koalacopy-app/src/lib/cascade.test.cjs */
"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const ts = require("../../node_modules/typescript");
let generated = 0;
function load(filename) {
  const compiled = ts.transpileModule(fs.readFileSync(path.join(__dirname, filename), "utf8"), {
    compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS },
  });
  const exports = {};
  vm.runInNewContext(compiled.outputText, {
    exports, structuredClone, Error,
    crypto: { randomUUID: () => `cascade-${++generated}` },
    require: (name) => load(`${name}.ts`),
  });
  return exports;
}
const { buildCascadeInputs } = load("cascade.ts");
function primary() {
  return {
    config: {
      job_id: "primary", source_path: "D:/CARD", destinations: [
        { label: "Fast", base_path: "E:/Backup" }, { label: "Slow", base_path: "F:/Backup" },
        { label: "Archive", base_path: "G:/Archive" }, { label: "Remote", base_path: "H:/Remote" },
      ],
      naming_template: "{project}/{card_label}", naming_context: { project: "Film", card_label: "A001" },
      verify_mode: "full_readback", algorithms: ["xxh3"], generate_asc_mhl: true,
      ignore_system_junk: true, min_verified_copies_for_safe_format: 4,
    },
    source: { path: "D:/CARD", file_count: 7, total_bytes: 12000 },
    sourceLabel: "A001", outputSubfolder: "Film/A001", webhookUrl: null,
  };
}

test("cascade groups siblings and orders multi-stage copies without nesting outputs", () => {
  const original = primary();
  const batch = buildCascadeInputs(original, {
    "f:\\backup\\": "e:\\BACKUP\\", "G:/Archive": "E:/Backup", "H:/Remote": "F:/Backup",
  });
  assert.equal(batch.length, 3);
  assert.deepEqual(Array.from(batch[0].config.destinations, (d) => d.label), ["Fast"]);
  assert.deepEqual(Array.from(batch[1].config.destinations, (d) => d.label), ["Slow", "Archive"]);
  assert.equal(batch[1].dependsOnId, "primary");
  assert.equal(batch[1].config.source_path, "E:/Backup/Film/A001");
  assert.equal(batch[1].source.path, batch[1].config.source_path);
  assert.equal(batch[2].config.source_path, "F:/Backup/Film/A001");
  assert.equal(batch[2].dependsOnId, batch[1].config.job_id);
  assert.equal(batch[2].outputSubfolder, "Film/A001");
  assert.equal(batch[2].config.naming_template, original.config.naming_template);
  assert.deepEqual(batch[2].config.naming_context, original.config.naming_context);
  assert.equal(batch[1].config.min_verified_copies_for_safe_format, 4);
  assert.equal(original.config.destinations.length, 4);
});

test("independent roots remain in the first job and direct copying keeps existing behavior", () => {
  const original = primary();
  const direct = buildCascadeInputs(original, {});
  assert.deepEqual(direct[0], original);
  assert.notEqual(direct[0], original);
  const batch = buildCascadeInputs(original, { "F:/Backup": "E:/Backup" });
  assert.equal(batch[0].config.destinations.length, 3);
  assert.equal(batch[1].config.destinations.length, 1);
});

test("cascade rejects missing destinations, self-links, cycles and unsafe relative outputs", () => {
  for (const links of [
    { "F:/Backup": "Z:/Missing" }, { "Z:/Missing": "E:/Backup" }, { "E:/Backup": "e:/backup/" },
    { "F:/Backup": "E:/Backup", "G:/Archive": "F:/Backup", "E:/Backup": "G:/Archive" },
  ]) assert.throws(() => buildCascadeInputs(primary(), links));
  for (const folder of ["../outside", "C:/outside", "/absolute", "Film/../outside", ""]) {
    const input = primary();
    input.outputSubfolder = folder;
    assert.throws(() => buildCascadeInputs(input, { "F:/Backup": "E:/Backup" }));
  }
});

test("cascade generates a stable omitted primary ID and excludes upstream reports", () => {
  const input = primary();
  delete input.config.job_id;
  input.config.ignore_system_junk = false;
  const batch = buildCascadeInputs(input, { "F:/Backup": "E:/Backup" });
  assert.ok(batch[0].config.job_id);
  assert.equal(batch[1].dependsOnId, batch[0].config.job_id);
  assert.equal(batch[1].config.ignore_system_junk, true);
});

test("browser demo reports exact file records and preserves them through a cascaded copy", async () => {
  const timers = new Set();
  const exports = {};
  const compiled = ts.transpileModule(fs.readFileSync(path.join(__dirname, "api.ts"), "utf8"), {
    compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS },
  });
  vm.runInNewContext(compiled.outputText, {
    exports, structuredClone, Date, DOMException,
    require: (name) => {
      assert.ok(["@tauri-apps/api/core", "@tauri-apps/plugin-dialog"].includes(name));
      return {};
    },
    setInterval(callback) { timers.add(callback); return callback; },
    clearInterval(callback) { timers.delete(callback); },
  });
  async function simulate(config) {
    const snapshots = [];
    const completion = exports.executeOffloadJob(config, null, (snapshot) => snapshots.push(snapshot));
    await new Promise((resolve) => setImmediate(resolve));
    for (let step = 0; step < 24; step++) for (const callback of [...timers]) callback();
    return { report: await completion, snapshots };
  }
  const batch = buildCascadeInputs(primary(), { "F:/Backup": "E:/Backup" });
  const first = await simulate(batch[0].config);
  assert.equal(first.report.files.length, first.report.total_files);
  assert.equal(first.report.files.reduce((sum, file) => sum + file.size_bytes, 0), first.report.total_bytes);
  assert.ok(first.report.files.every((file) => file.hashes.xxh3.length === 16));
  const next = await simulate({ ...batch[1].config, cascade_source_records: first.report.files });
  assert.deepEqual(structuredClone(next.report.files), structuredClone(first.report.files));
  assert.equal(next.snapshots[0].total_files, first.report.files.length);
  assert.equal(next.snapshots[0].total_bytes, first.report.total_bytes);
  const unverified = await simulate({ ...batch[0].config, verify_mode: "none" });
  assert.ok(unverified.report.files.every((file) => !file.verified && file.hashes.xxh3.length === 16));
  const streaming = await simulate({ ...batch[0].config, verify_mode: "in_flight_stream" });
  assert.ok(streaming.report.files.every((file) => !file.verified
    && file.verification_status === "not_verified" && file.hashes.xxh3.length === 16));
  assert.equal(streaming.report.is_demo, true);
  assert.equal(streaming.report.safe_to_format, false);
  assert.equal(timers.size, 0);
});
