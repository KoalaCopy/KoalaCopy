/* Run: node --test apps/koalacopy-app/src/lib/transferQueue.test.cjs */
"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const ts = require("../../node_modules/typescript");
const { validSafetyReport } = require("./safetyFixture.cjs");

const source = fs.readFileSync(
  path.join(__dirname, "transferQueue.ts"),
  "utf8",
);
const compiled = ts.transpileModule(source, {
  compilerOptions: {
    target: ts.ScriptTarget.ES2022,
    module: ts.ModuleKind.CommonJS,
  },
  reportDiagnostics: true,
});
assert.equal(
  compiled.diagnostics.filter((d) => d.category === ts.DiagnosticCategory.Error)
    .length,
  0,
);
const moduleExports = {};
const verificationExports = {};
vm.runInNewContext(ts.transpileModule(
  fs.readFileSync(path.join(__dirname, "verification.ts"), "utf8"),
  { compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS } },
).outputText, { exports: verificationExports });
vm.runInNewContext(
  compiled.outputText,
  {
    exports: moduleExports,
    Error,
    DOMException,
    structuredClone,
    queueMicrotask,
    require: (id) => {
      if (id === "./verification") return verificationExports;
      throw new Error(`Unexpected import: ${id}`);
    },
  },
  { filename: "transferQueue.ts" },
);
const { createTransferQueue, isQueueCancellation, itemFromDurableRecord } = moduleExports;
const flush = () => new Promise((resolve) => setImmediate(resolve));

test("cascade waits for a successful report, including out-of-order batches", async () => {
  const h = harness();
  h.queue.attach();
  assert.equal(await h.queue.enqueue([{ ...input("child"), dependsOnId: "parent" }, input("parent")]), true);
  await flush();
  assert.equal(h.calls[0].config.job_id, "parent");
  h.calls[0].onSnapshot(snapshot(h.calls[0], "completed"));
  await flush();
  assert.equal(h.calls.length, 1);
  h.calls[0].resolve(report(h.calls[0], false));
  await flush();
  assert.equal(h.calls[1].config.job_id, "child");
  h.calls[1].resolve(report(h.calls[1]));
  await flush();
});

test("failed cascade parents block descendants, allow independent work, and release after retry", async () => {
  const h = harness();
  h.queue.attach();
  h.queue.enqueue([input("parent"), { ...input("child"), dependsOnId: "parent" }, input("independent")]);
  await flush();
  h.calls[0].reject(new Error("Disk disconnected"));
  await flush();
  h.queue.resumeQueue();
  await flush();
  assert.equal(h.calls[1].config.job_id, "independent");
  h.calls[1].resolve(report(h.calls[1]));
  await flush();
  h.queue.clearFinished();
  assert.deepEqual(Array.from(h.queue.getSnapshot().items, (item) => item.id), ["parent", "child"]);
  h.queue.retry("parent");
  await flush();
  assert.notEqual(h.calls[2].config.job_id, "parent");
  h.calls[2].resolve(report(h.calls[2]));
  await flush();
  assert.equal(h.calls[3].config.job_id, "child");
  h.calls[3].resolve(report(h.calls[3]));
  await flush();
  h.queue.clearFinished();
  assert.equal(h.queue.getSnapshot().items.length, 0);
});

test("cancelled cascade parent never dispatches its child and can be retried", async () => {
  const h = harness();
  h.queue.attach();
  h.queue.pauseQueue();
  h.queue.enqueue([input("parent"), { ...input("child"), dependsOnId: "parent" }]);
  await h.queue.cancel("parent");
  h.queue.resumeQueue();
  await flush();
  assert.equal(h.calls.length, 0);
  h.queue.retry("parent");
  await flush();
  h.calls[0].reject(new DOMException("Stopped", "AbortError"));
  await flush();
  assert.equal(h.calls.length, 1);
  assert.equal(h.queue.getSnapshot().items[1].status, "queued");
});

test("clearFinished retains the complete ancestry of unfinished cascades", async () => {
  const h = harness();
  h.queue.attach();
  h.queue.enqueue([input("root"), { ...input("middle"), dependsOnId: "root" }, { ...input("leaf"), dependsOnId: "middle" }]);
  await flush();
  h.calls[0].resolve(report(h.calls[0]));
  await flush();
  h.queue.pauseQueue();
  h.calls[1].resolve(report(h.calls[1]));
  await flush();
  h.queue.clearFinished();
  assert.equal(h.queue.getSnapshot().items.length, 3);
  h.queue.resumeQueue();
  await flush();
  assert.equal(h.calls[2].config.job_id, "leaf");
});

test("cascade dependencies reject missing parents, self-reference and cycles atomically", async () => {
  const h = harness();
  h.queue.attach();
  h.queue.pauseQueue();
  for (const batch of [
    [{ ...input("a"), dependsOnId: "missing" }],
    [{ ...input("a"), dependsOnId: "a" }],
    [{ ...input("a"), dependsOnId: "b" }, { ...input("b"), dependsOnId: "a" }],
  ]) {
    assert.equal(await h.queue.enqueue(batch), false);
    assert.equal(h.queue.getSnapshot().items.length, 0);
  }
  assert.equal(await h.queue.enqueue([input("a"), { ...input("b"), dependsOnId: "a" }]), true);
});

