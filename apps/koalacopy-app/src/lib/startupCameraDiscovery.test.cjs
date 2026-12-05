/* Run: node --test apps/koalacopy-app/src/lib/startupCameraDiscovery.test.cjs */
"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const ts = require("../../node_modules/typescript");

const compiled = ts.transpileModule(
  fs.readFileSync(path.join(__dirname, "../App.tsx"), "utf8"),
  {
    compilerOptions: {
      target: ts.ScriptTarget.ES2022,
      module: ts.ModuleKind.CommonJS,
      jsx: ts.JsxEmit.ReactJSX,
    },
    reportDiagnostics: true,
  },
);
assert.equal(compiled.diagnostics.filter((d) => d.category === ts.DiagnosticCategory.Error).length, 0);

function loadLibrary(filename) {
  const result = ts.transpileModule(fs.readFileSync(path.join(__dirname, filename), "utf8"), {
    compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS },
  });
  const exports = {};
  vm.runInNewContext(result.outputText, {
    exports,
    require: (name) => loadLibrary(`${name}.ts`),
    crypto: require("node:crypto"),
    structuredClone,
  }, { filename });
  return exports;
}
const cascadeModule = loadLibrary("cascade.ts");

function deferred() {
  let resolve, reject;
  const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}
function inspection(path, fileCount = 2) {
  return { path, file_count: fileCount, total_bytes: fileCount * 100, detected_camera: null, upstream_mhl_generation: null };
}
function find(node, predicate) {
  if (Array.isArray(node)) {
    for (const child of node) { const found = find(child, predicate); if (found) return found; }
  } else if (node && typeof node === "object") {
    if (predicate(node)) return node;
    return find(node.props?.children, predicate);
  }
}

// Exercise App's real handlers and asynchronous callbacks without a browser or
// new test dependencies. The hook harness batches state updates until render,
// applies effect cleanup, and can replay mount effects as StrictMode does. It
// intentionally does not verify DOM layout or React's concurrent renderer.
function mount({ discover, inspect, volumes, strictReplay = true } = {}) {
  const slots = [];
  const effects = [];
  let cursor = 0, dirty = false, tree, pending = [];
  const calls = { discover: 0, inspect: [], enqueue: [], invalidations: [] };
  const invalidateSafety = (reason) => calls.invalidations.push(reason);
  const hooks = {
    useState(initial) {
      const index = cursor++;
      if (!slots[index]) slots[index] = { value: typeof initial === "function" ? initial() : initial };
      return [slots[index].value, (update) => {
        const value = typeof update === "function" ? update(slots[index].value) : update;
        if (!Object.is(value, slots[index].value)) { slots[index].value = value; dirty = true; }
      }];
    },
    useRef(initial) {
      const index = cursor++;
      if (!slots[index]) slots[index] = { current: initial };
      return slots[index];
    },
    useEffect(create, deps) {
      const index = cursor++;
      const prior = effects[index];
      if (!prior || !deps || deps.some((value, i) => !Object.is(value, prior.deps?.[i]))) {
        effects[index] = { create, deps, cleanup: prior?.cleanup };
        pending.push(index);
      }
    },
  };
  const api = {
    discoverCameraSources: () => { calls.discover++; return discover ? discover() : Promise.resolve([]); },
    inspectSourcePath: (sourcePath) => {
      calls.inspect.push(sourcePath);
      return inspect ? inspect(sourcePath) : Promise.resolve(inspection(sourcePath));
    },
    fetchVolumes: async () => typeof volumes === "function" ? volumes() : volumes || [],
    fetchRecentReports: async () => [],
    fetchPresets: async () => [],
    isTauriRuntime: () => true,
    resolveTemplatePreview: async (_, context) => context.card_label,
  };
  const componentNames = ["HeaderBar", "SettingsView", "SetupCards", "TransferStage", "PreferencesDialog"];
  const modules = {
    react: hooks,
    "react/jsx-runtime": { jsx: (type, props) => ({ type, props }), jsxs: (type, props) => ({ type, props }) },
    "lucide-react": { AlertTriangle: "AlertTriangle", ChevronRight: "ChevronRight", LoaderCircle: "LoaderCircle", X: "X" },
    "./lib/api": api,
    "./lib/cascade": cascadeModule,
    "./lib/useTransferQueue": { useTransferQueue: () => ({
      items: [], paused: false,
      enqueue: (entries) => { calls.enqueue.push(structuredClone(entries)); return true; },
      invalidateSafety,
    }) },
    ...Object.fromEntries(componentNames.map((name) => [`./components/${name}`, { [name]: name }])),
  };
  const exports = {};
  vm.runInNewContext(compiled.outputText, {
    exports,
    require: (name) => { assert.ok(name in modules, `Unexpected dependency ${name}`); return modules[name]; },
    crypto: require("node:crypto"),
    document: { documentElement: {} },
    window: { addEventListener() {}, removeEventListener() {} },
    localStorage: { getItem: () => "en", setItem() {} },
    structuredClone,
  }, { filename: "App.tsx" });

  function render() {
    cursor = 0; dirty = false; pending = [];
    tree = exports.default();
    for (const index of pending) {
      const effect = effects[index];
      effect.cleanup?.();
      effect.cleanup = effect.create();
    }
  }
  render();
  if (strictReplay) {
    for (const effect of effects) effect?.cleanup?.();
    for (const effect of effects) if (effect) effect.cleanup = effect.create();
  }
  return {
    calls,
    get cards() { return find(tree, (node) => node.type === "SetupCards").props; },
    get header() { return find(tree, (node) => node.type === "HeaderBar").props; },
    get settings() { return find(tree, (node) => node.type === "SettingsView")?.props; },
    get alert() { return find(tree, (node) => node.props?.role === "alert"); },
    async flush() {
      for (let pass = 0; pass < 20; pass++) {
        await new Promise((resolve) => setImmediate(resolve));
        if (!dirty) return;
        render();
      }
      assert.fail("App did not settle after 20 render passes");
    },
    unmount() { for (const effect of effects) effect?.cleanup?.(); },
  };
}

