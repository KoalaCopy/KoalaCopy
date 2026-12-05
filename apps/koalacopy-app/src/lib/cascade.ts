import type { QueueInput } from "./transferQueue";
import { normalizeStoragePath } from "./storagePath";

/** Maps each downstream destination path to the destination it reads from. */
export type CascadeLinks = Record<string, string>;

const joinPath = (base: string, relative: string) =>
  `${base.replace(/[\\/]+$/, "")}/${relative.replace(/\\/g, "/")}`;

/** Build one dependency-aware batch without changing the source's output layout. */
export function buildCascadeInputs(primary: QueueInput, links: CascadeLinks): QueueInput[] {
  const destinations = primary.config.destinations;
  const byPath = new Map(destinations.map((destination) => [
    normalizeStoragePath(destination.base_path), destination,
  ]));
  if (byPath.size !== destinations.length)
    throw new Error("级联目标重复 / Duplicate cascade destinations");
  const parents = new Map<string, string>();
  for (const [childPath, parentPath] of Object.entries(links)) {
    const child = normalizeStoragePath(childPath);
    const parent = normalizeStoragePath(parentPath);
    if (!byPath.has(child) || !byPath.has(parent))
      throw new Error("级联来源或目标未选中 / Cascade source or destination is not selected");
    if (parents.has(child) && parents.get(child) !== parent)
      throw new Error("同一目标有多个级联来源 / A destination has multiple cascade sources");
    parents.set(child, parent);
  }
  if (!parents.size) return [structuredClone(primary)];
  const subfolder = primary.outputSubfolder.replace(/\\/g, "/");
  if (!subfolder || subfolder.startsWith("/") || /^[a-z]:/i.test(subfolder)
      || subfolder.split("/").some((part) => part === ".." || part === "." || !part))
    throw new Error("级联输出目录无效 / Invalid cascade output folder");
  for (const child of parents.keys()) {
    const visited = new Set<string>();
    let current: string | undefined = child;
    while (current !== undefined) {
      if (visited.has(current))
        throw new Error("级联来源不能形成循环 / Cascade sources cannot form a cycle");
      visited.add(current);
      current = parents.get(current);
    }
  }
  const rootDestinations = destinations.filter((destination) =>
    !parents.has(normalizeStoragePath(destination.base_path)));
  const root: QueueInput = structuredClone(primary);
  root.config.job_id ||= crypto.randomUUID();
  root.config.destinations = structuredClone(rootDestinations);
  const result = [root];
  const owners = new Map(rootDestinations.map((destination) => [
    normalizeStoragePath(destination.base_path), root.config.job_id!,
  ]));
  const pending = [...rootDestinations];
  for (const upstream of pending) {
    const upstreamKey = normalizeStoragePath(upstream.base_path);
    const children = destinations.filter((destination) =>
      parents.get(normalizeStoragePath(destination.base_path)) === upstreamKey);
    if (!children.length) continue;
    const sourcePath = joinPath(upstream.base_path, subfolder);
    const copy: QueueInput = structuredClone(primary);
    copy.dependsOnId = owners.get(upstreamKey)!;
    const owner = result.find((entry) => entry.config.job_id === copy.dependsOnId);
    copy.cascadeSourceIndex = owner?.config.destinations.findIndex((destination) =>
      normalizeStoragePath(destination.base_path) === upstreamKey);
    if (copy.cascadeSourceIndex === undefined || copy.cascadeSourceIndex < 0)
      throw new Error("级联来源不属于上游任务 / Cascade source is not an upstream destination");
    copy.config.job_id = crypto.randomUUID();
    copy.config.source_path = sourcePath;
    copy.config.destinations = structuredClone(children);
    // Generated reports from the upstream copy are metadata, never source media.
    copy.config.ignore_system_junk = true;
    copy.source.path = sourcePath;
    copy.sourceLabel = `${primary.sourceLabel} · ${upstream.label}`;
    result.push(copy);
    for (const child of children) {
      owners.set(normalizeStoragePath(child.base_path), copy.config.job_id);
      pending.push(child);
    }
  }
  return result;
}