test("cascade pins successful upstream records and source totals instead of scanning an output folder", async () => {
  const h = harness();
  h.queue.attach();
  const child = { ...input("child"), dependsOnId: "parent" };
  child.source.file_count = 999;
  child.source.total_bytes = 999999;
  child.config.cascade_source_records = [{ rel_path: "stale.mov", size_bytes: 999999 }];
  h.queue.enqueue([input("parent"), child]);
  await flush();
  const completed = report(h.calls[0]);
  h.calls[0].resolve(completed);
  await flush();
  assert.equal(h.calls.length, 2);
  assert.deepEqual(h.calls[1].config.cascade_source_records, completed.files);
  assert.notEqual(h.calls[1].config.cascade_source_records, completed.files);
  completed.files[0].rel_path = "changed-after-completion.mov";
  assert.equal(h.calls[1].config.cascade_source_records[0].rel_path, "clip001.mov");
  assert.equal(h.queue.getSnapshot().activeItem.source.file_count, 2);
  assert.equal(h.queue.getSnapshot().activeItem.snapshot.total_files, 2);
  assert.equal(h.queue.getSnapshot().activeItem.snapshot.total_bytes, 1000);
  h.calls[1].reject(new Error("Disconnected"));
  await flush();
  h.queue.retry("child");
  h.queue.resumeQueue();
  await flush();
  assert.equal(h.calls[2].config.cascade_source_records[0].rel_path, "clip001.mov");
});

test("cascade refuses missing, empty, partial or failed upstream record lists without native execution", async () => {
  for (const change of [
    (result) => { delete result.files; },
    (result) => { result.files = []; },
    (result) => { result.files.pop(); },
    (result) => { result.files[0].error = "hash mismatch"; },
    (result) => { result.files[0].size_bytes += 1; },
  ]) {
    const h = harness();
    h.queue.attach();
    h.queue.enqueue([input("parent"), { ...input("child"), dependsOnId: "parent" }]);
    await flush();
    const completed = report(h.calls[0]);
    change(completed);
    h.calls[0].resolve(completed);
    await flush();
    assert.equal(h.calls.length, 1);
    const child = h.queue.getSnapshot().items[1];
    assert.equal(child.status, "failed");
    assert.match(child.error, /文件清单/);
    assert.equal(h.queue.getSnapshot().paused, true);
  }
});

test("cascade uses the successful retry's file records and current parent job ID", async () => {
  const h = harness();
  h.queue.attach();
  h.queue.enqueue([input("parent"), { ...input("child"), dependsOnId: "parent" }]);
  await flush();
  h.calls[0].reject(new Error("Incomplete first copy"));
  await flush();
  h.queue.retry("parent");
  h.queue.resumeQueue();
  await flush();
  const completed = report(h.calls[1]);
  completed.files[0].hashes.xxh3 = "aaaaaaaaaaaaaaaa";
  h.calls[1].resolve(completed);
  await flush();
  assert.equal(h.calls[2].config.cascade_source_records[0].hashes.xxh3, "aaaaaaaaaaaaaaaa");
  assert.equal(h.queue.getSnapshot().items[1].dependsOnId, "parent");
});

function input(
  id,
  sourcePath = "D:/CARD_" + id,
  outputSubfolder = "Film/" + id,
) {
  return {
    config: {
      job_id: id,
      source_path: sourcePath,
      destinations: [
        { label: "Backup A", base_path: "E:/Backup" },
        { label: "Backup B", base_path: "F:/Backup" },
      ],
      naming_template: "{project}/{roll}",
      naming_context: {
        project: "Film",
        day: "Day01",
        cam: "A",
        roll: id,
        card_label: id,
        sequence: 1,
        date_yyyymmdd: "20261204",
      },
      algorithms: ["xxh3"],
      verify_mode: "full_readback",
      conflict_policy: "verify_or_abort",
      ignore_system_junk: true,
      generate_asc_mhl: true,
      export_html_report: true,
      export_csv_report: true,
      min_verified_copies_for_safe_format: 2,
      max_retries: 3,
      mobile_memory_profile: false,
      operator_name: null,
    },
    source: {
      path: sourcePath,
      file_count: 2,
      total_bytes: 1000,
      detected_camera: null,
      upstream_mhl_generation: null,
    },
    sourceLabel: id,
    outputSubfolder,
    webhookUrl: "https://example.invalid/test",
  };
}

function outputInput(id, sourcePath, basePath, outputSubfolder) {
  const item = input(id, sourcePath, outputSubfolder);
  item.config.destinations = [{ label: "Backup", base_path: basePath }];
  item.config.min_verified_copies_for_safe_format = 1;
  return item;
}

function snapshot(call, phase = "copying", extra = {}) {
  return {
    job_id: call.config.job_id,
    phase,
    current_file: "clip.mov",
    total_files: 2,
    completed_files: 0,
    total_bytes: 1000,
    source_bytes_read: 500,
    elapsed_secs: 1,
    throughput_mbps: 5,
    eta_seconds: 5,
    retries_triggered: 0,
    safe_to_format: false,
    destinations: [],
    ...extra,
  };
}

function report(call, safe = true) {
  return {
    job_id: call.config.job_id,
    project_name: call.config.naming_context.project,
    camera_and_roll: "A_" + call.config.naming_context.roll,
    operator_name: null,
    detected_camera_format: null,
    source_path: call.config.source_path,
    verify_mode: call.config.verify_mode,
    algorithms: call.config.algorithms,
    started_at: "2026-12-04T00:00:00Z",
    finished_at: "2026-12-04T00:01:00Z",
    duration_secs: 60,
    total_files: 2,
    total_bytes: 1000,
    average_speed_mbps: 1,
    safe_to_format: safe,
    outcome: "completed",
    errors: [],
    verification_status: safe ? "readback_verified" : "not_verified",
    safe_format_reasons: safe ? [] : ["整卡安全尚未评估"],
    files: [
      { rel_path: "clip001.mov", size_bytes: 400, hashes: { xxh3: "1111111111111111" }, retries: 0, verified: safe, error: null },
      { rel_path: "clip002.mov", size_bytes: 600, hashes: { xxh3: "2222222222222222" }, retries: 0, verified: safe, error: null },
    ],
    destinations: call.config.destinations.map((d) => ({
      label: d.label,
      resolved_path: d.base_path + "/Film",
      mhl_manifest_path: null,
      html_report_path: null,
      cache_bypassed: safe,
      status: safe ? "VERIFIED" : "COPIED",
      outcome: "completed",
    })),
  };
}