test("MHL is enqueued only for full read-back and the saved preference survives mode changes", async () => {
  const app = mount({ discover: async () => [{ path: "E:/DCIM", label: "CARD_E" }] });
  await app.flush();
  app.cards.onAddDestination("F:/Backup", "Backup");
  await app.flush();
  app.header.onOpenSettings();
  await app.flush();
  for (const mode of ["in_flight_stream", "none", "full_readback"]) {
    app.settings.onChangeVerifyMode(mode);
    await app.flush();
    assert.equal(app.settings.enableAscMhl, true);
    const start = find(app.cards.footer, (node) => node.type === "button");
    await start.props.onClick();
    await app.flush();
    const batch = app.calls.enqueue.at(-1);
    assert.equal(batch[0].config.verify_mode, mode);
    assert.equal(batch[0].config.generate_asc_mhl, mode === "full_readback");
    assert.equal(batch[0].config.min_verified_copies_for_safe_format, 2);
    app.cards.onChangeView("disks");
    await app.flush();
  }
});

test("explicit volume-root selection replaces only its subfolder sources and stale scans cannot restore them", async () => {
  const pending = deferred();
  const app = mount({ volumes: [{ mount_point: "E:/", name: "Card E" }, { mount_point: "H:/", name: "Card H" }],
    discover: async () => [{ path: "E:/DCIM", label: "DCIM" }, { path: "E:/PRIVATE", label: "PRIVATE" }, { path: "H:/DCIM", label: "Other card" }],
    inspect: source => source === "E:/PRIVATE" ? pending.promise : Promise.resolve(inspection(source)) });
  await app.flush();
  app.cards.onAddSource("E:/", "Card E"); await app.flush();
  assert.deepEqual(Array.from(app.cards.sources, source => source.path).sort(), ["E:/", "H:/DCIM"]);
  pending.resolve(inspection("E:/PRIVATE")); await app.flush();
  assert.deepEqual(Array.from(app.cards.sources, source => source.path).sort(), ["E:/", "H:/DCIM"]);
  assert.equal(app.cards.sources.find(source => source.path === "E:/").info.source_scope_evidence, undefined);
  assert.ok(app.calls.invalidations.some(reason => /source was selected again/i.test(reason)));
});

test("new tasks with three destinations retain the two-independent-copy baseline", async () => {
  const app = mount({ discover: async () => [{ path: "E:/DCIM", label: "Card" }] });
  await app.flush();
  for (const path of ["F:/Backup", "G:/Backup", "H:/Backup"]) app.cards.onAddDestination(path, path);
  await app.flush();
  await find(app.cards.footer, node => node.type === "button").props.onClick(); await app.flush();
  assert.equal(app.calls.enqueue[0][0].config.destinations.length, 3);
  assert.equal(app.calls.enqueue[0][0].config.min_verified_copies_for_safe_format, 2);
});

