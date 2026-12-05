import type { CloudProvider } from "../types";
import googleDrive from "../assets/cloud-logos/google_drive.badge.svg";
import oneDrive from "../assets/cloud-logos/onedrive.badge.svg";
import dropbox from "../assets/cloud-logos/dropbox.badge.svg";
import iCloud from "../assets/cloud-logos/icloud.badge.svg";
import baiduNetdisk from "../assets/cloud-logos/baidu_netdisk.badge.svg";
import aliyunDrive from "../assets/cloud-logos/aliyun_drive.badge.svg";
import quark from "../assets/cloud-logos/quark.badge.svg";
import cloud115 from "../assets/cloud-logos/cloud_115.badge.svg";
import pCloud from "../assets/cloud-logos/pcloud.badge.svg";

// Local vector badges adapted for small disk labels; originals and sources are retained.
const PROVIDERS: Record<CloudProvider, { src: string; zh: string; en: string }> = {
  google_drive: { src: googleDrive, zh: "Google Drive", en: "Google Drive" },
  onedrive: { src: oneDrive, zh: "OneDrive", en: "OneDrive" },
  dropbox: { src: dropbox, zh: "Dropbox", en: "Dropbox" },
  icloud: { src: iCloud, zh: "iCloud Drive", en: "iCloud Drive" },
  baidu_netdisk: { src: baiduNetdisk, zh: "百度网盘", en: "Baidu Netdisk" },
  aliyun_drive: { src: aliyunDrive, zh: "阿里云盘", en: "Aliyun Drive" },
  quark: { src: quark, zh: "夸克网盘", en: "Quark Drive" },
  cloud_115: { src: cloud115, zh: "115 网盘", en: "115 Cloud" },
  pcloud: { src: pCloud, zh: "pCloud", en: "pCloud" },
};

export function cloudDiskLabel(provider: CloudProvider, zh = true) {
  return `${zh ? PROVIDERS[provider].zh : PROVIDERS[provider].en} ${zh ? "挂载盘" : "mounted drive"}`;
}

export function CloudLogo({ provider }: { provider: CloudProvider }) {
  return (
    <img
      className="disk-cloud-artwork"
      src={PROVIDERS[provider].src}
      alt=""
      aria-hidden="true"
      draggable={false}
      width={36}
      height={36}
    />
  );
}
