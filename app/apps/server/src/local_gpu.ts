import * as fs from "node:fs";

/** Linux’s NVIDIA driver or Windows’ GPU device exposed to WSL. */
export function nvidiaHere(platform: string = process.platform, has: (path: string) => boolean = fs.existsSync): boolean {
  return platform === "linux" && (has("/dev/nvidiactl") || has("/dev/dxg"));
}