test("volume topology changes revoke live safety while available-space refresh alone does not", async () => {
  let volumes = [{ mount_point: "E:/", name: "Card", available_bytes: 1000, total_bytes: 2000 }];
  const app = mount({ volumes: () => volumes }); await app.flush();
  const before = app.calls.invalidations.length;
  volumes = [{ ...volumes[0], available_bytes: 900 }];
  await app.cards.onRefreshVolumes(); await app.flush();
  assert.equal(app.calls.invalidations.length, before);
  volumes = [{ ...volumes[0], mount_point: "F:/" }];
  await app.cards.onRefreshVolumes(); await app.flush();
  assert.equal(app.calls.invalidations.length, before + 1);
  const topology = { classification: "known_local", volume_id: "volume-original", physical_device_ids: ["disk-original"] };
  volumes = [{ ...volumes[0], device_topology: topology }];
  await app.cards.onRefreshVolumes(); await app.flush();
  const afterIdentity = app.calls.invalidations.length;
  volumes = [{ ...volumes[0], device_topology: { ...topology, physical_device_ids: ["replacement-disk"] } }];
  await app.cards.onRefreshVolumes(); await app.flush();
  assert.equal(app.calls.invalidations.length, afterIdentity + 1);
});

test("legacy MHL inspection fields do not block adding sources or enqueueing a transfer", async () => {
  for (const status of ["invalid", "unsupported", "valid"]) {
    const app = mount({
      inspect: async source => ({ ...inspection(source), mhl_inspection: { status, generation_count: 1, current_file_count: 2, scope: "tracked_files" }, mhl_error: "MHL chain or structure is invalid" }) });
    await app.flush();
    app.cards.onAddSource("E:/DCIM", "Card");
    app.cards.onAddDestination("F:/Backup", "Backup");
    await app.flush();
    assert.equal(app.cards.sources[0].info.file_count, 2);
    assert.equal(app.cards.sources[0].error, undefined);
    const start = find(app.cards.footer, node => node.type === "button");
    assert.equal(start.props.disabled, false);
    await start.props.onClick();
    await app.flush();
    assert.equal(app.calls.enqueue.length, 1);
    assert.equal(app.calls.enqueue[0][0].config.source_path, "E:/DCIM");
  }
});

test("unreadable or empty manually selected sources still block enqueueing", async () => {
  for (const failure of ["unreadable", "empty"]) {
    const app = mount({ inspect: async source => {
      if (failure === "unreadable") throw new Error("card disconnected");
      return inspection(source, 0);
    } });
    await app.flush();
    app.cards.onAddSource("E:/DCIM", "Card");
    app.cards.onAddDestination("F:/Backup", "Backup");
    await app.flush();
    assert.match(app.cards.sources[0].error, failure === "empty" ? /No files to transfer/ : /card disconnected/);
    const start = find(app.cards.footer, node => node.type === "button");
    assert.equal(start.props.disabled, true);
    await start.props.onClick();
    await app.flush();
    assert.equal(app.calls.enqueue.length, 0);
  }
});

test("startup effect replay discovers once and batches distinct directories without duplicate or nested sources", async () => {
  const discovery = deferred();
  const app = mount({ discover: () => discovery.promise });
  assert.equal(app.calls.discover, 1);
  assert.equal(app.cards.discoveringCameras, true);
  discovery.resolve([
    { path: "E:/DCIM", label: "CARD_E_DCIM" },
    { path: "e:\\dcim\\", label: "duplicate" },
    { path: "E:/DCIM/100MEDIA", label: "nested" },
    { path: "E:/PRIVATE", label: "CARD_E_PRIVATE" },
    { path: "F:/DCIM", label: "CARD_F_DCIM" },
  ]);
  await app.flush();
  assert.deepEqual(app.calls.inspect, ["E:/DCIM", "E:/PRIVATE", "F:/DCIM"]);
  assert.equal(app.cards.sources.length, 3);
  assert.ok(app.cards.sources.every((source) => source.info?.file_count === 2));
  assert.equal(app.cards.discoveringCameras, false);
  assert.equal(app.alert, undefined);
});

test("removing an automatically discovered source survives late inspection and disk refresh", async () => {
  const scan = deferred();
  const app = mount({
    discover: async () => [{ path: "E:/DCIM", label: "CARD" }],
    inspect: () => scan.promise,
  });
  await app.flush();
  assert.equal(app.cards.inspectingPaths.length, 1);
  app.cards.onRemoveSource("E:/DCIM");
  await app.cards.onRefreshVolumes();
  scan.resolve(inspection("E:/DCIM"));
  await app.flush();
  assert.equal(app.cards.sources.length, 0);
  assert.equal(app.calls.discover, 1);
  assert.equal(app.calls.inspect.length, 1);
});