function deferredValue() {
  let resolve, reject;
  const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}

function durableRecord(item, state = "queued", position = 1) {
  const id = item.id || item.config.job_id;
  return { id, position, state, config: { ...structuredClone(item.config), queue_entry_id: id,
    resolved_output_subfolder: item.outputSubfolder },
    resolved_destinations: item.config.destinations.map((destination) => ({ label: destination.label,
      resolved_path: destination.base_path + "/" + item.outputSubfolder })),
    depends_on_id: item.dependsOnId || null, cascade_source_index: item.cascadeSourceIndex ?? null,
    ui_payload: structuredClone(item), active_attempt_id: null, last_attempt_id: null,
    attempt_count: 0, latest_report: null, last_error: null, recovery_issues: [], updated_at: "2026-12-05T04:00:00Z" };
}

function persistentHarness(records = [], overrides = {}) {
  const saved = new Map(records.map((record) => [record.id, structuredClone(record)]));
  const calls = [], claims = [], persisted = [], errors = [];
  let nextId = 0, loadCount = 0;
  const dependencies = {
    load: async () => { loadCount++; return { jobs: [...saved.values()].map((record) => structuredClone(record)), paused: true }; },
    persist: async (items) => {
      persisted.push(structuredClone(items));
      const result = items.map((item, index) => durableRecord(item, "queued", saved.size + index + 1));
      result.forEach((record) => saved.set(record.id, record));
      return structuredClone(result);
    },
    claim: async (id, indices) => {
      claims.push({ id, indices });
      const record = saved.get(id);
      const attempt_id = `native-attempt-${++nextId}`;
      const config = { ...structuredClone(record.config), job_id: attempt_id, queue_entry_id: id,
        resume_from_job_id: record.last_attempt_id || undefined, repair_destination_indices: indices };
      record.state = "running"; record.active_attempt_id = attempt_id; record.attempt_count++;
      return { record: structuredClone(record), attempt_id, config, target_indices: indices || config.destinations.map((_, index) => index) };
    },
    requeue: async (id, indices) => {
      const record = saved.get(id);
      record.state = "queued";
      record.config.repair_destination_indices = indices ? [...indices] : undefined;
      return structuredClone(record);
    },
    execute: (config, webhookUrl, onSnapshot) => new Promise((resolve, reject) => calls.push({ config, webhookUrl, onSnapshot,
      resolve: (value) => {
        const record = saved.get(config.queue_entry_id);
        record.state = value.outcome; record.latest_report = structuredClone(value);
        record.last_attempt_id = value.job_id; record.active_attempt_id = null;
        resolve(value);
      }, reject })),
    cancel: async (jobId) => {
      const record = [...saved.values()].find((entry) => entry.active_attempt_id === jobId);
      if (!record) return false;
      record.state = "cancelled"; record.last_attempt_id = jobId; record.active_attempt_id = null;
      return true;
    },
    abandon: async (id) => { const record = saved.get(id); record.state = "abandoned"; return structuredClone(record); },
    relocate: async (id, changes) => {
      const record = saved.get(id);
      if (changes.sourcePath === "Z:/DifferentCard") throw new Error("not the original device");
      if (changes.sourcePath) record.config.source_path = changes.sourcePath;
      return structuredClone(record);
    },
    createId: () => `frontend-id-${++nextId}`,
    ...overrides,
  };
  const queue = createTransferQueue(dependencies, () => ({ onError: (error) => errors.push(error) }));
  return { queue, saved, calls, claims, persisted, errors, dependencies, get loadCount() { return loadCount; } };
}

test("persistent hydration is once-only, authoritative, and never dispatches restored jobs automatically", async () => {
  const loaded = deferredValue();
  const stale = durableRecord(input("running"), "cancelling");
  stale.ui_payload.status = "completed";
  const queued = durableRecord(input("queued"), "queued", 2);
  const h = persistentHarness([], { load: () => loaded.promise });
  const detach = h.queue.attach(); detach(); h.queue.attach();
  assert.equal(h.queue.getSnapshot().loading, true);
  loaded.resolve({ jobs: [queued, stale], paused: false });
  await flush();
  assert.equal(h.queue.getSnapshot().paused, true);
  assert.equal(h.queue.getSnapshot().loading, false);
  assert.deepEqual(Array.from(h.queue.getSnapshot().items, (item) => item.status), ["interrupted", "queued"]);
  assert.equal(h.calls.length, 0);
  assert.equal(h.claims.length, 0);
  assert.equal(stale.ui_payload.status, "completed");
});

test("enqueue waits for durable receipt and native claim before executing canonical configuration", async () => {
  const write = deferredValue(), claim = deferredValue();
  const h = persistentHarness([], { persist: (items) => { h.persisted.push(items); return write.promise; },
    claim: () => claim.promise });
  h.queue.attach(); await flush();
  const queued = h.queue.enqueue([input("entry")]);
  await flush(); assert.equal(h.calls.length, 0); assert.equal(h.queue.getSnapshot().items.length, 0);
  const record = durableRecord(h.persisted[0][0]);
  write.resolve([record]); await queued; await flush();
  assert.equal(h.calls.length, 0);
  const canonical = { ...record.config, job_id: "server-attempt", source_path: "E:/CanonicalSource",
    resolved_output_subfolder: "Frozen-Day/Original", queue_entry_id: "entry" };
  claim.resolve({ record, attempt_id: "server-attempt", config: canonical, target_indices: [0, 1] });
  await flush();
  assert.deepEqual(h.calls[0].config, canonical);
  assert.equal(h.queue.getSnapshot().items[0].id, "entry");
  assert.equal(h.queue.getSnapshot().items[0].config.job_id, "server-attempt");
});

