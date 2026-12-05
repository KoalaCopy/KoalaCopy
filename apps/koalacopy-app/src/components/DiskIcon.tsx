import diskArtwork from "../assets/disk-icons/disk-offshoot.svg";
import folderArtwork from "../assets/disk-icons/folder-offshoot.svg";
import windowsLogo from "../assets/system-logos/windows.svg";
import macosLogo from "../assets/system-logos/macos.svg";
import linuxLogo from "../assets/system-logos/linux.svg";
import type { StorageItemKind } from "../lib/storagePath";
import type { CloudProvider, SystemOs } from "../types";
import { CloudLogo, cloudDiskLabel } from "./CloudLogo";

const SYSTEM_NAMES: Record<SystemOs, string> = {
  windows: "Windows",
  macos: "macOS",
  linux: "Linux",
};
const SYSTEM_LOGOS: Record<SystemOs, string> = {
  windows: windowsLogo,
  macos: macosLogo,
  linux: linuxLogo,
};

export function systemDiskLabel(systemOs: SystemOs | null | undefined, zh = true) {
  return systemOs ? `${SYSTEM_NAMES[systemOs]} ${zh ? "系统盘" : "system disk"}` : "";
}

export function diskIdentityLabel(
  systemOs: SystemOs | null | undefined,
  cloudProvider: CloudProvider | null | undefined,
  zh = true,
) {
  return cloudProvider ? cloudDiskLabel(cloudProvider, zh) : systemDiskLabel(systemOs, zh);
}

function SystemLogo({ systemOs }: { systemOs: SystemOs }) {
  return (
    <img
      className="disk-system-artwork"
      src={SYSTEM_LOGOS[systemOs]}
      alt=""
      aria-hidden="true"
      draggable={false}
      width={36}
      height={36}
    />
  );
}

/** Fixed matching artwork for volume roots and folders, including drag previews. */
export function DiskIcon({
  size = 88,
  kind = "disk",
  systemOs,
  cloudProvider,
  zh = true,
}: {
  size?: number;
  kind?: StorageItemKind;
  systemOs?: SystemOs | null;
  cloudProvider?: CloudProvider | null;
  zh?: boolean;
}) {
  const identityLabel = [
    kind === "folder" ? (zh ? "文件夹" : "Folder") : (zh ? "磁盘" : "Disk"),
    diskIdentityLabel(systemOs, cloudProvider, zh),
  ].filter(Boolean).join(" · ");

  return (
    <span
      className="disk-icon"
      data-storage-kind={kind}
      role="img"
      aria-label={identityLabel}
      style={{ position: "relative", display: "block", width: size, height: size, flexShrink: 0 }}
    >
      <img
        className="disk-artwork"
        src={kind === "folder" ? folderArtwork : diskArtwork}
        alt=""
        aria-hidden="true"
        width={size}
        height={size}
        draggable={false}
        style={{ display: "block", width: size, height: size, objectFit: "contain" }}
      />
      {cloudProvider ? (
        <span className="disk-cloud-logo" data-cloud-provider={cloudProvider} aria-hidden="true">
          <CloudLogo provider={cloudProvider} />
        </span>
      ) : systemOs && (
        <span className="disk-system-logo" data-system-os={systemOs} aria-hidden="true">
          <SystemLogo systemOs={systemOs} />
        </span>
      )}
    </span>
  );
}
