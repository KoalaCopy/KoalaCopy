/* Run: node --test apps/koalacopy-app/src/lib/storagePath.test.cjs */
"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const ts = require("../../node_modules/typescript");

const compiled = ts.transpileModule(
  fs.readFileSync(path.join(__dirname, "storagePath.ts"), "utf8"),
  {
    compilerOptions: {
      target: ts.ScriptTarget.ES2022,
      module: ts.ModuleKind.CommonJS,
    },
    reportDiagnostics: true,
  },
);
assert.equal(
  compiled.diagnostics.filter((d) => d.category === ts.DiagnosticCategory.Error).length,
  0,
);
const moduleExports = {};
vm.runInNewContext(compiled.outputText, { exports: moduleExports }, { filename: "storagePath.ts" });
const { normalizeStoragePath, storageItemKind } = moduleExports;

test("Windows disk roots match across case, separator and extended-prefix spellings", () => {
  for (const source of ["E:/", "e:\\", "E:////", "\\\\?\\E:\\"]) {
    assert.equal(storageItemKind(source, "e:\\"), "disk", source);
  }
  assert.equal(storageItemKind("E:/DCIM", "E:/"), "folder");
  assert.equal(storageItemKind("\\\\?\\E:\\PRIVATE", "E:/"), "folder");
  assert.equal(storageItemKind("E:/", "F:/"), "folder");
});

test("mounted directories are disks only at their exact mount point", () => {
  assert.equal(storageItemKind("/Volumes/SONY/", "/Volumes/SONY"), "disk");
  assert.equal(storageItemKind("/Volumes/SONY/DCIM", "/Volumes/SONY"), "folder");
  assert.equal(storageItemKind("/Volumes/SONY-backup", "/Volumes/SONY"), "folder");
  assert.equal(storageItemKind("/Volumes/sony", "/Volumes/SONY"), "folder");
  assert.equal(storageItemKind("/mnt/DCIM", "/mnt/DCIM"), "disk");
  assert.equal(storageItemKind("C:/Mounted/Card/", "c:\\mounted\\card"), "disk");
});

test("UNC shares match normal and extended spellings without treating subfolders as disks", () => {
  const mount = "\\\\NAS\\Media\\";
  for (const source of ["//nas/media", "\\\\nas\\MEDIA\\", "\\\\?\\UNC\\NAS\\Media\\"]) {
    assert.equal(storageItemKind(source, mount), "disk", source);
    assert.equal(storageItemKind(source), "disk", source);
  }
  assert.equal(storageItemKind("//nas/media/DCIM", mount), "folder");
  assert.equal(storageItemKind("\\\\?\\UNC\\NAS\\Media\\DCIM"), "folder");
  assert.equal(storageItemKind("//nas"), "folder");
});

test("without volume metadata only unambiguous roots are treated as disks", () => {
  for (const root of ["/", "C:/", "c:\\", "\\\\?\\C:\\"]) {
    assert.equal(storageItemKind(root), "disk", root);
  }
  for (const folder of ["", "C:", "C:DCIM", "DCIM", "/Volumes/SONY", "/DCIM", "C:/DCIM"]) {
    assert.equal(storageItemKind(folder), "folder", folder);
  }
  assert.equal(storageItemKind("/", "/"), "disk");
  assert.equal(storageItemKind("/home", "/"), "folder");
  assert.equal(storageItemKind("", "/"), "folder");
});

test("comparison keys preserve POSIX case and the root prefix boundary convention", () => {
  assert.equal(normalizeStoragePath("/"), "");
  assert.equal(normalizeStoragePath("/Volumes/Card/"), "/Volumes/Card");
  assert.notEqual(normalizeStoragePath("/Volumes/Card"), normalizeStoragePath("/volumes/card"));
  assert.equal(normalizeStoragePath("\\\\?\\E:\\DCIM\\"), "e:/dcim");
  assert.equal(normalizeStoragePath("\\\\?\\UNC\\NAS\\Media\\"), "//nas/media");
  const contains = (mount, child) => {
    const root = normalizeStoragePath(mount);
    const target = normalizeStoragePath(child);
    return root === target || target.startsWith(`${root}/`);
  };
  assert.equal(contains("/", "/Volumes/Card/DCIM"), true);
  assert.equal(contains("/Volumes/Card", "/Volumes/Card2/DCIM"), false);
  assert.equal(contains("E:/", "\\\\?\\E:\\DCIM"), true);
});