test("database load or enqueue failure blocks dispatch and requires explicit reload", async () => {
  const h = persistentHarness([], { persist: async () => { throw new Error("disk full"); } });
  h.queue.attach(); await flush();
  assert.equal(await h.queue.enqueue([input("a")]), false);
  assert.match(h.queue.getSnapshot().storageError, /disk full/);
  h.queue.resumeQueue(); await flush();
  assert.equal(h.calls.length, 0); assert.equal(h.claims.length, 0);
  assert.equal(h.queue.getSnapshot().items.length, 0);
  await h.queue.reload();
  assert.equal(h.queue.getSnapshot().storageError, null);
  assert.equal(h.queue.getSnapshot().paused, true);
  const broken = persistentHarness([], { load: async () => { throw new Error("migration failed"); } });
  broken.queue.attach(); await flush();
  assert.match(broken.queue.getSnapshot().storageError, /migration failed/);
  assert.equal(await broken.queue.enqueue([input("b")]), false);
});

test("partial results pause descendants, retain good copies and repair only selected targets under a fresh attempt", async () => {
  const h = persistentHarness(); h.queue.attach(); await flush();
  await h.queue.enqueue([input("parent"), { ...input("child"), dependsOnId: "parent" }]);
  await flush();
  const first = report(h.calls[0], false);
  first.outcome = "partial_success";
  first.destinations[0].outcome = "completed";
  first.destinations[1].outcome = "failed"; first.destinations[1].error = "disk disconnected";
  first.errors = ["second target unavailable"];
  h.calls[0].resolve(first); await flush();
  assert.equal(h.queue.getSnapshot().items[0].status, "partial_success");
  assert.equal(h.queue.getSnapshot().items[0].report.destinations[0].outcome, "completed");
  assert.equal(h.queue.getSnapshot().paused, true); assert.equal(h.calls.length, 1);
  h.queue.retry("parent", [1]); h.queue.resumeQueue(); await flush();
  assert.deepEqual(Array.from(h.claims[1].indices), [1]);
  assert.notEqual(h.calls[1].config.job_id, first.job_id);
  assert.equal(h.calls[1].config.resume_from_job_id, first.job_id);
  assert.equal(h.calls[1].config.resolved_output_subfolder, h.calls[0].config.resolved_output_subfolder);
  assert.equal(h.queue.getSnapshot().items[0].id, "parent");
  h.calls[1].resolve(report(h.calls[1], false)); await flush();
  assert.equal(h.calls[2].config.queue_entry_id, "child");
});

test("repair waits for durable requeue acknowledgement before becoming eligible to claim", async () => {
  const pending = deferredValue();
  const record = durableRecord(input("repair"), "partial_success");
  const h = persistentHarness([record], { requeue: (id, indices) => {
    assert.equal(id, "repair"); assert.deepEqual(Array.from(indices), [1]);
    return pending.promise;
  } });
  h.queue.attach(); await flush();
  const saving = h.queue.retry("repair", [1]);
  h.queue.resumeQueue(); await flush();
  assert.equal(h.queue.getSnapshot().items[0].status, "partial_success");
  assert.equal(h.claims.length, 0); assert.equal(h.calls.length, 0);
  h.queue.clearFinished();
  assert.equal(h.queue.getSnapshot().items.length, 1);
  const receipt = { ...record, state: "queued", config: { ...record.config, repair_destination_indices: [1] } };
  h.saved.set(record.id, receipt); pending.resolve(receipt);
  await saving; await flush();
  assert.equal(h.claims.length, 1);
  assert.deepEqual(Array.from(h.claims[0].indices), [1]);
  assert.equal(h.calls.length, 1);
});

test("a paused queued repair retains destination B when the UI reloads within the session", async () => {
  const record = durableRecord(input("repair"), "partial_success");
  record.last_attempt_id = "previous-attempt";
  record.latest_report = { ...report({ config: record.config }, false), job_id: record.last_attempt_id, outcome: "partial_success" };
  const h = persistentHarness([record]);
  const detach = h.queue.attach(); await flush();
  await h.queue.retry("repair", [1]);
  assert.equal(h.queue.getSnapshot().items[0].status, "queued");
  assert.equal(h.queue.getSnapshot().paused, true);
  assert.equal(h.calls.length, 0); assert.equal(h.claims.length, 0);
  assert.equal(h.saved.get("repair").attempt_count, 0);
  detach();
  const restarted = persistentHarness([...h.saved.values()]);
  restarted.queue.attach(); await flush();
  assert.equal(restarted.queue.getSnapshot().paused, true);
  assert.deepEqual(Array.from(restarted.queue.getSnapshot().items[0].config.repair_destination_indices), [1]);
  assert.equal(restarted.queue.getSnapshot().items[0].report.job_id, "previous-attempt");
  assert.equal(restarted.claims.length, 0);
  restarted.queue.resumeQueue(); await flush();
  assert.deepEqual(Array.from(restarted.claims[0].indices), [1]);
  assert.equal(restarted.calls[0].config.resume_from_job_id, "previous-attempt");
  assert.notEqual(restarted.calls[0].config.job_id, "previous-attempt");
});

test("repair persistence failure pauses the queue without claiming or executing", async () => {
  const record = durableRecord(input("repair"), "failed");
  const h = persistentHarness([record], { requeue: async () => { throw new Error("queue store unavailable"); } });
  h.queue.attach(); await flush(); h.queue.resumeQueue();
  await h.queue.retry("repair", [1]);
  assert.equal(h.queue.getSnapshot().items[0].status, "failed");
  assert.equal(h.queue.getSnapshot().paused, true);
  assert.match(h.queue.getSnapshot().storageError, /queue store unavailable/);
  h.queue.resumeQueue(); await flush();
  assert.equal(h.claims.length, 0); assert.equal(h.calls.length, 0);
});

