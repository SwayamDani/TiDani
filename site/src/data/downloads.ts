// Per-OS download details. Replace '#', [VERSION] and [SIZE] at the first release.
export const VERSION = "[VERSION]";
export const SIZE = "[SIZE]";
export const INSTALL_COMMAND = "[INSTALL COMMAND]";

export interface Download {
  id: "windows" | "macos" | "linux";
  name: string;
  blurb: string;
  label: string;
  url: string;
  version: string;
  size: string;
}

export const DOWNLOADS: Download[] = [
  { id: "windows", name: "Windows", blurb: "Windows 10 and 11, 64-bit.", label: "Download for Windows", url: "#", version: VERSION, size: SIZE },
  { id: "macos", name: "macOS", blurb: "Apple silicon and Intel.", label: "Download for macOS", url: "#", version: VERSION, size: SIZE },
  { id: "linux", name: "Linux", blurb: "Ubuntu, Debian and others.", label: "Download the .deb", url: "#", version: VERSION, size: SIZE },
];
