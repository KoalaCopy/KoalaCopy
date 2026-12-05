export type StorageItemKind = "disk" | "folder";

function pathWithoutWindowsPrefix(path: string): string {
  return path
    .replace(/\\/g, "/")
    .replace(/^\/\/\?\/UNC\//i, "//")
    .replace(/^\/\/\?\//, "");
}

/** Comparison key for mounted paths, including Windows extended-length paths.
 * Trailing slashes are removed so callers can test children with `${key}/`;
 * consequently the POSIX root has the empty comparison key.
 */
export function normalizeStoragePath(path: string): string {
  const slashes = path.replace(/\\/g, "/");
  const windows = /^[a-z]:/i.test(slashes) || slashes.startsWith("//");
  const normalized = pathWithoutWindowsPrefix(path).replace(/\/+$/, "");
  return windows ? normalized.toLowerCase() : normalized;
}

/** An assigned directory is a disk only when it is the complete mounted root. */
export function storageItemKind(path: string, mountPoint?: string): StorageItemKind {
  const slashes = pathWithoutWindowsPrefix(path);
  // "E:" refers to a drive's current directory, not its root. Empty and relative
  // paths must not accidentally match the empty comparison key for POSIX root.
  if (!path || /^[a-z]:(?!\/)/i.test(slashes)) return "folder";

  const normalized = normalizeStoragePath(path);
  if (mountPoint) {
    return normalized === normalizeStoragePath(mountPoint) ? "disk" : "folder";
  }

  // The volume list may still be loading or the device may have been removed.
  // Only unambiguous roots can be recognized without mount information.
  if (
    /^[a-z]:\/+$/i.test(slashes)
    || /^\/\/[^/]+\/[^/]+$/.test(normalized)
    || /^\/+$/.test(path)
  ) {
    return "disk";
  }
  return "folder";
}