test("cancellation during claim waits for backend acknowledgement and never starts media writes", async () => {
  const pending = deferredValue();
  const h = persistentHarness([], { claim: (id) => pending.promise.then((result) => {
    h.saved.set(id, { ...result.record, state: "running", active_attempt_id: result.attempt_id });
    return result;
  }) });
  h.queue.attach(); await flush(); await h.queue.enqueue([input("claiming")]); await flush();
  await h.queue.cancel("claiming");
  assert.equal(h.queue.getSnapshot().items[0].cancelling, true);
  const record = h.saved.get("claiming");
  pending.resolve({ record, attempt_id: "attempt-to-cancel", config: { ...record.config, job_id: "attempt-to-cancel" }, target_indices: [0, 1] });
  await flush();
  assert.equal(h.calls.length, 0);
  assert.equal(h.queue.getSnapshot().items[0].status, "cancelled");
});

test("relocation requires backend identity acceptance and abandonment preserves the report", async () => {
  const record = durableRecord(input("recover"), "interrupted");
  record.latest_report = report({ config: record.config }, false);
  const h = persistentHarness([record]); h.queue.attach(); await flush();
  await assert.rejects(h.queue.relocate("recover", { sourcePath: "Z:/DifferentCard" }), /original device/);
  assert.equal(h.queue.getSnapshot().items[0].config.source_path, record.config.source_path);
  await h.queue.relocate("recover", { sourcePath: "Y:/SameCard" });
  assert.equal(h.queue.getSnapshot().items[0].config.source_path, "Y:/SameCard");
  assert.equal(h.queue.getSnapshot().paused, true);
  await h.queue.abandon("recover");
  assert.equal(h.queue.getSnapshot().items[0].status, "abandoned");
  assert.equal(h.queue.getSnapshot().items[0].report.job_id, record.latest_report.job_id);
});

test("hydrated dependency identities refer to the last real attempt rather than the original queue configuration ID", () => {
  const record = durableRecord(input("stable-entry"), "completed");
  record.last_attempt_id = "real-native-attempt";
  record.latest_report = { ...report({ config: record.config }, false), job_id: record.last_attempt_id };
  const item = itemFromDurableRecord(record);
  assert.equal(item.id, "stable-entry");
  assert.equal(item.config.job_id, "real-native-attempt");
  assert.equal(item.report.job_id, item.config.job_id);
});

test("current safety exists only for a completed live attempt and is revoked by device changes or the next transfer", async () => {
  const h = persistentHarness(); h.queue.attach(); await flush();
  await h.queue.enqueue([input("safe")]); await flush();
  h.calls[0].resolve(validSafetyReport({ ...report(h.calls[0]), source_path: h.calls[0].config.source_path })); await flush();
  assert.equal(h.queue.getSnapshot().items[0].liveSafetyValid, true);
  assert.equal(h.queue.getSnapshot().items[0].report.safe_to_format, true);
  const restored = itemFromDurableRecord(h.saved.get("safe"));
  assert.equal(restored.liveSafetyValid, false); assert.equal(restored.report.safe_to_format, false);
  h.queue.invalidateSafety("device changed");
  assert.equal(h.queue.getSnapshot().items[0].liveSafetyValid, false);
  assert.equal(h.queue.getSnapshot().items[0].report.safety_decision.historical, true);
  assert.ok(h.queue.getSnapshot().items[0].report.safe_format_reasons.includes("device changed"));
  await h.queue.enqueue([input("safe-again")]); await flush();
  h.calls[1].resolve(validSafetyReport(report(h.calls[1]))); await flush();
  assert.equal(h.queue.getSnapshot().items[1].liveSafetyValid, true);
  await h.queue.enqueue([input("next")]); await flush();
  assert.equal(h.queue.getSnapshot().items[1].liveSafetyValid, false);
  assert.equal(h.queue.getSnapshot().items[1].report.safe_to_format, false);
});

function harness() {
  const calls = [],
    cancellations = [],
    completed = [],
    errors = [];
  let nextId = 0;
  let cancelBehavior = async () => true;
  const queue = createTransferQueue(
    {
      execute(config, webhookUrl, onSnapshot) {
        return new Promise((resolve, reject) =>
          calls.push({ config, webhookUrl, onSnapshot, resolve, reject }),
        );
      },
      cancel(id) {
        cancellations.push(id);
        return cancelBehavior(id);
      },
      createId: () => "generated-" + ++nextId,
    },
    () => ({
      onComplete: (result) => completed.push(result),
      onError: (error) => errors.push(error),
    }),
  );
  return {
    queue,
    calls,
    cancellations,
    completed,
    errors,
    setCancel: (behavior) => {
      cancelBehavior = behavior;
    },
  };
}

test("serial execution keeps all destinations together and snapshots mutable inputs", async () => {
  const h = harness();
  const detach = h.queue.attach();
  const first = input("a");
  assert.equal(await h.queue.enqueue([first, input("b")]), true);
  first.config.destinations[0].base_path = "Z:/Changed";
  first.config.naming_context.project = "Changed";
  first.source.file_count = 999;
  await flush();
  assert.equal(h.calls.length, 1);
  assert.equal(h.calls[0].config.destinations.length, 2);
  assert.equal(h.calls[0].config.destinations[0].base_path, "E:/Backup");
  assert.equal(h.calls[0].config.naming_context.project, "Film");
  assert.equal(h.calls[0].config.min_verified_copies_for_safe_format, 2);
  assert.equal(h.queue.getSnapshot().activeItem.source.file_count, 2);
  assert.ok(
    Object.isFrozen(h.queue.getSnapshot().activeItem.config.naming_context),
  );
  assert.throws(() => {
    h.queue.getSnapshot().activeItem.config.destinations.push({});
  }, TypeError);
  assert.equal(await h.queue.enqueue([input("c")]), true);
  h.calls[0].resolve(report(h.calls[0]));
  await flush();
  assert.equal(h.calls.length, 2);
  assert.equal(h.calls[1].config.job_id, "b");
  h.calls[1].resolve(report(h.calls[1], false));
  await flush();
  assert.equal(h.calls[2].config.job_id, "c");
  assert.equal(h.queue.getSnapshot().items[1].report.safe_to_format, false);
  h.calls[2].resolve(report(h.calls[2]));
  await flush();
  assert.equal(h.queue.getSnapshot().running, false);
  assert.equal(h.completed.length, 3);
  detach();
});