test("pending discovery preserves manual destinations and overlapping manual sources", async () => {
  const discovery = deferred();
  const app = mount({ discover: () => discovery.promise });
  app.cards.onAddDestination("E:/DCIM", "chosen target");
  app.cards.onAddDestination("F:/", "chosen card target");
  app.cards.onAddSource("G:/", "chosen source");
  discovery.resolve([
    { path: "e:\\DCIM", label: "same as target" },
    { path: "F:/DCIM", label: "inside target" },
    { path: "G:/DCIM", label: "inside source" },
    { path: "H:/DCIM", label: "new source" },
  ]);
  await app.flush();
  assert.equal(app.cards.destinations.length, 2);
  assert.equal(app.cards.sources.length, 2);
  assert.deepEqual(app.calls.inspect, ["G:/", "H:/DCIM"]);
  assert.equal(app.cards.sources[0].label, "chosen source");
  assert.equal(app.alert, undefined);
});

test("moving a pending automatic source to destinations cannot be undone by its inspection", async () => {
  const scan = deferred();
  const app = mount({
    discover: async () => [{ path: "E:/DCIM", label: "CARD" }],
    inspect: () => scan.promise,
  });
  await app.flush();
  app.cards.onAddDestination("E:/DCIM", "manual target");
  scan.resolve(inspection("E:/DCIM"));
  await app.flush();
  assert.equal(app.cards.sources.length, 0);
  assert.equal(app.cards.destinations[0].label, "manual target");
});

test("one removed card's inspection failure does not prevent another source from being ready", async () => {
  const app = mount({
    discover: async () => [
      { path: "E:/DCIM", label: "removed card" },
      { path: "F:/DCIM", label: "available card" },
    ],
    inspect: async (sourcePath) => {
      if (sourcePath.startsWith("E:")) throw new Error("card disconnected");
      return inspection(sourcePath);
    },
  });
  await app.flush();
  assert.match(app.cards.sources[0].error, /card disconnected/);
  assert.equal(app.cards.sources[1].info.file_count, 2);
  assert.equal(app.cards.discoveringCameras, false);
});

test("discovery failure leaves manual source selection available and ends the loading state", async () => {
  const app = mount({ discover: async () => { throw new Error("discovery unavailable"); } });
  await app.flush();
  assert.equal(app.cards.discoveringCameras, false);
  assert.ok(app.alert);
  app.cards.onAddSource("F:/Manual", "manual source");
  await app.flush();
  assert.equal(app.cards.sources[0].info.file_count, 2);
  assert.equal(app.alert, undefined);
});

test("an empty automatic DCIM directory does not block a video card's populated PRIVATE directory", async () => {
  const app = mount({
    discover: async () => [
      { path: "E:/DCIM", label: "CARD_DCIM" },
      { path: "E:/PRIVATE", label: "CARD_PRIVATE" },
    ],
    inspect: async (sourcePath) => inspection(sourcePath, sourcePath.endsWith("DCIM") ? 0 : 2),
  });
  await app.flush();
  app.cards.onAddDestination("F:/Backup", "backup");
  await app.flush();
  assert.equal(app.cards.sources.length, 1);
  assert.equal(app.cards.sources[0].path, "E:/PRIVATE");
  assert.equal(app.cards.sources[0].info.file_count, 2);
  const startButton = find(app.cards.footer, (node) => node.type === "button");
  assert.equal(startButton.props.disabled, false);
});

test("a discovery result arriving after unmount starts no source inspection", async () => {
  const discovery = deferred();
  const app = mount({ discover: () => discovery.promise });
  app.unmount();
  discovery.resolve([{ path: "E:/DCIM", label: "CARD" }]);
  await app.flush();
  assert.equal(app.calls.inspect.length, 0);
});

test("selecting a cascade adds the destination and enqueues a copy from its upstream output", async () => {
  const app = mount();
  await app.flush();
  app.cards.onAddSource("D:/CARD", "CARD_A");
  app.cards.onAddDestination("E:/Backup", "Fast");
  app.cards.onSetCascade("F:/Backup", "e:\\backup\\", "Slow");
  await app.flush();
  assert.equal(app.cards.destinations.length, 2);
  assert.equal(app.cards.cascadeLinks["f:/backup"], "e:\\backup\\");
  const startButton = find(app.cards.footer, (node) => node.type === "button");
  assert.equal(startButton.props.disabled, false);
  startButton.props.onClick();
  await app.flush();
  assert.equal(app.alert, undefined);
  assert.equal(app.calls.enqueue.length, 1);
  const [first, next] = app.calls.enqueue[0];
  assert.equal(first.config.source_path, "D:/CARD");
  assert.equal(first.config.destinations[0].base_path, "E:/Backup");
  assert.equal(next.dependsOnId, first.config.job_id);
  assert.equal(next.config.source_path, "E:/Backup/CARD_A");
  assert.equal(next.config.destinations[0].base_path, "F:/Backup");
  assert.equal(next.outputSubfolder, "CARD_A");
});