test("duplicate detection is atomic and ignores Windows casing, separators and target order", async () => {
  const h = harness();
  h.queue.attach();
  h.queue.pauseQueue();
  const a = input("a", "D:/CARD", "Film/Roll");
  assert.equal(await h.queue.enqueue([a]), true);
  const same = input("other-id", "d:\\card\\", "film\\roll/");
  same.config.destinations.reverse();
  assert.equal(await h.queue.enqueue([input("b"), same]), false);
  assert.equal(h.queue.getSnapshot().items.length, 1);
  const left = input("left", "/Volumes/CARD", "Roll");
  const right = input("right", "/Volumes/CARD", "Roll");
  assert.equal(await h.queue.enqueue([left, right]), false);
  assert.equal(h.queue.getSnapshot().items.length, 1);
  assert.equal(
    await h.queue.enqueue([input("fresh", "D:/CARD", "Film/Other")]),
    true,
  );
  assert.equal(h.errors.length, 2);
  await flush();
  assert.equal(h.calls.length, 0);
});

test("different sources cannot share or nest output folders of queued or running jobs", async () => {
  const h = harness();
  h.queue.attach();
  h.queue.pauseQueue();
  const first = outputInput("a", "E:/A", "D:/Backup", "CARD");
  assert.equal(await h.queue.enqueue([first]), true);
  for (const phase of ["queued", "running"]) {
    if (phase === "running") {
      h.queue.resumeQueue();
      await flush();
    }
    const before = h.queue.getSnapshot();
    assert.equal(before.items[0].status, phase);
    assert.equal(
      await h.queue.enqueue([
        outputInput(phase + "-same", "F:/B", "d:\\backup\\", "card"),
      ]),
      false,
    );
    assert.equal(
      await h.queue.enqueue([
        outputInput(phase + "-child", "F:/B", "D:/Backup", "CARD/CHILD"),
      ]),
      false,
    );
    assert.equal(
      await h.queue.enqueue([
        outputInput(phase + "-parent", "F:/B", "D:/Backup", ""),
      ]),
      false,
    );
    assert.equal(h.queue.getSnapshot(), before);
  }
  // Prefix spelling alone is not a directory relationship.
  assert.equal(
    await h.queue.enqueue([outputInput("sibling", "F:/B", "D:/Backup", "CARD2")]),
    true,
  );
  assert.equal(h.calls.length, 1);
  h.calls[0].resolve(report(h.calls[0]));
  await flush();
  assert.equal(h.calls[1].config.job_id, "sibling");
  h.calls[1].resolve(report(h.calls[1]));
  await flush();
});

test("new-batch output collisions reject the entire batch without consuming IDs or reserving folders", async () => {
  const h = harness();
  h.queue.attach();
  h.queue.pauseQueue();
  const a = outputInput("a", "E:/A", "D:/Backup", "CARD");
  const b = outputInput("b", "F:/B", "D:/Backup/CARD", "CHILD");
  const empty = h.queue.getSnapshot();
  assert.equal(await h.queue.enqueue([a, b]), false);
  assert.equal(h.queue.getSnapshot(), empty);
  assert.equal(await h.queue.enqueue([b, a]), false);
  assert.equal(h.queue.getSnapshot(), empty);
  assert.equal(await h.queue.enqueue([a]), true);
  const populated = h.queue.getSnapshot();
  const safe = outputInput("safe", "G:/C", "D:/Backup", "OTHER");
  assert.equal(await h.queue.enqueue([safe, b]), false);
  assert.equal(h.queue.getSnapshot(), populated);
  assert.equal(await h.queue.enqueue([safe]), true);
  assert.equal(h.queue.getSnapshot().items.length, 2);
});

test("one colliding destination is enough, including overlap inside a single multi-target job", async () => {
  const h = harness();
  h.queue.attach();
  h.queue.pauseQueue();
  assert.equal(
    await h.queue.enqueue([outputInput("a", "E:/A", "D:/Backup", "CARD")]),
    true,
  );
  const other = outputInput("b", "F:/B", "G:/Other", "CARD");
  other.config.destinations.push({ label: "Shared", base_path: "D:/Backup" });
  assert.equal(await h.queue.enqueue([other]), false);
  const nestedCopies = outputInput("c", "H:/C", "I:/Backup", "");
  nestedCopies.config.destinations.push({
    label: "Nested",
    base_path: "I:/Backup/CHILD",
  });
  assert.equal(await h.queue.enqueue([nestedCopies]), false);
  assert.equal(h.queue.getSnapshot().items.length, 1);
});

test("POSIX roots and directory boundaries participate in output collision checks", async () => {
  const h = harness();
  h.queue.attach();
  h.queue.pauseQueue();
  assert.equal(
    await h.queue.enqueue([outputInput("a", "/source/a", "/", "Media")]),
    true,
  );
  assert.equal(
    await h.queue.enqueue([outputInput("b", "/source/b", "/Media", "Camera")]),
    false,
  );
  assert.equal(
    await h.queue.enqueue([outputInput("c", "/source/c", "/", "")]),
    false,
  );
  assert.equal(
    await h.queue.enqueue([outputInput("d", "/source/d", "/Media2", "")]),
    true,
  );
  // POSIX names preserve case; Windows names are folded in the preceding test.
  assert.equal(
    await h.queue.enqueue([outputInput("e", "/source/e", "/media", "")]),
    true,
  );
});

test("retry validates output ownership against both queued and active jobs of different sources", async () => {
  const h = harness();
  h.queue.attach();
  assert.equal(
    await h.queue.enqueue([outputInput("a", "E:/A", "D:/Backup", "CARD")]),
    true,
  );
  await flush();
  h.calls[0].reject(new Error("Disconnected"));
  await flush();
  assert.equal(h.queue.getSnapshot().items[0].status, "failed");
  assert.equal(
    await h.queue.enqueue([outputInput("b", "F:/B", "D:/Backup", "CARD/CHILD")]),
    true,
  );
  const failed = h.queue.getSnapshot().items[0];
  h.queue.retry("a");
  assert.equal(h.queue.getSnapshot().items[0], failed);
  assert.equal(h.queue.getSnapshot().paused, true);
  h.queue.resumeQueue();
  await flush();
  assert.equal(h.queue.getSnapshot().activeItem.id, "b");
  h.queue.retry("a");
  assert.equal(h.queue.getSnapshot().items[0], failed);
  assert.equal(h.calls.length, 2);
  h.calls[1].resolve(report(h.calls[1]));
  await flush();
  h.queue.pauseQueue();
  h.queue.retry("a");
  const retried = h.queue.getSnapshot().items[0];
  assert.equal(retried.status, "queued");
  assert.equal(retried.config.force_reverify, true);
  assert.notEqual(retried.config.job_id, failed.config.job_id);
  assert.equal(h.queue.getSnapshot().paused, true);
});

test("cancelled entries cannot be requeued over another source's reserved output", async () => {
  const h = harness();
  h.queue.attach();
  h.queue.pauseQueue();
  h.queue.enqueue([outputInput("a", "E:/A", "D:/Backup", "CARD/CHILD")]);
  await h.queue.cancel("a");
  assert.equal(
    await h.queue.enqueue([outputInput("b", "F:/B", "D:/Backup", "CARD")]),
    true,
  );
  h.queue.retry("a");
  assert.equal(h.queue.getSnapshot().items[0].status, "cancelled");
  assert.equal(h.queue.getSnapshot().items[0].config.job_id, "a");
  assert.equal(h.queue.getSnapshot().items[1].status, "queued");
});

test("failure pauses remaining work; explicit retry requeues with fresh ID and forced verification", async () => {
  const h = harness();
  h.queue.attach();
  h.queue.enqueue([input("a"), input("b")]);
  await flush();
  const original = h.calls[0];
  original.reject(new Error("Disk disconnected"));
  await flush();
  assert.equal(h.queue.getSnapshot().paused, true);
  assert.equal(h.queue.getSnapshot().items[0].status, "failed");
  assert.equal(h.queue.getSnapshot().items[1].status, "queued");
  assert.equal(h.calls.length, 1);
  h.queue.retry("a");
  const retried = h.queue.getSnapshot().items[0];
  assert.equal(retried.id, "a");
  assert.notEqual(retried.config.job_id, "a");
  assert.equal(retried.config.force_reverify, true);
  assert.equal(retried.snapshot, null);
  assert.equal(retried.error, null);
  await flush();
  assert.equal(h.calls.length, 1);
  h.queue.resumeQueue();
  await flush();
  assert.equal(h.calls.length, 2);
  const currentState = h.queue.getSnapshot();
  original.onSnapshot(
    snapshot(h.calls[1], "completed", { safe_to_format: true }),
  );
  assert.equal(h.queue.getSnapshot(), currentState);
  h.calls[1].resolve(report(h.calls[1]));
  await flush();
  assert.equal(h.calls[2].config.job_id, "b");
  h.calls[2].resolve(report(h.calls[2]));
  await flush();
});

test("pending cancellation does not call native API; active cancellation waits for actual outcome", async () => {
  const h = harness();
  h.queue.attach();
  h.queue.enqueue([input("a"), input("b")]);
  await flush();
  await h.queue.cancel("b");
  assert.equal(h.cancellations.length, 0);
  assert.equal(h.queue.getSnapshot().items[1].status, "cancelled");
  h.queue.clearFinished();
  assert.equal(h.queue.getSnapshot().items.length, 1);
  assert.equal(h.queue.getSnapshot().activeItem.id, "a");
  h.setCancel(async () => false);
  await h.queue.cancel("a");
  assert.equal(h.queue.getSnapshot().activeItem.status, "running");
  assert.equal(h.queue.getSnapshot().activeItem.cancelling, false);
  h.setCancel(async () => true);
  await h.queue.cancel("a");
  assert.equal(h.queue.getSnapshot().activeItem.status, "running");
  assert.equal(h.queue.getSnapshot().activeItem.cancelling, true);
  h.calls[0].reject(new DOMException("Stopped", "AbortError"));
  await flush();
  assert.equal(h.queue.getSnapshot().items[0].status, "cancelled");
  assert.equal(h.queue.getSnapshot().items[0].snapshot.safe_to_format, false);
  assert.equal(h.queue.getSnapshot().items[0].snapshot.throughput_mbps, 0);
  assert.equal(h.completed.length, 0);
});

test("an accepted stop request cannot disguise a real failure or a completed job", async () => {
  const h = harness();
  h.queue.attach();
  h.queue.enqueue([input("a")]);
  await flush();
  await h.queue.cancel("a");
  h.calls[0].reject(new Error("file 'cancelled_take.mov' failed verification"));
  await flush();
  assert.equal(h.queue.getSnapshot().items[0].status, "failed");
  assert.equal(h.queue.getSnapshot().paused, true);
  h.queue.enqueue([input("b")]);
  h.queue.resumeQueue();
  await flush();
  await h.queue.cancel("b");
  h.calls[1].resolve(report(h.calls[1]));
  await flush();
  assert.equal(h.queue.getSnapshot().items[1].status, "completed");
  assert.equal(isQueueCancellation("job cancelled by operator"), true);
  assert.equal(isQueueCancellation("job canceled by operator"), true);
  assert.equal(isQueueCancellation("file cancelled.mov is corrupt"), false);
});