test("removing a middle destination clears both cascade edges without restoring a pending removed target", async () => {
  const app = mount();
  await app.flush();
  app.cards.onAddDestination("E:/Backup", "Fast");
  app.cards.onSetCascade("F:/Backup", "E:/Backup", "Middle");
  await app.flush();
  app.cards.onSetCascade("G:/Archive", "F:/Backup", "Slow");
  await app.flush();
  assert.equal(Object.keys(app.cards.cascadeLinks).length, 2);
  app.cards.onRemoveDestination("f:\\BACKUP\\");
  await app.flush();
  assert.equal(Object.keys(app.cards.cascadeLinks).length, 0);
  assert.deepEqual(Array.from(app.cards.destinations, (destination) => destination.base_path), ["E:/Backup", "G:/Archive"]);
  app.cards.onSetCascade("H:/Pending", "E:/Backup", "Pending");
  app.cards.onRemoveDestination("H:/Pending");
  await app.flush();
  assert.equal(Object.keys(app.cards.cascadeLinks).length, 0);
  assert.equal(app.cards.destinations.some((destination) => destination.base_path === "H:/Pending"), false);
});

test("cancelling cascade retains the target and returns it to direct multi-destination transfer", async () => {
  const app = mount();
  await app.flush();
  app.cards.onAddSource("D:/CARD", "CARD_A");
  app.cards.onAddDestination("E:/Backup", "Fast");
  app.cards.onSetCascade("F:/Backup", "E:/Backup", "Slow");
  await app.flush();
  app.cards.onSetCascade("f:\\backup\\", "", "Slow");
  await app.flush();
  assert.equal(Object.keys(app.cards.cascadeLinks).length, 0);
  assert.equal(app.cards.destinations.length, 2);
  find(app.cards.footer, (node) => node.type === "button").props.onClick();
  await app.flush();
  assert.equal(app.alert, undefined);
  assert.equal(app.calls.enqueue[0].length, 1);
  assert.equal(app.calls.enqueue[0][0].config.destinations.length, 2);
  assert.equal(app.calls.enqueue[0][0].dependsOnId, undefined);
});

test("same-tick opposing cascade selections cannot create a cycle", async () => {
  const app = mount();
  await app.flush();
  app.cards.onAddDestination("E:/Backup", "Fast");
  app.cards.onAddDestination("F:/Backup", "Slow");
  app.cards.onSetCascade("F:/Backup", "E:/Backup", "Slow");
  app.cards.onSetCascade("E:/Backup", "F:/Backup", "Fast");
  await app.flush();
  assert.equal(Object.keys(app.cards.cascadeLinks).length, 1);
  assert.equal(app.cards.cascadeLinks["f:/backup"], "E:/Backup");
  assert.equal(app.cards.cascadeLinks["e:/backup"], undefined);
  assert.ok(app.alert);
});

test("same-tick cancellation and replacement supersede pending cascade selections", async () => {
  const app = mount();
  await app.flush();
  app.cards.onAddDestination("E:/Backup", "Fast");
  app.cards.onAddDestination("G:/Backup", "Alternative");
  app.cards.onSetCascade("F:/Backup", "E:/Backup", "Slow");
  app.cards.onSetCascade("f:\\BACKUP\\", "", "Slow");
  await app.flush();
  assert.equal(Object.keys(app.cards.cascadeLinks).length, 0);
  assert.equal(app.cards.destinations.length, 3);
  app.cards.onSetCascade("F:/Backup", "E:/Backup", "Slow");
  app.cards.onSetCascade("F:/Backup", "G:/Backup", "Slow");
  await app.flush();
  assert.equal(app.cards.cascadeLinks["f:/backup"], "G:/Backup");
});

test("removing and re-adding an upstream disk invalidates pending cascade selections", async () => {
  const app = mount();
  await app.flush();
  app.cards.onAddDestination("E:/Backup", "Fast");
  app.cards.onSetCascade("F:/Backup", "E:/Backup", "Slow");
  app.cards.onRemoveDestination("e:\\backup\\");
  app.cards.onAddDestination("E:/Backup", "Reconnected");
  await app.flush();
  assert.equal(Object.keys(app.cards.cascadeLinks).length, 0);
  assert.equal(app.cards.destinations.length, 2);
  assert.equal(app.cards.destinations.find((destination) => destination.base_path === "E:/Backup").label, "Reconnected");
});