test("pause only blocks dispatch; current copy can finish", async () => {
  const h = harness();
  h.queue.attach();
  h.queue.enqueue([input("a"), input("b")]);
  await flush();
  h.queue.pauseQueue();
  assert.equal(h.cancellations.length, 0);
  assert.equal(h.queue.getSnapshot().activeItem.id, "a");
  h.calls[0].onSnapshot(snapshot(h.calls[0]));
  assert.equal(
    h.queue.getSnapshot().activeItem.snapshot.source_bytes_read,
    500,
  );
  h.calls[0].resolve(report(h.calls[0]));
  await flush();
  assert.equal(h.calls.length, 1);
  h.queue.clearFinished();
  assert.equal(h.queue.getSnapshot().items.length, 1);
  assert.equal(h.queue.getSnapshot().items[0].status, "queued");
  h.queue.resumeQueue();
  await flush();
  assert.equal(h.calls.length, 2);
  h.calls[1].resolve(report(h.calls[1]));
  await flush();
});

test("StrictMode effect replay does not duplicate a run; unmount neither notifies nor cancels native work", async () => {
  const h = harness();
  let notifications = 0;
  h.queue.subscribe(() => notifications++);
  const firstDetach = h.queue.attach();
  h.queue.enqueue([input("a"), input("b")]);
  firstDetach();
  const secondDetach = h.queue.attach();
  await flush();
  assert.equal(h.calls.length, 1);
  secondDetach();
  const thirdDetach = h.queue.attach();
  await flush();
  assert.equal(h.calls.length, 1);
  thirdDetach();
  const before = notifications;
  h.calls[0].onSnapshot(snapshot(h.calls[0]));
  h.calls[0].resolve(report(h.calls[0]));
  await flush();
  assert.equal(notifications, before);
  assert.equal(h.completed.length, 0);
  assert.equal(h.cancellations.length, 0);
  assert.equal(h.calls.length, 1);
  const lastDetach = h.queue.attach();
  await flush();
  assert.equal(h.calls.length, 2);
  h.calls[1].resolve(report(h.calls[1]));
  await flush();
  lastDetach();
});

test("telemetry must match the active job and cannot regress after a terminal snapshot", async () => {
  const h = harness();
  h.queue.attach();
  h.queue.enqueue([input("a")]);
  await flush();
  const initial = h.queue.getSnapshot();
  h.calls[0].onSnapshot(
    snapshot(h.calls[0], "copying", { job_id: "wrong-job" }),
  );
  assert.equal(h.queue.getSnapshot(), initial);
  h.calls[0].onSnapshot(
    snapshot(h.calls[0], "copying", { safe_to_format: true }),
  );
  assert.equal(h.queue.getSnapshot().activeItem.snapshot.safe_to_format, false);
  h.calls[0].onSnapshot(
    snapshot(h.calls[0], "completed", { safe_to_format: true }),
  );
  const terminal = h.queue.getSnapshot();
  assert.equal(terminal.activeItem.snapshot.safe_to_format, false);
  h.calls[0].onSnapshot(snapshot(h.calls[0], "copying"));
  assert.equal(h.queue.getSnapshot(), terminal);
  h.calls[0].resolve(report(h.calls[0]));
  await flush();
  const final = h.queue.getSnapshot();
  h.calls[0].onSnapshot(snapshot(h.calls[0], "failed"));
  assert.equal(h.queue.getSnapshot(), final);
});

test("legacy and demo reports cannot restore an unsupported safe-to-format claim", async () => {
  for (const transform of [
    (value) => value,
    (value) => { delete value.verification_status; return value; },
    (value) => { delete value.safe_format_reasons; return value; },
    (value) => ({ ...value, safe_format_reasons: ["整卡范围未确认"] }),
    (value) => ({ ...value, is_demo: true }),
  ]) {
    const h = harness();
    h.queue.attach();
    h.queue.enqueue([input("legacy")]);
    await flush();
    h.calls[0].resolve(transform(report(h.calls[0])));
    await flush();
    const completed = h.queue.getSnapshot().items[0];
    assert.equal(completed.status, "completed");
    assert.equal(completed.report.safe_to_format, false);
    assert.equal(completed.snapshot.safe_to_format, false);
  }
});

test("mismatched completion report fails safely", async () => {
  const h = harness();
  h.queue.attach();
  h.queue.enqueue([input("a"), input("b")]);
  await flush();
  h.calls[0].resolve({ ...report(h.calls[0]), job_id: "not-a" });
  await flush();
  assert.equal(h.queue.getSnapshot().items[0].status, "failed");
  assert.equal(h.queue.getSnapshot().items[0].report, null);
  assert.equal(h.queue.getSnapshot().paused, true);
  assert.equal(h.completed.length, 0);
  assert.equal(h.calls.length, 1);
});

test("consumer callback failures cannot turn a completed copy into a failed job", async () => {
  let counter = 0;
  const errors = [];
  const queue = createTransferQueue(
    {
      execute: async (config) => report({ config }),
      cancel: async () => false,
      createId: () => "callback-" + ++counter,
    },
    () => ({
      onComplete: () => {
        throw new Error("Report viewer unavailable");
      },
      onError: (text) => errors.push(text),
    }),
  );
  queue.attach();
  const first = input("a"),
    second = input("b");
  delete first.config.job_id;
  delete second.config.job_id;
  assert.equal(await queue.enqueue([first, second]), true);
  await flush();
  assert.equal(queue.getSnapshot().items.length, 2);
  assert.ok(
    queue.getSnapshot().items.every((item) => item.status === "completed"),
  );
  assert.notEqual(
    queue.getSnapshot().items[0].config.job_id,
    queue.getSnapshot().items[1].config.job_id,
  );
  assert.equal(queue.getSnapshot().paused, false);
  assert.equal(errors.length, 2);
});
